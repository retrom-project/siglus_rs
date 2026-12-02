//! Keyboard and mouse state, fed by the host once per frame.

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Button {
    Left,
    Right,
    WheelUp,
    WheelDown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Key {
    Enter,
    Space,
    Escape,
    Up,
    Down,
    Left,
    Right,
    PageUp,
    PageDown,
    Home,
    End,
    Ctrl,
    Shift,
    Tab,
    Backspace,
    F(u8),
    Char(char),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputEvent {
    Press(Button),
    Release(Button),
    KeyDown(Key),
    KeyUp(Key),
    /// Committed text from an input method or the keyboard.
    Text(String),
}

#[derive(Debug, Clone, Default)]
pub struct Input {
    pub mouse: (i32, i32),
    pub left_held: bool,
    pub right_held: bool,
    pub ctrl: bool,
    pub shift: bool,
    /// Events of the current frame, oldest first; long operations and
    /// handlers take the ones they use.
    pub events: Vec<InputEvent>,
    /// `KeyMouseOn` / `KeyMouseOff`: whether the cursor keys move the mouse.
    pub key_mouse: bool,
    /// Last click position for `GetClick`-style queries.
    pub last_click: Option<(i32, i32, Button)>,
    /// `GetCursorPos` button states (left, right): 0 nothing, 1 pressed,
    /// 2 released since the last `FlushClick`.
    pub button_state: [i32; 2],
    /// Whether `button_state[side] == 1` has been observed by `GetCursorPos`
    /// or survived a frame tick, so same-frame press+release clicks report
    /// `1` on the first frame and `2` on the next instead of skipping `1`.
    button_press_seen: [bool; 2],
    button_pending_release: [bool; 2],
    /// RealLive key-table codes (see [`key_code`]) held now.
    pub keys_held: std::collections::BTreeSet<i32>,
    /// Key-table codes whose current press has survived a frame tick or been
    /// observed via `GET_KEYTABLE_REAL`, so same-frame taps stay held for one
    /// frame instead of disappearing before scripts poll them.
    keys_press_seen: std::collections::BTreeSet<i32>,
    keys_pending_release: std::collections::BTreeSet<i32>,
    /// Key-table codes pressed since `CLEAR_KEYTABLE` cleared them.
    pub keys_pressed: std::collections::BTreeSet<i32>,
    /// Wheel movement since `MOUSEWHEELCLEAR`: up negative, down positive.
    pub wheel: i32,
    /// Double clicks (left, right) since `DBLCLKCLEAR`, where they were.
    pub double_clicks: [Option<(i32, i32)>; 2],
    /// Time of the frame, for double-click detection (set by the engine).
    pub now: u64,
    /// The last press of each button: (time, position).
    last_press: [Option<(u64, (i32, i32))>; 2],
}

/// Two presses within this many ms, close together, are a double click.
const DOUBLE_CLICK_MS: u64 = 400;

/// The key-table code of an input (`GET_KEYTABLE_DATA` and friends).
///
/// The codes are RealLive's own, not Windows virtual keys. They are
/// inferred from how scripts use them: 0–3 are the cursor keys (scripts
/// pair 0/3 against 2/1 for "previous"/"next"), 4 and 5 decide and cancel,
/// 49 the space bar, 65/66 the mouse wheel, 80–89 the digit keys 0–9,
/// 100/101 the mouse buttons.
pub fn key_code(event: &InputEvent) -> Option<i32> {
    Some(match event {
        InputEvent::KeyDown(key) | InputEvent::KeyUp(key) => match key {
            Key::Up => 0,
            Key::Down => 1,
            Key::Right => 2,
            Key::Left => 3,
            Key::Enter => 4,
            Key::Escape | Key::Backspace => 5,
            Key::Space => 49,
            Key::PageUp => 65,
            Key::PageDown => 66,
            Key::Char(c @ '0'..='9') => 80 + (*c as i32 - '0' as i32),
            _ => return None,
        },
        InputEvent::Press(button) | InputEvent::Release(button) => match button {
            Button::WheelUp => 65,
            Button::WheelDown => 66,
            Button::Left => 100,
            Button::Right => 101,
        },
        InputEvent::Text(_) => return None,
    })
}

impl Input {
    pub fn push(&mut self, event: InputEvent) {
        match &event {
            InputEvent::Press(Button::Left) => {
                self.left_held = true;
                self.button_state = [1, 0];
                self.button_press_seen = [false, false];
                self.button_pending_release = [false, false];
            }
            InputEvent::Release(Button::Left) => {
                self.left_held = false;
                if self.button_state[0] == 1 && !self.button_press_seen[0] {
                    self.button_pending_release[0] = true;
                } else {
                    self.button_state[0] = 2;
                    self.button_pending_release[0] = false;
                }
            }
            InputEvent::Press(Button::Right) => {
                self.right_held = true;
                self.button_state = [0, 1];
                self.button_press_seen = [false, false];
                self.button_pending_release = [false, false];
            }
            InputEvent::Release(Button::Right) => {
                self.right_held = false;
                if self.button_state[1] == 1 && !self.button_press_seen[1] {
                    self.button_pending_release[1] = true;
                } else {
                    self.button_state[1] = 2;
                    self.button_pending_release[1] = false;
                }
            }
            InputEvent::KeyDown(Key::Ctrl) => self.ctrl = true,
            InputEvent::KeyUp(Key::Ctrl) => self.ctrl = false,
            InputEvent::KeyDown(Key::Shift) => self.shift = true,
            InputEvent::KeyUp(Key::Shift) => self.shift = false,
            _ => {}
        }
        if let InputEvent::Press(button) = event {
            self.last_click = Some((self.mouse.0, self.mouse.1, button));
            match button {
                Button::WheelUp => self.wheel -= 1,
                Button::WheelDown => self.wheel += 1,
                Button::Left | Button::Right => {
                    let side = usize::from(button == Button::Right);
                    let here = self.mouse;
                    let double = self.last_press[side].is_some_and(|(at, (x, y))| {
                        self.now.saturating_sub(at) <= DOUBLE_CLICK_MS
                            && (x - here.0).abs() <= 4
                            && (y - here.1).abs() <= 4
                    });
                    if double {
                        self.double_clicks[side] = Some(here);
                        self.last_press[side] = None;
                    } else {
                        self.last_press[side] = Some((self.now, here));
                    }
                }
            }
        }
        if let Some(code) = key_code(&event) {
            match event {
                InputEvent::KeyDown(_) | InputEvent::Press(_) => {
                    self.keys_held.insert(code);
                    self.keys_pressed.insert(code);
                    self.keys_press_seen.remove(&code);
                    self.keys_pending_release.remove(&code);
                    // Wheel "presses" have no release.
                    if matches!(code, 65 | 66) {
                        self.keys_held.remove(&code);
                    }
                }
                _ => {
                    if self.keys_held.contains(&code) && !self.keys_press_seen.contains(&code) {
                        self.keys_pending_release.insert(code);
                    } else {
                        self.keys_held.remove(&code);
                        self.keys_press_seen.remove(&code);
                        self.keys_pending_release.remove(&code);
                    }
                }
            }
        }
        self.events.push(event);
    }

    /// Takes the first press of `button` (Enter and Space count as a left
    /// click, Escape as a right click).
    pub fn take_press(&mut self, button: Button) -> bool {
        let position = self.events.iter().position(|event| match (event, button) {
            (InputEvent::Press(pressed), _) => *pressed == button,
            (InputEvent::KeyDown(Key::Enter | Key::Space), Button::Left) => true,
            (InputEvent::KeyDown(Key::Escape), Button::Right) => true,
            (InputEvent::KeyDown(Key::PageUp), Button::WheelUp) => true,
            (InputEvent::KeyDown(Key::PageDown), Button::WheelDown) => true,
            _ => false,
        });
        match position {
            Some(index) => {
                self.events.remove(index);
                true
            }
            None => false,
        }
    }

    /// Takes the first left or right click: `1` left, `-1` right.
    pub fn take_click(&mut self) -> Option<i32> {
        let position = self.events.iter().position(|event| {
            matches!(
                event,
                InputEvent::Press(Button::Left | Button::Right)
                    | InputEvent::KeyDown(Key::Enter | Key::Space | Key::Escape)
            )
        })?;
        let event = self.events.remove(position);
        Some(match event {
            InputEvent::Press(Button::Right) | InputEvent::KeyDown(Key::Escape) => -1,
            _ => 1,
        })
    }

    pub fn take_key(&mut self, key: Key) -> bool {
        match self
            .events
            .iter()
            .position(|event| *event == InputEvent::KeyDown(key))
        {
            Some(index) => {
                self.events.remove(index);
                true
            }
            None => false,
        }
    }

    pub fn has_pending(&self) -> bool {
        !self.events.is_empty()
    }

    /// Reads `GetCursorPos` button states (left, right), marking any active
    /// press as observed so a subsequent release can immediately report `2`.
    pub fn read_button_state(&mut self) -> [i32; 2] {
        for side in 0..2 {
            if self.button_state[side] == 1 {
                self.button_press_seen[side] = true;
            }
        }
        self.button_state
    }

    /// Reads whether `code` is currently held (`GET_KEYTABLE_REAL`), marking an
    /// active press as observed so a subsequent release clears it immediately.
    pub fn read_key_held(&mut self, code: i32) -> bool {
        if self.keys_held.contains(&code) {
            self.keys_press_seen.insert(code);
            true
        } else {
            false
        }
    }

    /// Drops all pending clicks (`FlushClick`).
    ///
    /// If a same-frame press was already observed via `GetCursorPos` and the
    /// script flushes before polling for release `2`, keep its deferred release
    /// queued for the next frame so fast clicks behave like normal holds.
    pub fn flush_clicks(&mut self) {
        self.events.retain(|event| {
            !matches!(
                event,
                InputEvent::Press(_) | InputEvent::KeyDown(Key::Enter | Key::Space | Key::Escape)
            )
        });
        self.last_click = None;
        self.button_state = [0, 0];
        for side in 0..2 {
            if !(self.button_press_seen[side] && self.button_pending_release[side]) {
                self.button_pending_release[side] = false;
                self.button_press_seen[side] = false;
            }
        }
    }

    /// End of frame: unconsumed events expire and any deferred same-frame
    /// button/key release takes effect for the next frame.
    pub fn end_frame(&mut self) {
        self.events.clear();
        for side in 0..2 {
            if self.button_pending_release[side] {
                if self.button_press_seen[side] {
                    self.button_state[side] = 2;
                    self.button_pending_release[side] = false;
                    self.button_press_seen[side] = false;
                }
            } else if self.button_state[side] == 1 {
                self.button_press_seen[side] = true;
            }
        }
        let pending_keys = std::mem::take(&mut self.keys_pending_release);
        for code in pending_keys {
            self.keys_held.remove(&code);
            self.keys_press_seen.remove(&code);
        }
        for &code in &self.keys_held {
            self.keys_press_seen.insert(code);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_frame_click_reports_press_then_release_for_get_cursor_pos() {
        let mut input = Input::default();
        input.push(InputEvent::Press(Button::Left));
        input.push(InputEvent::Release(Button::Left));
        // Frame 1 sees 1 (pressed), never skipping straight to 2.
        assert_eq!(input.read_button_state(), [1, 0]);
        input.end_frame();
        // Frame 2 sees 2 (released) until FlushClick.
        assert_eq!(input.read_button_state(), [2, 0]);
        input.flush_clicks();
        assert_eq!(input.read_button_state(), [0, 0]);
    }

    #[test]
    fn flush_click_after_observed_press_preserves_deferred_release() {
        let mut input = Input::default();
        input.push(InputEvent::Press(Button::Left));
        input.push(InputEvent::Release(Button::Left));
        assert_eq!(input.read_button_state(), [1, 0]);
        // Script flushes after recording press, then polls next frame for release.
        input.flush_clicks();
        assert_eq!(input.read_button_state(), [0, 0]);
        input.end_frame();
        assert_eq!(input.read_button_state(), [2, 0]);
    }

    #[test]
    fn flush_click_before_observed_press_discards_stale_click() {
        let mut input = Input::default();
        input.push(InputEvent::Press(Button::Left));
        input.push(InputEvent::Release(Button::Left));
        input.flush_clicks();
        input.end_frame();
        assert_eq!(input.read_button_state(), [0, 0]);
    }

    #[test]
    fn same_frame_key_tap_remains_held_for_one_frame() {
        let mut input = Input::default();
        input.push(InputEvent::Press(Button::Left));
        input.push(InputEvent::Release(Button::Left));
        assert!(input.read_key_held(100));
        input.end_frame();
        assert!(!input.read_key_held(100));
    }

    #[test]
    fn same_frame_click_waits_for_get_cursor_pos_across_timed_wait_frames() {
        let mut input = Input::default();
        input.push(InputEvent::Press(Button::Left));
        input.push(InputEvent::Release(Button::Left));
        // Script is sleeping in a timed wait for 3 frames without polling GetCursorPos.
        input.end_frame();
        input.end_frame();
        input.end_frame();
        // When the script wakes up and polls GetCursorPos, it still sees 1 first,
        // then 2 on the following frame.
        assert_eq!(input.read_button_state(), [1, 0]);
        input.end_frame();
        assert_eq!(input.read_button_state(), [2, 0]);
    }

    #[test]
    fn held_click_transitions_immediately_on_later_release() {
        let mut input = Input::default();
        input.push(InputEvent::Press(Button::Right));
        assert_eq!(input.read_button_state(), [0, 1]);
        input.end_frame();
        input.push(InputEvent::Release(Button::Right));
        assert_eq!(input.read_button_state(), [0, 2]);
    }
}
