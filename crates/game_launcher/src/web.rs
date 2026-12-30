//! Browser API (wasm-bindgen) for the web launcher page.
//!
//! The page registers the folder the user picked with the `game_fs` index
//! (the `siglusFileExists`/`siglusReadFile`/`siglusListDir` functions) and
//! then probes games and runs RealLive/AVG32 games frame by frame here.
//! SiglusEngine games keep using `start_siglus_from_directory`.

use std::path::Path;

use wasm_bindgen::prelude::*;

use crate::json::Value;
use crate::nls::Nls;
use crate::probe;
use crate::runtime::{self, FramebufferGame, GameKey, PointerButton};

// Keep SiglusEngine Retrom wasm-bindgen exports linked into the unified cdylib.
pub use siglus_scene_vm::retrom_host::{
    RetromGame, RetromRenderer, retrom_clear_default_font, retrom_clear_text_hook,
    retrom_resource_key, retrom_set_default_font, retrom_set_language_code, retrom_set_text_hook,
};
pub use siglus_scene_vm::wasm_vfs::siglus_wasm_vfs_read_len;

fn js_error(error: impl std::fmt::Display) -> JsValue {
    JsValue::from_str(&format!("{error:#}"))
}

fn vk_to_game_key(code: i32) -> Option<GameKey> {
    Some(match code {
        13 => GameKey::Enter,
        27 => GameKey::Escape,
        32 => GameKey::Space,
        33 => GameKey::PageUp,
        34 => GameKey::PageDown,
        35 => GameKey::End,
        36 => GameKey::Home,
        37 => GameKey::Left,
        38 => GameKey::Up,
        39 => GameKey::Right,
        40 => GameKey::Down,
        8 => GameKey::Backspace,
        9 => GameKey::Tab,
        16 => GameKey::Shift,
        17 => GameKey::Ctrl,
        112..=123 => GameKey::F((code - 111) as u8),
        48..=57 => GameKey::Char(code as u8 as char),
        65..=90 => GameKey::Char((code as u8 as char).to_ascii_lowercase()),
        _ => return None,
    })
}

#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(js_namespace = console, js_name = error)]
    fn console_error(message: &str);
}

/// Routes Rust panics to the browser console (wasm aborts without a message).
fn install_panic_hook() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            console_error(&format!("game_launcher panic: {info}"));
            previous(info);
        }));
    });
}

