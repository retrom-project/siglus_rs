use std::path::Path;

use anyhow::Result;
use reallive::engine::{Engine, EngineOptions};
use reallive::input::{Button, InputEvent, Key};

use super::{FramebufferGame, GameKey, PointerButton};
use crate::nls::Nls;

pub struct RealLiveGame {
    engine: Engine,
    size: (u32, u32),
    ended: bool,
}

impl RealLiveGame {
    pub fn open(root: &Path, nls: Nls) -> Result<Self> {
        Self::open_with_clock(root, nls, false)
    }

    pub fn open_with_clock(root: &Path, nls: Nls, virtual_clock: bool) -> Result<Self> {
        let mut options = EngineOptions::new(root);
        options.nls = nls.to_reallive();
        options.virtual_clock = virtual_clock;
        let mut engine = Engine::open(options)?;
        engine.alloc_frame_buffer();
        let size = (
            engine.machine.sys.gfx.width.max(1) as u32,
            engine.machine.sys.gfx.height.max(1) as u32,
        );
        Ok(Self {
            engine,
            size,
            ended: false,
        })
    }
}

fn map_key(key: GameKey) -> Key {
    match key {
        GameKey::Enter => Key::Enter,
        GameKey::Escape => Key::Escape,
        GameKey::Space => Key::Space,
        GameKey::Up => Key::Up,
        GameKey::Down => Key::Down,
        GameKey::Left => Key::Left,
        GameKey::Right => Key::Right,
        GameKey::PageUp => Key::PageUp,
        GameKey::PageDown => Key::PageDown,
        GameKey::Home => Key::Home,
        GameKey::End => Key::End,
        GameKey::Backspace => Key::Backspace,
        GameKey::Tab => Key::Tab,
        GameKey::Ctrl => Key::Ctrl,
        GameKey::Shift => Key::Shift,
        GameKey::F(n) => Key::F(n),
        GameKey::Char(c) => Key::Char(c),
    }
}

impl FramebufferGame for RealLiveGame {
    fn size(&self) -> (u32, u32) {
        self.size
    }

    fn step(&mut self, dt_ms: u32) -> bool {
        if self.ended {
            return false;
        }
        self.engine.tick(u64::from(dt_ms));
        for error in self.engine.machine.diagnostics.errors.drain(..) {
            log::warn!("reallive: {error}");
        }
        if self.engine.finished() {
            self.shutdown();
            return false;
        }
        self.engine.render_in_place();
        self.size = (
            self.engine.machine.sys.gfx.width.max(1) as u32,
            self.engine.machine.sys.gfx.height.max(1) as u32,
        );
        true
    }

    fn frame(&self) -> &[u8] {
        self.engine.frame_rgba()
    }

    fn frame_generation(&self) -> Option<u64> {
        Some(self.engine.frame_generation())
    }

    fn pointer_move(&mut self, x: i32, y: i32) {
        self.engine.machine.sys.input.mouse = (x, y);
    }

    fn pointer_button(&mut self, button: PointerButton, pressed: bool) {
        let button = match button {
            PointerButton::Left => Button::Left,
            PointerButton::Right => Button::Right,
        };
        self.engine.input(if pressed {
            InputEvent::Press(button)
        } else {
            InputEvent::Release(button)
        });
    }

    fn wheel(&mut self, up: bool) {
        self.engine.input(InputEvent::Press(if up {
            Button::WheelUp
        } else {
            Button::WheelDown
        }));
    }

    fn key(&mut self, key: GameKey, pressed: bool) {
        let key = map_key(key);
        self.engine.input(if pressed {
            InputEvent::KeyDown(key)
        } else {
            InputEvent::KeyUp(key)
        });
    }

    fn text(&mut self, text: &str) {
        self.engine.input(InputEvent::Text(text.to_owned()));
    }

    fn cursor_visible(&self) -> bool {
        self.engine.machine.sys.cursor_visible
    }

    fn title(&self) -> String {
        let sys = &self.engine.machine.sys;
        if sys.title.is_empty() {
            sys.gameexe.str("CAPTION").unwrap_or("RealLive").to_owned()
        } else {
            sys.title.clone()
        }
    }

    fn persist(&mut self) {
        self.engine.persist();
    }

    fn set_host_volume(&mut self, volume: f64) {
        self.engine.set_host_volume(volume);
    }

    fn set_host_paused(&mut self, paused: bool) {
        self.engine.set_host_paused(paused);
    }

    fn has_save_progress(&self) -> bool {
        self.engine.has_save_progress()
    }

    fn stop_without_saving(&mut self) {
        self.engine.machine.sys.sound.stop_all();
        self.ended = true;
    }

    fn shutdown(&mut self) {
        if !self.ended {
            reallive::save::save_global(&self.engine.machine).ok();
            self.engine.machine.sys.sound.stop_all();
        }
        self.ended = true;
    }
}
