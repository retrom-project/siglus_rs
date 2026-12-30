//! File access for the game engines.
//!
//! On native targets every function is a thin wrapper around `std::fs`.  On
//! the web (`wasm32-unknown-unknown`) there is no filesystem: the host
//! indexes the game directory and exposes metadata-only queries plus bounded
//! JSPI range reads (`siglusFileExists`, `siglusFileSize`,
//! `siglusReadFileRange`, `siglusListDir`) and writable overlay hooks
//! (`siglusWriteFile`, `siglusCreateDir`, `siglusRemoveFile`).  Paths are
//! relative to the game root and use `/` separators.

use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

pub mod text_hook;

const RANGE_CHUNK_BYTES: usize = 256 * 1024;
const READER_BUFFER_BYTES: usize = 64 * 1024;

/// A readable, seekable file.
pub trait ReadSeek: Read + Seek {}
impl<T: Read + Seek> ReadSeek for T {}

/// Seekable reader over a range-fetch callback with a small read-ahead buffer.
struct RangeReader<F> {
    len: u64,
    pos: u64,
    buf_start: u64,
    buf: Vec<u8>,
    chunk_size: usize,
    fetch: F,
}

impl<F> RangeReader<F>
where
    F: FnMut(u64, usize) -> io::Result<Vec<u8>>,
{
    fn new(len: u64, chunk_size: usize, fetch: F) -> Self {
        Self {
            len,
            pos: 0,
            buf_start: 0,
            buf: Vec::new(),
            chunk_size: chunk_size.max(1),
            fetch,
        }
    }
}

impl<F> Read for RangeReader<F>
where
    F: FnMut(u64, usize) -> io::Result<Vec<u8>>,
{
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() || self.pos >= self.len {
            return Ok(0);
        }
        let remaining = (self.len - self.pos) as usize;
        let buf_end = self.buf_start.saturating_add(self.buf.len() as u64);
        if self.pos >= self.buf_start && self.pos < buf_end {
            let offset = (self.pos - self.buf_start) as usize;
            let count = out.len().min(self.buf.len() - offset);
            out[..count].copy_from_slice(&self.buf[offset..offset + count]);
            self.pos += count as u64;
            return Ok(count);
        }
        if out.len() >= self.chunk_size {
            let want = out.len().min(remaining).min(RANGE_CHUNK_BYTES);
            let data = (self.fetch)(self.pos, want)?;
            let count = data.len().min(want);
            out[..count].copy_from_slice(&data[..count]);
            self.pos += count as u64;
            return Ok(count);
        }
        let want = self.chunk_size.min(remaining);
        let data = (self.fetch)(self.pos, want)?;
        if data.is_empty() {
            return Ok(0);
        }
        self.buf_start = self.pos;
        self.buf = data;
        let count = out.len().min(self.buf.len());
        out[..count].copy_from_slice(&self.buf[..count]);
        self.pos += count as u64;
        Ok(count)
    }
}

impl<F> Seek for RangeReader<F> {
    fn seek(&mut self, style: SeekFrom) -> io::Result<u64> {
        let base: i128 = match style {
            SeekFrom::Start(offset) => i128::from(offset),
            SeekFrom::Current(delta) => i128::from(self.pos) + i128::from(delta),
            SeekFrom::End(delta) => i128::from(self.len) + i128::from(delta),
        };
        if base < 0 || base > i128::from(u64::MAX) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid seek to a negative or overflowing position",
            ));
        }
        self.pos = base as u64;
        Ok(self.pos)
    }
}

/// One directory entry, shaped like [`std::fs::DirEntry`].
#[derive(Debug, Clone)]
pub struct DirEntry {
    path: PathBuf,
    name: String,
    is_dir: bool,
}

impl DirEntry {
    pub fn path(&self) -> PathBuf {
        self.path.clone()
    }

    pub fn file_name(&self) -> std::ffi::OsString {
        self.name.clone().into()
    }

    pub fn is_dir(&self) -> bool {
        self.is_dir
    }

    pub fn is_file(&self) -> bool {
        !self.is_dir
    }
}

pub type ReadDir = std::vec::IntoIter<io::Result<DirEntry>>;

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
mod imp {
    use super::*;
    use std::fs;

    pub fn read(path: &Path) -> io::Result<Vec<u8>> {
        fs::read(path)
    }