fn base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for (index, shift) in [18, 12, 6, 0].into_iter().enumerate() {
            if index <= chunk.len() {
                out.push(TABLE[((n >> shift) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

fn probe_value(root: &str, nls: Option<Nls>) -> Value {
    match probe::probe(Path::new(root), nls, true) {
        Ok(info) => {
            let cover = info
                .cover
                .as_ref()
                .map(|cover| format!("data:image/png;base64,{}", base64(&cover.png)));
            info.to_json(Value::opt_string(cover))
        }
        Err(error) => Value::Object(vec![
            ("root", Value::string(root)),
            ("engine", Value::string("unknown")),
            ("supported", Value::Bool(false)),
            ("unsupported_reason", Value::string(error.to_string())),
            ("title", Value::string(root)),
            ("cover", Value::Null),
        ]),
    }
}

/// Describes the game at `root` (a path in the registered folder index).
#[wasm_bindgen(js_name = launcherProbe)]
pub fn launcher_probe(root: &str, nls: Option<String>) -> String {
    install_panic_hook();
    let nls = nls.as_deref().and_then(Nls::parse);
    probe_value(root, nls).to_json()
}

/// Finds and describes every game at or below `path`.
#[wasm_bindgen(js_name = launcherScan)]
pub fn launcher_scan(path: &str, depth: u32) -> String {
    install_panic_hook();
    let roots = probe::scan(Path::new(path), depth.min(8) as usize);
    Value::Array(
        roots
            .iter()
            .map(|root| probe_value(&root.to_string_lossy(), None))
            .collect(),
    )
    .to_json()
}

/// Supplies a font for game text (browsers expose no system fonts).
#[wasm_bindgen(js_name = launcherAddFont)]
pub fn launcher_add_font(bytes: &[u8]) {
    game_fs::add_host_font(bytes.to_vec());
}

/// Clears dynamically supplied per-session host fonts.
#[wasm_bindgen(js_name = launcherClearFonts)]
pub fn launcher_clear_fonts() {
    game_fs::clear_host_fonts();
}

/// A RealLive or AVG32 game running in the page.
#[wasm_bindgen]
pub struct WebGame {
    game: Box<dyn FramebufferGame>,
}

#[wasm_bindgen]
impl WebGame {
    #[wasm_bindgen(constructor)]
    pub fn new(root: &str, engine: &str, nls: Option<String>) -> Result<WebGame, JsValue> {
        install_panic_hook();
        runtime::ensure_embedded_font_registered();
        let nls = nls.as_deref().and_then(Nls::parse);
        runtime::open(Path::new(root), probe::engine_from_id(engine), nls)
            .map(|game| WebGame { game })
            .map_err(|error| JsValue::from_str(&format!("{error:#}")))
    }

    /// Advances one frame; false once the game has ended.
    pub fn step(&mut self, dt_ms: u32) -> bool {
        self.game.step(dt_ms)
    }

    pub fn width(&self) -> u32 {
        self.game.size().0
    }

    pub fn height(&self) -> u32 {
        self.game.size().1
    }

    /// The RGBA frame (`width * height * 4` bytes).
    pub fn frame(&self) -> Vec<u8> {
        self.game.frame().to_vec()
    }

    #[wasm_bindgen(js_name = pointerMove)]
    pub fn pointer_move(&mut self, x: i32, y: i32) {
        self.game.pointer_move(x, y);
    }

    /// `button`: 0 left, 1 right.
    #[wasm_bindgen(js_name = pointerButton)]
    pub fn pointer_button(&mut self, button: u32, pressed: bool) {
        let button = if button == 1 {
            PointerButton::Right
        } else {
            PointerButton::Left
        };
        self.game.pointer_button(button, pressed);
    }

    pub fn wheel(&mut self, up: bool) {
        self.game.wheel(up);
    }

    /// Key codes as in the C API (`game_fb_key`).
    pub fn key(&mut self, code: u32, pressed: bool) {
        if let Some(key) = GameKey::from_code(code) {
            self.game.key(key, pressed);
        }
    }

    pub fn text(&mut self, text: &str) {
        self.game.text(text);
    }

    #[wasm_bindgen(js_name = cursorVisible)]
    pub fn cursor_visible(&self) -> bool {
        self.game.cursor_visible()
    }

    pub fn title(&self) -> String {
        self.game.title()
    }

    pub fn close(&mut self) {
        self.game.shutdown();
    }
}

/// Controlled Retrom browser ABI for software-rendered engines (RealLive, AVG32).
/// Mirrors `RetromGame`'s promise-root method surface for JSPI compatibility while
/// exposing zero-copy RGBA framebuffer pointers into linear Wasm memory.
#[wasm_bindgen]
pub struct RetromFramebufferGame {
    game: Option<Box<dyn FramebufferGame>>,
}

#[wasm_bindgen]
impl RetromFramebufferGame {
    /// Kept on one Wasm stack so JSPI can suspend synchronous filesystem reads.
    pub fn create(engine: &str, nls: Option<String>) -> Result<RetromFramebufferGame, JsValue> {
        install_panic_hook();
        runtime::ensure_embedded_font_registered();
        let nls = nls.as_deref().and_then(Nls::parse);
        let kind = probe::engine_from_id(engine);
        let game = runtime::open_with_clock(Path::new("."), kind, nls, true).map_err(js_error)?;
        Ok(Self { game: Some(game) })
    }

    /// Advances one frame; returns `true` once the game has exited (matching `RetromGame`).
    pub fn step(&mut self, dt_ms: u32) -> Result<bool, JsValue> {
        let game = self
            .game
            .as_mut()
            .ok_or_else(|| js_error("SIGLUS_STOPPED"))?;
        let running = game.step(dt_ms.clamp(1, 100));
        Ok(!running)
    }

    pub fn persist(&mut self) -> Result<(), JsValue> {
        let game = self
            .game
            .as_mut()
            .ok_or_else(|| js_error("SIGLUS_STOPPED"))?;
        game.persist();
        Ok(())
    }

    pub fn width(&self) -> u32 {
        self.game.as_ref().map_or(0, |game| game.size().0)
    }

    pub fn height(&self) -> u32 {
        self.game.as_ref().map_or(0, |game| game.size().1)
    }

    pub fn frame_ptr(&self) -> *const u8 {
        self.game
            .as_ref()
            .map_or(std::ptr::null(), |game| game.frame().as_ptr())
    }

    pub fn frame_len(&self) -> usize {
        self.game.as_ref().map_or(0, |game| game.frame().len())
    }

    pub fn frame_generation(&self) -> Option<u32> {
        self.game
            .as_ref()
            .and_then(|game| game.frame_generation())
            .map(|generation| generation as u32)
    }

    pub fn has_save_progress(&self) -> bool {
        self.game
            .as_ref()
            .is_some_and(|game| game.has_save_progress())
    }

    pub fn save_file_hint(&self) -> Option<String> {
        self.game.as_ref().and_then(|game| game.save_file_hint())
    }

    pub fn cursor_visible(&self) -> bool {
        self.game
            .as_ref()
            .is_none_or(|game| game.cursor_visible())
    }

    pub fn title(&self) -> String {
        self.game
            .as_ref()
            .map_or_else(String::new, |game| game.title())
    }

    pub fn pointer(&mut self, x: f64, y: f64, button: i32, down: bool) {
        if let Some(game) = self.game.as_mut() {
            game.pointer_move(x.round() as i32, y.round() as i32);
            match button {
                0 => game.pointer_button(PointerButton::Left, down),
                2 => game.pointer_button(PointerButton::Right, down),
                _ => {}
            }
        }
    }

    pub fn wheel(&mut self, delta: i32) {
        if delta != 0
            && let Some(game) = self.game.as_mut()
        {
            game.wheel(delta < 0);
        }
    }

    pub fn key(&mut self, code: i32, down: bool) {
        if let Some(key) = vk_to_game_key(code)
            && let Some(game) = self.game.as_mut()
        {
            game.key(key, down);
        }
    }

    pub fn text(&mut self, text: &str) {
        if let Some(game) = self.game.as_mut() {
            game.text(text);
        }
    }

    pub fn volume(&mut self, volume: f64) {
        if let Some(game) = self.game.as_mut() {
            game.set_host_volume(volume.clamp(0.0, 1.0));
        }
    }

    pub fn paused(&mut self, paused: bool) {
        if let Some(game) = self.game.as_mut() {
            game.set_host_paused(paused);
        }
    }

    pub fn stop(&mut self) {
        if let Some(mut game) = self.game.take() {
            game.stop_without_saving();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::base64;

    #[test]
    fn encodes_base64() {
        assert_eq!(base64(b"Man"), "TWFu");
        assert_eq!(base64(b"Ma"), "TWE=");
        assert_eq!(base64(b"M"), "TQ==");
    }
}
