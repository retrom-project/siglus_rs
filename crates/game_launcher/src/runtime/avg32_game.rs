use std::path::Path;

use anyhow::Result;
use avg32::system::HostRequest;
use avg32::{AVG32_HEIGHT, AVG32_WIDTH, Avg32Engine, EngineOptions, Key};

use super::{FramebufferGame, GameKey, PointerButton};
use crate::nls::Nls;

pub struct Avg32Game {
    engine: Avg32Engine,
    frame: Vec<u8>,
    virtual_clock: bool,
    ended: bool,
}

impl Avg32Game {
    pub fn open(root: &Path, nls: Nls) -> Result<Self> {
        Self::open_with_clock(root, nls, false)
    }

    pub fn open_with_clock(root: &Path, nls: Nls, virtual_clock: bool) -> Result<Self> {
        let auto_nls = nls == Nls::Auto;
        let engine = Avg32Engine::open(
            root,
            EngineOptions {
                virtual_clock,
                nls: nls.to_avg32(),
                auto_nls,
                ..EngineOptions::default()
            },
        )?;
        Ok(Self {
            engine,
            frame: vec![0; (AVG32_WIDTH * AVG32_HEIGHT * 4) as usize],
            virtual_clock,
            ended: false,
        })
    }
}

fn map_key(key: GameKey) -> Option<Key> {
    Some(match key {
        GameKey::Enter => Key::Enter,
        GameKey::Escape => Key::Escape,
        GameKey::Space => Key::Space,
        GameKey::Up => Key::Up,
        GameKey::Down => Key::Down,
        GameKey::Left => Key::Left,
        GameKey::Right => Key::Right,
        GameKey::PageUp => Key::PageUp,
        GameKey::PageDown => Key::PageDown,
        GameKey::Backspace => Key::Backspace,
        _ => return None,
    })
}

impl FramebufferGame for Avg32Game {
    fn size(&self) -> (u32, u32) {
        (AVG32_WIDTH, AVG32_HEIGHT)
    }

    fn step(&mut self, dt_ms: u32) -> bool {
        if self.ended {
            return false;
        }
        if self.virtual_clock {
            self.engine.advance_clock(u64::from(dt_ms));
        }
        self.engine.tick();
        for warning in self.engine.take_warnings() {
            log::warn!("avg32: {warning}");
        }
        let mut quit = false;
        for request in self.engine.take_requests() {
            if request == HostRequest::Quit {
                quit = true;
            }
        }
        if quit || !self.engine.running() {
            self.shutdown();
            return false;
        }
        self.engine.render_rgba_into(&mut self.frame);
        true
    }

    fn frame(&self) -> &[u8] {
        &self.frame
    }

    fn pointer_move(&mut self, x: i32, y: i32) {
        self.engine.mouse_move(x, y);
    }

    fn pointer_button(&mut self, button: PointerButton, pressed: bool) {
        // AVG32 acts on button release.
        if !pressed {
            self.engine.mouse_up(button == PointerButton::Right);
        }
    }

    fn wheel(&mut self, up: bool) {
        self.engine.wheel(up);
    }

    fn key(&mut self, key: GameKey, pressed: bool) {
        match key {
            GameKey::Ctrl | GameKey::Shift => self.engine.set_skip(pressed),
            _ if pressed => {
                if let Some(key) = map_key(key) {
                    self.engine.key_down(key);
                }
            }
            _ => {}
        }
    }

    fn text(&mut self, text: &str) {
        self.engine.text_input(text);
    }

    fn cursor_visible(&self) -> bool {
        self.engine.cursor_visible()
    }

    fn title(&self) -> String {
        self.engine.window_title().to_owned()
    }

    fn persist(&mut self) {
        if self.engine.has_save_progress() {
            self.engine.save_global_flags();
        }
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

    fn save_file_hint(&self) -> Option<String> {
        Some(self.engine.save_file_name())
    }

    fn stop_without_saving(&mut self) {
        self.engine.system_mut().sound.stop_all();
        self.engine.system_mut().running = false;
        self.ended = true;
    }

    fn shutdown(&mut self) {
        self.engine.shutdown();
        self.ended = true;
    }
}