    pub fn read_range(path: &Path, offset: u64, length: usize) -> io::Result<Vec<u8>> {
        let mut file = fs::File::open(path)?;
        let total = file.metadata()?.len();
        if offset > total || length as u64 > total - offset {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                format!("range {offset}+{length} out of bounds for {}", path.display()),
            ));
        }
        let mut out = Vec::new();
        out.try_reserve_exact(length)
            .map_err(|err| io::Error::new(io::ErrorKind::OutOfMemory, err))?;
        out.resize(length, 0);
        if length == 0 {
            return Ok(out);
        }
        file.seek(SeekFrom::Start(offset))?;
        file.read_exact(&mut out)?;
        Ok(out)
    }

    pub fn write(path: &Path, bytes: &[u8]) -> io::Result<()> {
        fs::write(path, bytes)
    }

    pub fn create_dir_all(path: &Path) -> io::Result<()> {
        fs::create_dir_all(path)
    }

    pub fn remove_file(path: &Path) -> io::Result<()> {
        fs::remove_file(path)
    }

    pub fn remove_dir_all(path: &Path) -> io::Result<()> {
        fs::remove_dir_all(path)
    }

    pub fn read_dir(path: &Path) -> io::Result<ReadDir> {
        let mut out = Vec::new();
        for entry in fs::read_dir(path)? {
            out.push(entry.map(|entry| DirEntry {
                path: entry.path(),
                name: entry.file_name().to_string_lossy().into_owned(),
                is_dir: entry.file_type().map(|t| t.is_dir()).unwrap_or(false)
                    || entry.path().is_dir(),
            }));
        }
        Ok(out.into_iter())
    }

    pub fn is_file(path: &Path) -> bool {
        path.is_file()
    }

    pub fn is_dir(path: &Path) -> bool {
        path.is_dir()
    }

    pub fn file_len(path: &Path) -> io::Result<u64> {
        Ok(fs::metadata(path)?.len())
    }

    pub fn open(path: &Path) -> io::Result<Box<dyn ReadSeek>> {
        Ok(Box::new(fs::File::open(path)?))
    }

    pub fn canonicalize(path: &Path) -> io::Result<PathBuf> {
        fs::canonicalize(path)
    }
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
mod imp {
    use super::*;
    use js_sys::{Array, Uint8Array};
    use wasm_bindgen::prelude::*;

    #[wasm_bindgen]
    extern "C" {
        #[wasm_bindgen(js_name = siglusFileExists)]
        fn js_exists(path: &str) -> bool;
        #[wasm_bindgen(js_name = siglusFileSize)]
        fn js_file_size(path: &str) -> f64;
        #[wasm_bindgen(catch, js_name = siglusReadFileRange)]
        fn js_read_range(path: &str, offset: f64, length: u32) -> Result<Uint8Array, JsValue>;
        #[wasm_bindgen(js_name = siglusListDir)]
        fn js_list(path: &str) -> Array;
        #[wasm_bindgen(catch, js_name = siglusWriteFile)]
        fn js_write(path: &str, bytes: &[u8]) -> Result<(), JsValue>;
        #[wasm_bindgen(catch, js_name = siglusCreateDir)]
        fn js_create_dir(path: &str) -> Result<(), JsValue>;
        #[wasm_bindgen(catch, js_name = siglusRemoveFile)]
        fn js_remove(path: &str) -> Result<(), JsValue>;
    }

    /// Relative `/`-separated form used by the host's file index.
    pub(crate) fn key(path: &Path) -> String {
        let text = path.to_string_lossy().replace('\\', "/");
        let mut parts: Vec<&str> = Vec::new();
        for part in text.split('/') {
            match part {
                "" | "." => {}
                ".." => {
                    parts.pop();
                }
                other => parts.push(other),
            }
        }
        parts.join("/")
    }

    fn js_error(error: JsValue) -> io::Error {
        let text = error
            .as_string()
            .or_else(|| {
                js_sys::Reflect::get(&error, &JsValue::from_str("message"))
                    .ok()?
                    .as_string()
            })
            .unwrap_or_else(|| "JavaScript error".to_owned());
        io::Error::other(text)
    }

