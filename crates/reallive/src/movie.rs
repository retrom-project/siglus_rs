//! MPEG-1/2 movie playback (`movPlay` and friends).
//!
//! On native targets, video and audio decode on worker threads through small
//! bounded channels so memory stays flat however long the movie is. On
//! single-threaded browser (`wasm32-unknown-unknown`) targets, a stepped
//! non-blocking decoder pulls bounded chunks per frame via `game_fs::open`
//! without spawning threads or freezing the event loop.

use std::collections::VecDeque;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use std::sync::mpsc::{Receiver, TryRecvError, sync_channel};

use crate::sound::Pcm;
use crate::surface::{Rect, Surface};

const CHUNK: usize = 256 * 1024;
/// Stepped-mode input read size per demux feed.
const STEPPED_VIDEO_CHUNK: usize = 8 * 1024;
/// Maximum input bytes scanned per tick while waiting for a stepped video frame.
const STEPPED_VIDEO_MAX_BYTES_PER_TICK: usize = 256 * 1024;
/// Maximum video frames decoded in a single tick in stepped mode.
const STEPPED_MAX_FRAMES_PER_TICK: usize = 2;
/// Maximum audio bytes fed per tick before movie start in stepped mode.
const STEPPED_AUDIO_CHUNKS_PER_TICK: usize = 4;
/// Cap decoded movie audio PCM to avoid unbounded memory usage.
const MAX_AUDIO_PCM_SAMPLES: usize = 32 * 1024 * 1024;
/// Longest wait for the audio track before starting without it.
const AUDIO_WAIT_MS: u64 = 3000;

struct VideoFrame {
    pts_ms: i64,
    surface: Surface,
}

fn frame_to_video_frame(
    frame: &na_mpeg2_decoder::Frame,
    size: Option<(i32, i32)>,
    per_frame: f64,
    index: u64,
) -> VideoFrame {
    let (w, h) = (frame.width, frame.height);
    let mut surface = Surface::new(w as i32, h as i32);
    na_mpeg2_decoder::frame_to_rgba_bt601_limited(frame, &mut surface.rgba);
    if let Some((width, height)) =
        size.filter(|&(w, h)| w < surface.width || h < surface.height)
    {
        surface = surface.crop(Rect::new(0, 0, width, height));
    }
    let pts_ms = frame
        .pts_90k
        .map_or((index as f64 * per_frame) as i64, |pts| pts / 90);
    VideoFrame { pts_ms, surface }
}

/// Non-blocking stepped MPEG-1/2 decoder used on `wasm32` (and tested natively).
struct SteppedDecoder {
    per_frame: f64,
    size: Option<(i32, i32)>,
    audio_file: Option<Box<dyn game_fs::ReadSeek>>,
    audio_pipeline: na_mpeg2_decoder::MpegAudioPipeline,
    audio_pcm: Pcm,
    audio_done: bool,
    video_file: Option<Box<dyn game_fs::ReadSeek>>,
    demux: na_mpeg2_decoder::Demuxer,
    decoder: na_mpeg2_decoder::Decoder,
    packets: VecDeque<na_mpeg2_decoder::Packet>,
    pts: Option<i64>,
    sent_end: bool,
    flushed: bool,
    tail: VecDeque<Arc<na_mpeg2_decoder::Frame>>,
    frame_index: u64,
    video_done: bool,
}

/// Returns true if the leading bytes look like a decodable MPEG-1/2 stream
/// rather than an unsupported container such as WMV/ASF, AVI, MP4, or Ogg.
fn is_mpeg_stream(head: &[u8]) -> bool {
    if head.len() < 4 {
        return false;
    }
    // Reject known non-MPEG container signatures up front so on-demand Range
    // I/O never downloads tens of megabytes of an unsupported WMV/AVI/MP4 file.
    const ASF_GUID: [u8; 16] = [
        0x30, 0x26, 0xB2, 0x75, 0x8E, 0x66, 0xCF, 0x11, 0xA6, 0xD9, 0x00, 0xAA, 0x00, 0x62, 0xCE,
        0x6C,
    ];
    if head.starts_with(&ASF_GUID)
        || head.starts_with(b"RIFF")
        || head.starts_with(b"OggS")
        || head.get(4..8) == Some(b"ftyp")
    {
        return false;
    }
    if siglus_assets::mpeg2::find_sequence_header(head).is_some() {
        return true;
    }
    // Check for MPEG Program Stream pack header (00 00 01 BA) or PES video/audio start code.
    head.windows(4).any(|w| {
        w[0] == 0
            && w[1] == 0
            && w[2] == 1
            && matches!(w[3], 0xBA | 0xBB | 0xB3 | 0xC0..=0xEF)
    })
}

