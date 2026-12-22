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
/// Stepped-mode input read size per demux feed (matches `game_fs` Range buffer).
const STEPPED_CHUNK: usize = 64 * 1024;
/// Maximum input bytes scanned per tick while decoding a stepped video frame.
const STEPPED_MAX_BYTES_PER_TICK: usize = 512 * 1024;
/// Maximum video frames decoded in a single tick in stepped mode (only the
/// final due frame is YUV→RGBA converted, preventing catch-up CPU spikes).
const STEPPED_MAX_FRAMES_PER_TICK: usize = 2;
/// Target decoded audio cushion queued ahead of WebAudio playback (ms).
const STEPPED_AUDIO_TARGET_MS: u64 = 500;
/// Initial audio prebuffer before starting video frame 0 (ms).
const STEPPED_AUDIO_PREBUFFER_MS: u64 = 250;
/// Longest wait for initial stepped prebuffer before starting anyway (video-only streams).
const STEPPED_PREBUFFER_TIMEOUT_MS: u64 = 300;
/// Bounded read-ahead bytes per tick solely to keep the movie audio ring full.
const STEPPED_AUDIO_PUMP_MAX_BYTES: usize = 256 * 1024;
/// Safety cap on queued compressed video PES packet bytes while audio reads ahead.
const STEPPED_MAX_QUEUED_PACKET_BYTES: usize = 4 * 1024 * 1024;
/// Longest wait for the audio track on threaded native playback before starting without it.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
const AUDIO_WAIT_MS: u64 = 3000;

/// One decoded floating-point audio chunk produced by stepped single-pass movie decoding.
#[derive(Debug, Clone)]
pub struct MovieAudioChunk {
    pub rate: u32,
    pub channels: u16,
    pub samples: Vec<f32>,
}

impl MovieAudioChunk {
    fn duration_ms(&self) -> u64 {
        let ch = usize::from(self.channels.max(1));
        let frames = self.samples.len() / ch;
        if self.rate == 0 {
            0
        } else {
            (frames as u64 * 1000) / u64::from(self.rate)
        }
    }
}

struct VideoFrame {
    pts_ms: i64,
    surface: Surface,
}

struct RawVideoFrame {
    pts_ms: i64,
    frame: Arc<na_mpeg2_decoder::Frame>,
    size: Option<(i32, i32)>,
}

impl RawVideoFrame {
    fn into_video_frame(self) -> VideoFrame {
        let (w, h) = (self.frame.width, self.frame.height);
        let mut surface = Surface::new(w as i32, h as i32);
        na_mpeg2_decoder::frame_to_rgba_bt601_limited(&self.frame, &mut surface.rgba);
        if let Some((width, height)) =
            self.size.filter(|&(w, h)| w < surface.width || h < surface.height)
        {
            surface = surface.crop(Rect::new(0, 0, width, height));
        }
        VideoFrame {
            pts_ms: self.pts_ms,
            surface,
        }
    }
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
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

/// Non-blocking single-pass stepped MPEG-1/2 A/V decoder used on `wasm32`
/// (and tested natively). Reads each file range exactly once and emits both
/// video frames and incremental audio chunks without blocking on a full-file
/// audio pre-scan.
struct SteppedDecoder {
    per_frame: f64,
    size: Option<(i32, i32)>,
    file: Option<Box<dyn game_fs::ReadSeek>>,
    read_buf: Vec<u8>,
    audio_pipeline: na_mpeg2_decoder::MpegAudioPipeline,
    pending_audio: VecDeque<MovieAudioChunk>,
    pending_audio_ms: u64,
    demux: na_mpeg2_decoder::Demuxer,
    decoder: na_mpeg2_decoder::Decoder,
    packets: VecDeque<na_mpeg2_decoder::Packet>,
    queued_packet_bytes: usize,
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
        let file = if supported {
            game_fs::open(path).ok()
        } else {
            None
        };
        let video_done = file.is_none();
        Self {
            per_frame,
            size,
            file,
            read_buf: vec![0u8; STEPPED_CHUNK],
            audio_pipeline: na_mpeg2_decoder::MpegAudioPipeline::new(),
            pending_audio: VecDeque::new(),
            pending_audio_ms: 0,
            demux: na_mpeg2_decoder::Demuxer::new_auto(),
            decoder: na_mpeg2_decoder::Decoder::new(),
            packets: VecDeque::new(),
            queued_packet_bytes: 0,
            pts: None,
            sent_end: false,
            flushed: false,
            tail: VecDeque::new(),
            frame_index: 0,
            video_done,
        }
    }