    fn not_found(path: &Path) -> io::Error {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!("{} not found", path.display()),
        )
    }

    fn children(key: &str) -> Vec<String> {
        js_list(key)
            .iter()
            .filter_map(|value| value.as_string())
            .collect()
    }

    fn key_file_len(key: &str, path: &Path) -> io::Result<u64> {
        if key.is_empty() || !js_exists(key) {
            return Err(not_found(path));
        }
        let size = js_file_size(key);
        if !size.is_finite() || size < 0.0 || size.fract() != 0.0 || size > 9_007_199_254_740_991.0
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("invalid browser resource size for {}", path.display()),
            ));
        }
        Ok(size as u64)
    }

    fn read_key_range(key: &str, path: &Path, offset: u64, length: usize) -> io::Result<Vec<u8>> {
        let total = key_file_len(key, path)?;
        if offset > total || length as u64 > total - offset {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                format!("browser resource range out of bounds: {}", path.display()),
            ));
        }
        let mut out = Vec::new();
        out.try_reserve_exact(length)
            .map_err(|err| io::Error::new(io::ErrorKind::OutOfMemory, err))?;
        out.resize(length, 0);
        for (index, chunk) in out.chunks_mut(RANGE_CHUNK_BYTES).enumerate() {
            let start = offset + (index * RANGE_CHUNK_BYTES) as u64;
            let array = js_read_range(key, start as f64, chunk.len() as u32).map_err(js_error)?;
            if array.length() as usize != chunk.len() {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    format!("truncated browser resource range: {}", path.display()),
                ));
            }
            array.copy_to(chunk);
        }
        Ok(out)
    }

    pub fn read(path: &Path) -> io::Result<Vec<u8>> {
        let key = key(path);
        let total = key_file_len(&key, path)?;
        let length = usize::try_from(total).map_err(|_| {
            io::Error::new(
                io::ErrorKind::OutOfMemory,
                format!("browser resource too large to read whole: {}", path.display()),
            )
        })?;
        read_key_range(&key, path, 0, length)
    }

    pub fn read_range(path: &Path, offset: u64, length: usize) -> io::Result<Vec<u8>> {
        let key = key(path);
        read_key_range(&key, path, offset, length)
    }

    pub fn write(path: &Path, bytes: &[u8]) -> io::Result<()> {
        js_write(&key(path), bytes).map_err(js_error)
    }

    pub fn create_dir_all(path: &Path) -> io::Result<()> {
        let key = key(path);
        if key.is_empty() {
            return Ok(());
        }
        js_create_dir(&key).map_err(js_error)
    }

    pub fn remove_file(path: &Path) -> io::Result<()> {
        js_remove(&key(path)).map_err(js_error)
    }

    pub fn remove_dir_all(path: &Path) -> io::Result<()> {
        let key = key(path);
        for child in children(&key) {
            let child = if key.is_empty() {
                child
            } else {
                format!("{key}/{child}")
            };
            let child = Path::new(&child);
            if is_dir(child) {
                remove_dir_all(child)?;
            } else {
                remove_file(child)?;
            }
        }
        Ok(())
    }

    pub fn read_dir(path: &Path) -> io::Result<ReadDir> {
        if !is_dir(path) {
            return Err(not_found(path));
        }
        let key = key(path);
        let out: Vec<_> = children(&key)
            .into_iter()
            .map(|name| {
                let child = path.join(&name);
                let is_dir = !js_exists(&super::imp::key(&child));
                Ok(DirEntry {
                    path: child,
                    name,
                    is_dir,
                })
            })
            .collect();
        Ok(out.into_iter())
    }

    pub fn is_file(path: &Path) -> bool {
        let key = key(path);
        !key.is_empty() && js_exists(&key)
    }

    pub fn is_dir(path: &Path) -> bool {
        let key = key(path);
        key.is_empty() || (!js_exists(&key) && js_list(&key).length() > 0)
    }

    pub fn file_len(path: &Path) -> io::Result<u64> {
        let key = key(path);
        key_file_len(&key, path)
    }

    pub fn open(path: &Path) -> io::Result<Box<dyn ReadSeek>> {
        let key = key(path);
        let len = key_file_len(&key, path)?;
        let display_path = path.to_path_buf();
        Ok(Box::new(RangeReader::new(
            len,
            READER_BUFFER_BYTES,
            move |offset, length| read_key_range(&key, &display_path, offset, length),
        )))
    }

    pub fn canonicalize(path: &Path) -> io::Result<PathBuf> {
        let key = key(path);
        if key.is_empty() || js_exists(&key) || is_dir(path) {
            Ok(PathBuf::from(key))
        } else {
            Err(not_found(path))
        }
    }
}