impl SteppedDecoder {
    fn open(path: &Path) -> Self {
        let (per_frame, size, supported) = stream_info(path);
        let audio_file = if supported {
            game_fs::open(path).ok()
        } else {
            None
        };
        let video_file = if supported {
            game_fs::open(path).ok()
        } else {
            None
        };
        let video_done = video_file.is_none();
        let audio_done = audio_file.is_none();
        Self {
            per_frame,
            size,
            audio_file,
            audio_pipeline: na_mpeg2_decoder::MpegAudioPipeline::new(),
            audio_pcm: Pcm::default(),
            audio_done,
            video_file,
            demux: na_mpeg2_decoder::Demuxer::new_auto(),
            decoder: na_mpeg2_decoder::Decoder::new(),
            packets: VecDeque::new(),
            pts: None,
            sent_end: false,
            flushed: false,
            tail: VecDeque::new(),
            frame_index: 0,
            video_done,
        }
    }

    /// Advances incremental audio extraction by a bounded chunk budget.
    /// Returns `Some(pcm_opt)` once audio decoding has finished.
    fn step_audio(&mut self) -> Option<Option<Pcm>> {
        if self.audio_done {
            let pcm = std::mem::take(&mut self.audio_pcm);
            return Some((!pcm.samples.is_empty()).then_some(pcm));
        }
        let Some(file) = self.audio_file.as_mut() else {
            self.audio_done = true;
            return Some(None);
        };
        let mut buffer = vec![0u8; CHUNK];
        for _ in 0..STEPPED_AUDIO_CHUNKS_PER_TICK {
            if self.audio_pcm.samples.len() >= MAX_AUDIO_PCM_SAMPLES {
                self.audio_done = true;
                self.audio_file = None;
                break;
            }
            match file.read(&mut buffer) {
                Ok(0) | Err(_) => {
                    self.audio_done = true;
                    self.audio_file = None;
                    break;
                }
                Ok(read) => {
                    let pcm = &mut self.audio_pcm;
                    let _ = self.audio_pipeline.push_with(&buffer[..read], None, |chunk| {
                        pcm.rate = chunk.sample_rate;
                        pcm.channels = chunk.channels;
                        let remaining = MAX_AUDIO_PCM_SAMPLES.saturating_sub(pcm.samples.len());
                        pcm.samples.extend(
                            chunk
                                .samples
                                .iter()
                                .take(remaining)
                                .map(|&s| (s.clamp(-1.0, 1.0) * 32767.0) as i16),
                        );
                    });
                }
            }
        }
        if self.audio_done {
            let pcm = std::mem::take(&mut self.audio_pcm);
            Some((!pcm.samples.is_empty()).then_some(pcm))
        } else {
            None
        }
    }

    fn cancel_audio(&mut self) {
        self.audio_file = None;
        self.audio_done = true;
    }