    fn drain_audio(&mut self, out: &mut Vec<MovieAudioChunk>) {
        out.extend(self.pending_audio.drain(..));
        self.pending_audio_ms = 0;
    }

    /// Reads one `STEPPED_CHUNK` from `self.file`, demuxing compressed video
    /// packets into `self.packets` and decoding interleaved audio into
    /// `self.pending_audio`. Returns bytes read (`0` on EOF/error).
    fn read_one_chunk(&mut self) -> usize {
        let Some(file) = self.file.as_mut() else {
            return 0;
        };
        match file.read(&mut self.read_buf) {
            Ok(0) | Err(_) => {
                self.file = None;
                0
            }
            Ok(read) => {
                let slice = &self.read_buf[..read];
                for packet in self.demux.push(slice, None) {
                    if packet.stream_type == na_mpeg2_decoder::StreamType::MpegVideo {
                        self.queued_packet_bytes += packet.data.len();
                        self.packets.push_back(packet);
                    }
                }
                let pending_audio = &mut self.pending_audio;
                let pending_audio_ms = &mut self.pending_audio_ms;
                let _ = self.audio_pipeline.push_with(slice, None, |chunk| {
                    if !chunk.samples.is_empty() && chunk.sample_rate > 0 && chunk.channels > 0 {
                        let audio_chunk = MovieAudioChunk {
                            rate: chunk.sample_rate,
                            channels: chunk.channels,
                            samples: chunk.samples,
                        };
                        *pending_audio_ms = pending_audio_ms.saturating_add(audio_chunk.duration_ms());
                        pending_audio.push_back(audio_chunk);
                    }
                });
                read
            }
        }
    }

    /// Demuxes ahead (without decoding video frames) so the audio ring stays
    /// filled to `target_ms`, absorbing I-frame decode spikes and Range fetch
    /// latency without audio stutter.
    fn pump_audio(&mut self, already_buffered_ms: u64, target_ms: u64, max_bytes: usize) {
        let mut bytes_read = 0usize;
        while already_buffered_ms.saturating_add(self.pending_audio_ms) < target_ms
            && bytes_read < max_bytes
            && self.file.is_some()
            && self.queued_packet_bytes < STEPPED_MAX_QUEUED_PACKET_BYTES
        {
            let read = self.read_one_chunk();
            if read == 0 {
                break;
            }
            bytes_read += read;
        }
    }