pub fn read(path: impl AsRef<Path>) -> io::Result<Vec<u8>> {
    imp::read(path.as_ref())
}

pub fn read_range(path: impl AsRef<Path>, offset: u64, length: usize) -> io::Result<Vec<u8>> {
    imp::read_range(path.as_ref(), offset, length)
}

pub fn read_to_string(path: impl AsRef<Path>) -> io::Result<String> {
    String::from_utf8(read(path)?)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

pub fn write(path: impl AsRef<Path>, bytes: impl AsRef<[u8]>) -> io::Result<()> {
    imp::write(path.as_ref(), bytes.as_ref())
}

pub fn create_dir_all(path: impl AsRef<Path>) -> io::Result<()> {
    imp::create_dir_all(path.as_ref())
}

pub fn remove_file(path: impl AsRef<Path>) -> io::Result<()> {
    imp::remove_file(path.as_ref())
}

pub fn remove_dir_all(path: impl AsRef<Path>) -> io::Result<()> {
    imp::remove_dir_all(path.as_ref())
}

pub fn read_dir(path: impl AsRef<Path>) -> io::Result<ReadDir> {
    imp::read_dir(path.as_ref())
}

pub fn is_file(path: impl AsRef<Path>) -> bool {
    imp::is_file(path.as_ref())
}

pub fn is_dir(path: impl AsRef<Path>) -> bool {
    imp::is_dir(path.as_ref())
}

pub fn exists(path: impl AsRef<Path>) -> bool {
    is_file(path.as_ref()) || is_dir(path.as_ref())
}

pub fn file_len(path: impl AsRef<Path>) -> io::Result<u64> {
    imp::file_len(path.as_ref())
}

pub fn open(path: impl AsRef<Path>) -> io::Result<Box<dyn ReadSeek>> {
    imp::open(path.as_ref())
}

pub fn canonicalize(path: impl AsRef<Path>) -> io::Result<PathBuf> {
    imp::canonicalize(path.as_ref())
}

static HOST_FONTS: std::sync::Mutex<Vec<std::sync::Arc<Vec<u8>>>> =
    std::sync::Mutex::new(Vec::new());
static DEFAULT_HOST_FONT: std::sync::Mutex<Option<std::sync::Arc<Vec<u8>>>> =
    std::sync::Mutex::new(None);
static STATIC_HOST_FONTS: std::sync::Mutex<Vec<&'static [u8]>> =
    std::sync::Mutex::new(Vec::new());
static TEXT_HOOK: std::sync::Mutex<Option<std::sync::Arc<text_hook::TextHook>>> =
    std::sync::Mutex::new(None);

/// Installs an `RTXTTHK1` text hook table for subsequent game sessions.
pub fn set_text_hook(bytes: &[u8]) -> Result<(), String> {
    let parsed = text_hook::TextHook::parse(bytes)?;
    set_text_hook_instance(Some(std::sync::Arc::new(parsed)));
    Ok(())
}

/// Replaces the current session text hook directly.
pub fn set_text_hook_instance(hook: Option<std::sync::Arc<text_hook::TextHook>>) {
    match TEXT_HOOK.lock() {
        Ok(mut slot) => *slot = hook,
        Err(poisoned) => *poisoned.into_inner() = hook,
    }
}

/// Clears any installed session text hook so hooks never leak across runs.
pub fn clear_text_hook() {
    set_text_hook_instance(None);
}

/// Returns the currently installed session text hook, if any.
pub fn text_hook() -> Option<std::sync::Arc<text_hook::TextHook>> {
    match TEXT_HOOK.lock() {
        Ok(slot) => slot.clone(),
        Err(poisoned) => poisoned.into_inner().clone(),
    }
}

/// Canonical 24-character Simplified Chinese coverage probe used to decide
/// whether a game-bundled or overlay font natively covers Simplified Chinese
/// under `font_priority`.
pub const SC_COVERAGE_PROBE: &[char] = &[
    '这', '们', '说', '没', '对', '让', '还', '进',
    '给', '过', '会', '来', '着', '里', '么', '为',
    '种', '样', '点', '头', '鲷', '邋', '遢', '骤',
];

/// Returns `true` when every character in [`SC_COVERAGE_PROBE`] has a glyph.
pub fn font_supports_sc(mut has_glyph: impl FnMut(char) -> bool) -> bool {
    SC_COVERAGE_PROBE.iter().all(|&ch| has_glyph(ch))
}

/// Whether the installed text hook requests CJK font priority.
pub fn text_hook_font_priority() -> bool {
    text_hook().is_some_and(|hook| hook.font_priority())
}

/// Registers a font file supplied by the host app (for example the system
/// CJK font on iOS, or a font the web page downloaded).  Engines try host
/// fonts before their built-in lists of system font paths.
pub fn add_host_font(bytes: Vec<u8>) {
    if let Ok(mut fonts) = HOST_FONTS.lock() {
        fonts.push(std::sync::Arc::new(bytes));
    }
}

/// Registers an embedded static font slice without copying its bytes.
pub fn add_static_host_font(bytes: &'static [u8]) {
    if let Ok(mut fonts) = STATIC_HOST_FONTS.lock() {
        let already = fonts
            .iter()
            .any(|existing| existing.as_ptr() == bytes.as_ptr() && existing.len() == bytes.len());
        if !already {
            fonts.push(bytes);
        }
    }
}

/// Registers a host font by path (read with `std::fs`, not the game index).
pub fn add_host_font_path(path: impl AsRef<Path>) -> io::Result<()> {
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    {
        add_host_font(std::fs::read(path)?);
        Ok(())
    }
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    {
        add_host_font(read(path)?);
        Ok(())
    }
}

/// Clears all dynamically registered host fonts (for per-session overlay isolation).
pub fn clear_host_fonts() {
    if let Ok(mut fonts) = HOST_FONTS.lock() {
        fonts.clear();
    }
}

/// Registers a host-provided default fallback font (used by browser builds that
/// strip the compile-time embedded font from the Wasm binary). This font sits in
/// the fallback tier below explicit overlay and game-bundled fonts, rather than
/// overriding game-bundled faces like [`add_host_font`].
pub fn set_default_host_font(bytes: Vec<u8>) {
    let slot = Some(std::sync::Arc::new(bytes));
    match DEFAULT_HOST_FONT.lock() {
        Ok(mut current) => *current = slot,
        Err(poisoned) => *poisoned.into_inner() = slot,
    }
}

/// Clears any host-provided default fallback font so fonts never leak across sessions.
pub fn clear_default_host_font() {
    match DEFAULT_HOST_FONT.lock() {
        Ok(mut current) => *current = None,
        Err(poisoned) => *poisoned.into_inner() = None,
    }
}

/// Returns the currently installed host-provided default fallback font, if any.
pub fn default_host_font() -> Option<std::sync::Arc<Vec<u8>>> {
    match DEFAULT_HOST_FONT.lock() {
        Ok(current) => current.clone(),
        Err(poisoned) => poisoned.into_inner().clone(),
    }
}

/// Fonts registered with [`add_host_font`], oldest first.
pub fn host_fonts() -> Vec<std::sync::Arc<Vec<u8>>> {
    HOST_FONTS
        .lock()
        .map(|fonts| fonts.clone())
        .unwrap_or_default()
}

/// Embedded static fonts registered with [`add_static_host_font`], oldest first.
pub fn static_host_fonts() -> Vec<&'static [u8]> {
    STATIC_HOST_FONTS
        .lock()
        .map(|fonts| fonts.clone())
        .unwrap_or_default()
}