    /// Pulls at most one decoded video frame within a bounded per-tick I/O budget.
    /// Returns `Ok(Some(frame))`, `Ok(None)` if budget was reached without a new frame
    /// yet, or `Err(())` once the video stream has ended.
    fn next_video_frame(&mut self) -> Result<Option<VideoFrame>, ()> {
        if self.video_done {
            return Err(());
        }
        let mut bytes_read = 0usize;
        let mut buffer = [0u8; STEPPED_VIDEO_CHUNK];
        loop {
            let frame = if let Some(frame) = self.tail.pop_front() {
                Some(frame)
            } else {
                match self.decoder.decode_shared_limited(&[], self.pts, 1) {
                    Ok(mut frames) => frames.pop(),
                    Err(_) => {
                        self.video_done = true;
                        self.video_file = None;
                        return Err(());
                    }
                }
            };
            if let Some(frame) = frame {
                let out = frame_to_video_frame(&frame, self.size, self.per_frame, self.frame_index);
                self.frame_index += 1;
                return Ok(Some(out));
            }
            if let Some(packet) = self.packets.pop_front() {
                if packet.stream_type == na_mpeg2_decoder::StreamType::MpegVideo {
                    self.pts = packet.pts_90k;
                    if self
                        .decoder
                        .decode_shared_limited(&packet.data, self.pts, 0)
                        .is_err()
                    {
                        self.video_done = true;
                        self.video_file = None;
                        return Err(());
                    }
                }
                continue;
            }
            if let Some(file) = self.video_file.as_mut() {
                if bytes_read >= STEPPED_VIDEO_MAX_BYTES_PER_TICK {
                    return Ok(None);
                }
                match file.read(&mut buffer) {
                    Ok(0) | Err(_) => {
                        self.video_file = None;
                    }
                    Ok(read) => {
                        bytes_read += read;
                        self.packets.extend(self.demux.push(&buffer[..read], None));
                        continue;
                    }
                }
            }
            if !self.sent_end {
                let _ = self
                    .decoder
                    .decode_shared_limited(&[0, 0, 1, 0xb7, 0, 0, 1, 0xb7], self.pts, 0);
                self.sent_end = true;
                continue;
            }
            if !self.flushed {
                if let Ok(frames) = self.decoder.flush_shared() {
                    self.tail.extend(frames);
                }
                self.flushed = true;
                continue;
            }
            self.video_done = true;
            return Err(());
        }
    }

    fn stop(&mut self) {
        self.audio_file = None;
        self.video_file = None;
        self.audio_done = true;
        self.video_done = true;
        self.packets.clear();
        self.tail.clear();
    }
}

enum Backend {
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    Threaded {
        video: Receiver<VideoFrame>,
        audio: Option<Receiver<Option<Pcm>>>,
        stop: Arc<AtomicBool>,
    },
    Stepped(Box<SteppedDecoder>),
}

pub struct Movie {
    pub path: PathBuf,
    /// Where the picture goes (the whole screen when empty).
    pub dest: Option<Rect>,
    pub looped: bool,
    backend: Backend,
    created: u64,
    started: Option<u64>,
    pending: Option<VideoFrame>,
    first_pts: Option<i64>,
    pub current: Option<Rc<Surface>>,
    video_done: bool,
    /// The audio track, once decoded, for the sound system to start.
    pub audio_ready: Option<Pcm>,
}

impl std::fmt::Debug for Movie {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Movie")
            .field("path", &self.path)
            .field("started", &self.started)
            .finish_non_exhaustive()
    }
}