    /// Pulls at most one decoded raw MPEG video frame within a bounded per-tick
    /// I/O budget, decoding interleaved MPEG/AC-3/LPCM audio from the same
    /// single-pass reads. Returns `Ok(Some(frame))`, `Ok(None)` if budget was
    /// reached without a new frame yet, or `Err(())` once the video stream ends.
    fn next_raw_video_frame(&mut self) -> Result<Option<RawVideoFrame>, ()> {
        if self.video_done {
            return Err(());
        }
        let mut bytes_read = 0usize;
        loop {
            let frame = if let Some(frame) = self.tail.pop_front() {
                Some(frame)
            } else {
                match self.decoder.decode_shared_limited(&[], self.pts, 1) {
                    Ok(mut frames) => frames.pop(),
                    Err(_) => {
                        self.video_done = true;
                        self.file = None;
                        return Err(());
                    }
                }
            };
            if let Some(frame) = frame {
                let pts_ms = frame
                    .pts_90k
                    .map_or((self.frame_index as f64 * self.per_frame) as i64, |pts| {
                        pts / 90
                    });
                self.frame_index += 1;
                return Ok(Some(RawVideoFrame {
                    pts_ms,
                    frame,
                    size: self.size,
                }));
            }
            if let Some(packet) = self.packets.pop_front() {
                self.queued_packet_bytes = self.queued_packet_bytes.saturating_sub(packet.data.len());
                if packet.stream_type == na_mpeg2_decoder::StreamType::MpegVideo {
                    self.pts = packet.pts_90k;
                    if self
                        .decoder
                        .decode_shared_limited(&packet.data, self.pts, 0)
                        .is_err()
                    {
                        self.video_done = true;
                        self.file = None;
                        return Err(());
                    }
                }
                continue;
            }
            if self.file.is_some() {
                if bytes_read >= STEPPED_MAX_BYTES_PER_TICK {
                    return Ok(None);
                }
                let read = self.read_one_chunk();
                if read > 0 {
                    bytes_read += read;
                    continue;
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
        self.file = None;
        self.video_done = true;
        self.packets.clear();
        self.queued_packet_bytes = 0;
        self.tail.clear();
        self.pending_audio.clear();
        self.pending_audio_ms = 0;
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

enum PendingFrame {
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    Converted(VideoFrame),
    Raw(RawVideoFrame),
}

impl PendingFrame {
    fn pts_ms(&self) -> i64 {
        match self {
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            Self::Converted(frame) => frame.pts_ms,
            Self::Raw(frame) => frame.pts_ms,
        }
    }

    fn into_surface(self) -> Surface {
        match self {
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            Self::Converted(frame) => frame.surface,
            Self::Raw(frame) => frame.into_video_frame().surface,
        }
    }
}

pub struct Movie {
    pub path: PathBuf,
    /// Where the picture goes (the whole screen when empty).
    pub dest: Option<Rect>,
    pub looped: bool,
    backend: Backend,
    created: u64,
    started: Option<u64>,
    pending: Option<PendingFrame>,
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

    /// Drains any newly decoded incremental audio chunks produced by the
    /// single-pass stepped decoder.
    pub fn drain_audio_chunks(&mut self) -> Vec<MovieAudioChunk> {
        let mut out = Vec::new();
        match &mut self.backend {
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            Backend::Threaded { .. } => {}
            Backend::Stepped(stepped) => stepped.drain_audio(&mut out),
        }
        out
    }

    /// Advances to `now`; false once the movie has ended.
    pub fn update(&mut self, now: u64) -> bool {
        self.update_with_audio_buffer(now, 0)
    }

    /// Advances to `now`, keeping stepped movie audio prebuffered to absorb
    /// video decode spikes and async Range-read jitter without stuttering.
    pub fn update_with_audio_buffer(&mut self, now: u64, audio_buffered_ms: u64) -> bool {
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
                Backend::Stepped(stepped) => {
                    // Decode the first video frame and prebuffer ~250 ms of
                    // audio before starting the playback clock so audio sample 0
                    // and video frame 0 begin together without an initial underrun.
                    if self.pending.is_none() && !self.video_done {
                        match stepped.next_raw_video_frame() {
                            Ok(Some(frame)) => self.pending = Some(PendingFrame::Raw(frame)),
                            Ok(None) => {}
                            Err(()) => self.video_done = true,
                        }
                    }
                    stepped.pump_audio(
                        audio_buffered_ms,
                        STEPPED_AUDIO_PREBUFFER_MS,
                        STEPPED_MAX_BYTES_PER_TICK,
                    );
                    let total_audio = audio_buffered_ms.saturating_add(stepped.pending_audio_ms);
                    let ready = self.video_done
                        || (self.pending.is_some()
                            && (total_audio >= STEPPED_AUDIO_PREBUFFER_MS
                                || stepped.file.is_none()
                                || now >= self.created + STEPPED_PREBUFFER_TIMEOUT_MS));
                    if !ready {
                        return true;
                    }
                    self.started = Some(now);
                }
            }
        }
        let elapsed = now.saturating_sub(self.started.expect("started")) as i64;
        let mut stepped_decoded = 0usize;
        let mut latest_due: Option<PendingFrame> = None;
        loop {
            if self.pending.is_none() {
                match &mut self.backend {
                    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
                    Backend::Threaded { video, .. } => match video.try_recv() {
                        Ok(frame) => self.pending = Some(PendingFrame::Converted(frame)),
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
                        match stepped.next_raw_video_frame() {
                            Ok(Some(frame)) => {
                                stepped_decoded += 1;
                                self.pending = Some(PendingFrame::Raw(frame));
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
            let pts_ms = frame.pts_ms();
            let first = *self.first_pts.get_or_insert(pts_ms);
            if pts_ms - first > elapsed {
                break;
            }
            latest_due = self.pending.take();
        }
        if let Some(due) = latest_due {
            self.current = Some(Rc::new(due.into_surface()));
        }
        match &mut self.backend {
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            Backend::Threaded { .. } => {}
            Backend::Stepped(stepped) => {
                stepped.pump_audio(
                    audio_buffered_ms,
                    STEPPED_AUDIO_TARGET_MS,
                    STEPPED_AUDIO_PUMP_MAX_BYTES,
                );
            }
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

    #[test]
    fn movie_audio_chunk_computes_duration_ms() {
        let chunk = MovieAudioChunk {
            rate: 48_000,
            channels: 2,
            samples: vec![0.0; 48_000 * 2 / 4], // 250 ms stereo
        };
        assert_eq!(chunk.duration_ms(), 250);
    }

    #[test]
    #[ignore = "set REALLIVE_TEST_MPG=/path/to/movie.mpg to profile stepped A/V buffering"]
    fn stepped_decoder_maintains_audio_cushion_without_underrun() {
        let path = PathBuf::from(
            std::env::var("REALLIVE_TEST_MPG").expect("set REALLIVE_TEST_MPG"),
        );
        let mut movie = Movie::with_backend(
            path.clone(),
            None,
            false,
            0,
            Backend::Stepped(Box::new(SteppedDecoder::open(&path))),
        );
        let mut now = 0u64;
        let mut buffered_frames: f64 = 0.0;
        let mut rate = 48_000u32;
        let mut min_ms = u64::MAX;
        let mut max_ms = 0u64;
        let mut underruns = 0u32;
        let mut frames_shown = 0u32;
        let mut max_tick_ms = 0.0f64;
        let mut started_at_tick = None;
        let mut last_ptr = None;

        for tick in 0..600u32 {
            // Simulate a 120 ms main-thread / network stall mid-playback.
            let dt = if tick == 200 || tick == 400 { 120 } else { 16 };
            now += dt;
            if movie.started() {
                let consumed = (dt as f64 / 1000.0) * f64::from(rate);
                if buffered_frames < consumed {
                    underruns += 1;
                    buffered_frames = 0.0;
                } else {
                    buffered_frames -= consumed;
                }
            }
            let cur_ms = (buffered_frames * 1000.0 / f64::from(rate)) as u64;
            let t0 = std::time::Instant::now();
            let running = movie.update_with_audio_buffer(now, cur_ms);
            let tick_ms = t0.elapsed().as_secs_f64() * 1000.0;
            max_tick_ms = max_tick_ms.max(tick_ms);
            for chunk in movie.drain_audio_chunks() {
                rate = chunk.rate;
                buffered_frames += (chunk.samples.len() / usize::from(chunk.channels.max(1))) as f64;
            }
            if movie.started() {
                if started_at_tick.is_none() {
                    started_at_tick = Some((tick, (buffered_frames * 1000.0 / f64::from(rate)) as u64));
                }
                let post_ms = (buffered_frames * 1000.0 / f64::from(rate)) as u64;
                min_ms = min_ms.min(post_ms);
                max_ms = max_ms.max(post_ms);
            }
            if let Some(cur) = &movie.current {
                let ptr = Rc::as_ptr(cur);
                if last_ptr != Some(ptr) {
                    last_ptr = Some(ptr);
                    frames_shown += 1;
                }
            }
            if !running {
                break;
            }
        }
        eprintln!(
            "stepped profile: started={started_at_tick:?}, frames_shown={frames_shown}, \
             audio_ms=[{min_ms}..{max_ms}], underruns={underruns}, max_tick_ms={max_tick_ms:.2}"
        );
        assert!(started_at_tick.is_some());
        assert_eq!(underruns, 0, "stepped movie audio underran during playback");
        assert!(min_ms >= 200, "audio cushion dipped too low: {min_ms} ms");
    }
}