/// Well-known CJK system font files on Android.
pub const ANDROID_CJK_FONTS: &[&str] = &[
    "/system/fonts/NotoSansCJK-Regular.ttc",
    "/system/fonts/NotoSerifCJK-Regular.ttc",
    "/system/fonts/DroidSansJapanese.ttf",
    "/system/fonts/DroidSansFallbackFull.ttf",
    "/system/fonts/DroidSansFallback.ttf",
];

/// Reads at most `len` bytes from the start of a file without downloading the rest.
pub fn read_head(path: impl AsRef<Path>, len: usize) -> Vec<u8> {
    let path = path.as_ref();
    let Ok(total) = file_len(path) else {
        return Vec::new();
    };
    let take = (len as u64).min(total) as usize;
    if take == 0 {
        return Vec::new();
    }
    read_range(path, 0, take).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    #[test]
    fn native_round_trip() {
        let dir = std::env::temp_dir().join(format!("game-fs-{}", std::process::id()));
        let _ = remove_dir_all(&dir);
        create_dir_all(dir.join("sub")).unwrap();
        write(dir.join("sub/a.bin"), b"hello world").unwrap();
        assert!(is_dir(dir.join("sub")));
        assert!(is_file(dir.join("sub/a.bin")));
        assert_eq!(file_len(dir.join("sub/a.bin")).unwrap(), 11);
        assert_eq!(read_head(dir.join("sub/a.bin"), 2), b"he");
        assert_eq!(read_head(dir.join("sub/a.bin"), 64), b"hello world");
        assert_eq!(read_range(dir.join("sub/a.bin"), 6, 5).unwrap(), b"world");
        assert!(read_range(dir.join("sub/a.bin"), 8, 5).is_err());
        let names: Vec<_> = read_dir(dir.join("sub"))
            .unwrap()
            .flatten()
            .map(|e| e.file_name())
            .collect();
        assert_eq!(names, vec![std::ffi::OsString::from("a.bin")]);
        remove_dir_all(&dir).unwrap();
        assert!(!exists(&dir));
    }

    #[test]
    fn range_reader_buffers_seeks_and_stays_bounded() {
        let backing: Vec<u8> = (0u8..=255).cycle().take(1024).collect();
        let calls: Rc<RefCell<Vec<(u64, usize)>>> = Rc::new(RefCell::new(Vec::new()));
        let calls_ref = calls.clone();
        let data_ref = backing.clone();
        let mut reader = RangeReader::new(backing.len() as u64, 64, move |offset, len| {
            calls_ref.borrow_mut().push((offset, len));
            let start = offset as usize;
            Ok(data_ref[start..start + len].to_vec())
        });
        // Opening performs zero range calls.
        assert!(calls.borrow().is_empty());
        // Seeking performs zero range calls.
        assert_eq!(reader.seek(SeekFrom::Start(100)).unwrap(), 100);
        assert!(calls.borrow().is_empty());
        // Two small reads inside one 64-byte buffer trigger only one fetch.
        let mut small = [0u8; 16];
        reader.read_exact(&mut small).unwrap();
        assert_eq!(small, &backing[100..116]);
        reader.read_exact(&mut small).unwrap();
        assert_eq!(small, &backing[116..132]);
        assert_eq!(*calls.borrow(), vec![(100, 64)]);
        // Seek from end and read directly.
        assert_eq!(reader.seek(SeekFrom::End(-10)).unwrap(), 1014);
        let mut tail = Vec::new();
        reader.read_to_end(&mut tail).unwrap();
        assert_eq!(tail, &backing[1014..]);
        assert_eq!(*calls.borrow(), vec![(100, 64), (1014, 10)]);
        // Negative seek errors cleanly.
        assert!(reader.seek(SeekFrom::Start(0)).is_ok());
        assert!(reader.seek(SeekFrom::Current(-1)).is_err());
    }

    #[test]
    fn sc_coverage_probe_requires_all_24_canonical_characters() {
        assert_eq!(SC_COVERAGE_PROBE.len(), 24);
        assert!(font_supports_sc(|ch| SC_COVERAGE_PROBE.contains(&ch)));
        for missing in ['鲷', '邋', '遢', '骤', '这'] {
            assert!(!font_supports_sc(|ch| {
                ch != missing && SC_COVERAGE_PROBE.contains(&ch)
            }));
        }
    }

    #[test]
    fn default_host_font_round_trips_independently_of_overlay_host_fonts() {
        clear_default_host_font();
        clear_host_fonts();
        assert!(default_host_font().is_none());

        set_default_host_font(b"OTTO-default".to_vec());
        add_host_font(b"overlay-font".to_vec());
        assert_eq!(
            default_host_font().as_deref().map(Vec::as_slice),
            Some(b"OTTO-default".as_slice())
        );
        assert_eq!(host_fonts().len(), 1);

        // Clearing overlay host fonts must not clear the default fallback font.
        clear_host_fonts();
        assert!(host_fonts().is_empty());
        assert_eq!(
            default_host_font().as_deref().map(Vec::as_slice),
            Some(b"OTTO-default".as_slice())
        );

        // Replacing and clearing the default host font updates the slot cleanly.
        set_default_host_font(b"OTTO-pan-cjk".to_vec());
        assert_eq!(
            default_host_font().as_deref().map(Vec::as_slice),
            Some(b"OTTO-pan-cjk".as_slice())
        );
        clear_default_host_font();
        assert!(default_host_font().is_none());
    }
}