/// Frame duration, picture size, and whether the file is a decodable MPEG-1/2
/// stream (decoded frames are padded to whole macroblocks).
fn stream_info(path: &Path) -> (f64, Option<(i32, i32)>, bool) {
    let head = game_fs::read_head(path, 64 * 1024);
    if !is_mpeg_stream(&head) {
        return (1000.0 / 29.97, None, false);
    }
    let header = siglus_assets::mpeg2::find_sequence_header(&head);
    let duration = header
        .as_ref()
        .and_then(|h| siglus_assets::mpeg2::fps_from_frame_rate_code(h.frame_rate_code))
        .map_or(1000.0 / 29.97, |fps| 1000.0 / f64::from(fps));
    (
        duration,
        header.map(|h| (i32::from(h.width), i32::from(h.height))),
        true,
    )
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn spawn_video(path: PathBuf, stop: Arc<AtomicBool>) -> Receiver<VideoFrame> {
    let (tx, rx) = sync_channel(4);
    std::thread::spawn(move || {
        let (per_frame, size, supported) = stream_info(&path);
        if !supported {
            return;
        }
        let Ok(mut file) = game_fs::open(&path) else {
            return;
        };
        let mut pipeline = na_mpeg2_decoder::MpegVideoPipeline::new();
        let mut index = 0u64;
        let mut buffer = vec![0; CHUNK];
        let mut send = |frame: &na_mpeg2_decoder::Frame| -> bool {
            let out = frame_to_video_frame(frame, size, per_frame, index);
            index += 1;
            tx.send(out).is_ok()
        };
        let mut alive = true;
        while alive && !stop.load(Ordering::Relaxed) {
            let read = match file.read(&mut buffer) {
                Ok(0) | Err(_) => break,
                Ok(read) => read,
            };
            let result = pipeline.push_with(&buffer[..read], None, |frame| {
                alive &= send(&frame);
            });
            if result.is_err() {
                break;
            }
        }
        if alive && !stop.load(Ordering::Relaxed) {
            let _ = pipeline.flush_with(|frame| {
                send(&frame);
            });
        }
    });
    rx
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn spawn_audio(path: PathBuf, stop: Arc<AtomicBool>) -> Receiver<Option<Pcm>> {
    let (tx, rx) = sync_channel(1);
    std::thread::spawn(move || {
        if !is_mpeg_stream(&game_fs::read_head(&path, 64 * 1024)) {
            let _ = tx.send(None);
            return;
        }
        let Ok(mut file) = game_fs::open(&path) else {
            let _ = tx.send(None);
            return;
        };
        let mut pipeline = na_mpeg2_decoder::MpegAudioPipeline::new();
        let mut buffer = vec![0; CHUNK];
        let mut pcm = Pcm::default();
        loop {
            if stop.load(Ordering::Relaxed) {
                return;
            }
            let read = match file.read(&mut buffer) {
                Ok(0) | Err(_) => break,
                Ok(read) => read,
            };
            let _ = pipeline.push_with(&buffer[..read], None, |chunk| {
                pcm.rate = chunk.sample_rate;
                pcm.channels = chunk.channels;
                pcm.samples.extend(
                    chunk
                        .samples
                        .iter()
                        .map(|&s| (s.clamp(-1.0, 1.0) * 32767.0) as i16),
                );
            });
        }
        let _ = tx.send((!pcm.samples.is_empty()).then_some(pcm));
    });
    rx
}

impl Movie {
    pub fn open(path: PathBuf, dest: Option<Rect>, looped: bool, now: u64) -> Self {
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        let backend = {
            let stop = Arc::new(AtomicBool::new(false));
            Backend::Threaded {
                video: spawn_video(path.clone(), stop.clone()),
                audio: Some(spawn_audio(path.clone(), stop.clone())),
                stop,
            }
        };
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        let backend = Backend::Stepped(Box::new(SteppedDecoder::open(&path)));

        Self::with_backend(path, dest, looped, now, backend)
    }

    fn with_backend(
        path: PathBuf,
        dest: Option<Rect>,
        looped: bool,
        now: u64,
        backend: Backend,
    ) -> Self {
        Self {
            path,
            dest,
            looped,
            backend,
            created: now,
            started: None,
            pending: None,
            first_pts: None,
            current: None,
            video_done: false,
            audio_ready: None,
        }
    }

    pub fn started(&self) -> bool {
        self.started.is_some()
    }

    /// Advances to `now`; false once the movie has ended.
    pub fn update(&mut self, now: u64) -> bool {
        if self.started.is_none() {
            match &mut self.backend {
                #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
                Backend::Threaded { audio, .. } => match audio.as_ref().map(Receiver::try_recv) {
                    Some(Ok(pcm)) => {
                        *audio = None;
                        self.audio_ready = pcm;
                        self.started = Some(now);
                    }
                    Some(Err(TryRecvError::Empty)) if now < self.created + AUDIO_WAIT_MS => {
                        return true;
                    }
                    _ => {
                        *audio = None;
                        self.started = Some(now);
                    }
                },
                Backend::Stepped(stepped) => match stepped.step_audio() {
                    Some(pcm) => {
                        self.audio_ready = pcm;
                        self.started = Some(now);
                    }
                    None if now < self.created + AUDIO_WAIT_MS => {
                        return true;
                    }
                    None => {
                        stepped.cancel_audio();
                        self.started = Some(now);
                    }
                },
            }
        }
        let elapsed = now.saturating_sub(self.started.expect("started")) as i64;
        let mut stepped_decoded = 0usize;
        loop {
            if self.pending.is_none() {
                match &mut self.backend {
                    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
                    Backend::Threaded { video, .. } => match video.try_recv() {
                        Ok(frame) => self.pending = Some(frame),
                        Err(TryRecvError::Empty) => break,
                        Err(TryRecvError::Disconnected) => {
                            self.video_done = true;
                            break;
                        }
                    },
                    Backend::Stepped(stepped) => {
                        if stepped_decoded >= STEPPED_MAX_FRAMES_PER_TICK {
                            break;
                        }
                        match stepped.next_video_frame() {
                            Ok(Some(frame)) => {
                                stepped_decoded += 1;
                                self.pending = Some(frame);
                            }
                            Ok(None) => break,
                            Err(()) => {
                                self.video_done = true;
                                break;
                            }
                        }
                    }
                }
            }
            let Some(frame) = &self.pending else { break };
            let first = *self.first_pts.get_or_insert(frame.pts_ms);
            if frame.pts_ms - first > elapsed {
                break;
            }
            let frame = self.pending.take().expect("pending");
            self.current = Some(Rc::new(frame.surface));
        }
        !(self.video_done && self.pending.is_none())
    }

    pub fn stop(&mut self) {
        match &mut self.backend {
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            Backend::Threaded { stop, .. } => stop.store(true, Ordering::Relaxed),
            Backend::Stepped(stepped) => stepped.stop(),
        }
    }
}

impl Drop for Movie {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stepped_decoder_terminates_cleanly_on_missing_or_empty_file() {
        let missing = std::env::temp_dir().join("reallive-stepped-missing.mpg");
        let mut movie = Movie::with_backend(
            missing.clone(),
            None,
            false,
            100,
            Backend::Stepped(Box::new(SteppedDecoder::open(&missing))),
        );
        assert!(!movie.update(100));
        assert!(movie.started());
        assert!(movie.current.is_none());

        let empty = std::env::temp_dir().join(format!("reallive-empty-{}.mpg", std::process::id()));
        game_fs::write(&empty, []).unwrap();
        let mut movie = Movie::with_backend(
            empty.clone(),
            None,
            false,
            200,
            Backend::Stepped(Box::new(SteppedDecoder::open(&empty))),
        );
        assert!(!movie.update(200));
        assert!(movie.started());
        let _ = game_fs::remove_file(&empty);
    }

    #[test]
    fn rejects_non_mpeg_containers_immediately() {
        // ASF/WMV header
        let wmv = [
            0x30, 0x26, 0xb2, 0x75, 0x8e, 0x66, 0xcf, 0x11, 0xa6, 0xd9, 0x00, 0xaa, 0x00, 0x62,
            0xce, 0x6c,
        ];
        assert!(!is_mpeg_stream(&wmv));
        // RIFF/AVI header
        assert!(!is_mpeg_stream(b"RIFF\x00\x00\x00\x00AVI "));
        // MPEG-1/2 pack start code & sequence header
        assert!(is_mpeg_stream(&[0x00, 0x00, 0x01, 0xba, 0x44, 0x00]));
        assert!(is_mpeg_stream(&[0x00, 0x00, 0x01, 0xb3, 0x28, 0x01]));

        let path = std::env::temp_dir().join(format!("reallive-wmv-{}.wmv", std::process::id()));
        game_fs::write(&path, wmv).unwrap();
        let mut movie = Movie::with_backend(
            path.clone(),
            None,
            false,
            300,
            Backend::Stepped(Box::new(SteppedDecoder::open(&path))),
        );
        assert!(!movie.update(300));
        assert!(movie.started());
        assert!(movie.current.is_none());
        let _ = game_fs::remove_file(&path);
    }
}
