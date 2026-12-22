//! In-engine replacements for the interpreter's own dialogs: the system
//! command menu, save/load slot lists, name entry and text input boxes.
//!
//! Each dialog is a long operation that updates [`Ui::overlay`] every
//! frame; the renderer draws the overlay on top of the game screen and
//! stores the hit rectangles it used so the dialog can resolve clicks.

use std::collections::BTreeMap;

use anyhow::Result;

use crate::input::{Button, InputEvent, Key};
use crate::machine::{LongOp, Machine};
use crate::modules::menu::SlotMenuKind;

/// Something the engine should open at the next opportunity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    SyscomMenu,
    /// A settings dialog for a system command (message speed, volume, ...).
    SettingsDialog(i32),
    /// `shell`: a file of the game (its manual) for the host to open.
    OpenFile(std::path::PathBuf),
}

/// A text box created with `CreateInput`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct InputBox {
    pub rect: (i32, i32, i32, i32),
    pub font_size: i32,
    pub background: [i32; 3],
    pub foreground: [i32; 3],
    pub text: String,
}

/// One row of a dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub text: String,
    pub enabled: bool,
}

/// What the renderer should draw for the active dialog.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Overlay {
    pub title: String,
    pub rows: Vec<Row>,
    pub selected: usize,
    /// First visible row (for scrolling lists).
    pub scroll: usize,
    /// Rows the renderer laid out: `(row index, x, y, w, h)`.
    pub hit_rects: Vec<(usize, i32, i32, i32, i32)>,
    /// Row currently pressed down by the left mouse button (for paired release).
    pub pressed_row: Option<usize>,
    /// Text being edited, with a caret.
    pub editing: Option<String>,
}

#[derive(Debug, Default)]
pub struct Ui {
    pub requests: Vec<Request>,
    pub overlay: Option<Overlay>,
    pub inputs: BTreeMap<i32, InputBox>,
    pub focused_input: Option<i32>,
    /// Latched key events for `EDITBOX_*_GET` (opcodes 1712..=1715: enter, escape, tab, changed).
    pub editbox_events: [bool; 4],
}

impl Ui {
    pub fn request(&mut self, request: Request) {
        if !self.requests.contains(&request) {
            self.requests.push(request);
        }
    }

    pub fn create_input(&mut self, index: i32, values: &[i32]) {
        let get = |i: usize| values.get(i).copied().unwrap_or(0);
        self.inputs.insert(
            index,
            InputBox {
                rect: (get(0), get(1), get(2), get(3)),
                font_size: get(4),
                background: [get(5), get(6), get(7)],
                foreground: [get(8), get(9), get(10)],
                text: String::new(),
            },
        );
        if self.focused_input.is_none() {
            self.focused_input = Some(index);
        }
    }

    /// Consumes input events targeting active in-canvas `CreateInput` text boxes.
    pub fn handle_inputs(&mut self, mouse: (i32, i32), events: &mut Vec<InputEvent>) {
        if self.inputs.is_empty() || self.overlay.is_some() {
            return;
        }
        let mut remaining = Vec::with_capacity(events.len());
        for event in events.drain(..) {
            match &event {
                InputEvent::Press(Button::Left) => {
                    let (mx, my) = mouse;
                    let hit = self.inputs.iter().find_map(|(&id, input)| {
                        let (x1, y1, x2, y2) = input.rect;
                        let (lx, rx) = (x1.min(x2), x1.max(x2));
                        let (ty, by) = (y1.min(y2), y1.max(y2));
                        (mx >= lx && mx <= rx && my >= ty && my <= by).then_some(id)
                    });
                    if let Some(id) = hit {
                        self.focused_input = Some(id);
                        continue;
                    }
                    remaining.push(event);
                }
                InputEvent::Text(text) => {
                    if let Some(id) = self.focused_input
                        && let Some(input) = self.inputs.get_mut(&id)
                    {
                        for ch in text.chars().filter(|c| !c.is_control()) {
                            if input.text.chars().count() < 64 {
                                input.text.push(ch);
                                self.editbox_events[3] = true;
                            }
                        }
                        continue;
                    }
                    remaining.push(event);
                }
                InputEvent::KeyDown(Key::Backspace) => {
                    if let Some(id) = self.focused_input
                        && let Some(input) = self.inputs.get_mut(&id)
                    {
                        if input.text.pop().is_some() {
                            self.editbox_events[3] = true;
                        }
                        continue;
                    }
                    remaining.push(event);
                }
                InputEvent::KeyDown(Key::Enter) if self.focused_input.is_some() => {
                    self.editbox_events[0] = true;
                    remaining.push(event);
                }
                InputEvent::KeyDown(Key::Escape) if self.focused_input.is_some() => {
                    self.editbox_events[1] = true;
                    remaining.push(event);
                }
                InputEvent::KeyDown(Key::Tab) if self.focused_input.is_some() => {
                    self.editbox_events[2] = true;
                    let keys: Vec<i32> = self.inputs.keys().copied().collect();
                    if let Some(cur) = self.focused_input
                        && let Some(pos) = keys.iter().position(|&k| k == cur)
                    {
                        self.focused_input = Some(keys[(pos + 1) % keys.len()]);
                    }
                    continue;
                }
                _ => remaining.push(event),
            }
        }
        *events = remaining;
    }
}

/// Keyboard/mouse navigation shared by the list dialogs. Returns
/// `Some(Some(row))` when a row was chosen, `Some(None)` when cancelled.
fn navigate(machine: &mut Machine, overlay: &mut Overlay) -> Option<Option<usize>> {
    let count = overlay.rows.len();
    if count == 0 {
        return Some(None);
    }
    let (mx, my) = machine.sys.input.mouse;
    let hovered = overlay
        .hit_rects
        .iter()
        .find(|(_, x, y, w, h)| mx >= *x && my >= *y && mx < x + w && my < y + h)
        .map(|entry| entry.0);
    if let Some(row) = hovered {
        overlay.selected = row;
    }
    let events = std::mem::take(&mut machine.sys.input.events);
    let mut result = None;
    for event in events {
        match event {
            InputEvent::KeyDown(Key::Up) | InputEvent::Press(Button::WheelUp) => {
                overlay.selected = (overlay.selected + count - 1) % count;
            }
            InputEvent::KeyDown(Key::Down) | InputEvent::Press(Button::WheelDown) => {
                overlay.selected = (overlay.selected + 1) % count;
            }
            InputEvent::KeyDown(Key::PageUp) => {
                overlay.selected = overlay.selected.saturating_sub(10)
            }
            InputEvent::KeyDown(Key::PageDown) => {
                overlay.selected = (overlay.selected + 10).min(count - 1);
            }
            InputEvent::KeyDown(Key::Enter | Key::Space) => {
                overlay.pressed_row = None;
                if overlay
                    .rows
                    .get(overlay.selected)
                    .is_some_and(|row| row.enabled)
                {
                    result = Some(Some(overlay.selected));
                    break;
                }
            }
            InputEvent::Press(Button::Left) => {
                overlay.pressed_row = hovered
                    .filter(|&row| overlay.rows.get(row).is_some_and(|entry| entry.enabled));
            }
            InputEvent::Release(Button::Left) => {
                let pressed = overlay.pressed_row.take();
                if let Some(chosen) = hovered
                    && pressed == Some(chosen)
                    && overlay.rows.get(chosen).is_some_and(|row| row.enabled)
                {
                    result = Some(Some(chosen));
                    break;
                }
            }
            InputEvent::KeyDown(Key::Escape) | InputEvent::Press(Button::Right) => {
                overlay.pressed_row = None;
                result = Some(None);
                break;
            }
            _ => {}
        }
    }
    if result.is_some() {
        overlay.pressed_row = None;
        machine.sys.input.flush_clicks();
        machine.sys.gfx.refresh_requested = true;
    }
    // Keep the selection visible in a ten-row window.
    if overlay.selected < overlay.scroll {
        overlay.scroll = overlay.selected;
    } else if overlay.selected >= overlay.scroll + 10 {
        overlay.scroll = overlay.selected + 1 - 10;
    }
    result
}

/// Number of save slots offered by the built-in menus.
pub fn slot_count(machine: &Machine) -> i32 {
    machine
        .gameexe
        .int("SAVE_CNT")
        .or_else(|| machine.gameexe.int("SAVEFILE_CNT"))
        .unwrap_or(100)
        .clamp(1, 1000)
}

/// Save/load slot list.
/// The quick-save slot: the one after the numbered slots.
pub fn quick_slot(machine: &Machine) -> i32 {
    slot_count(machine)
}

#[derive(Debug)]
pub struct SlotMenu {
    kind: SlotMenuKind,
    overlay: Overlay,
}

impl SlotMenu {
    fn dialog_title(gameexe: &crate::gameexe::Gameexe, saving: bool) -> String {
        let (dlg_key, syscom_key, fallback) = if saving {
            ("DLGSAVEMESSAGE_TITLE_STR", "SYSCOM.000", "セーブ")
        } else {
            ("DLGLOADMESSAGE_TITLE_STR", "SYSCOM.001", "ロード")
        };
        gameexe
            .str(dlg_key)
            .filter(|s| !s.is_empty())
            .or_else(|| gameexe.str(syscom_key).filter(|s| !s.is_empty()))
            .unwrap_or(fallback)
            .to_owned()
    }

    fn nodata_label(gameexe: &crate::gameexe::Gameexe) -> &str {
        gameexe
            .str("SAVE_NODATA")
            .filter(|s| !s.is_empty())
            .unwrap_or("----")
    }

    pub fn new(machine: &Machine, kind: SlotMenuKind) -> Self {
        let saving = matches!(kind, SlotMenuKind::Save | SlotMenuKind::ChooseSave);
        let nodata = Self::nodata_label(&machine.gameexe);
        let rows = (0..slot_count(machine))
            .map(|slot| match crate::save::slot_header(machine, slot) {
                Some(header) => Row {
                    text: format!(
                        "{:03}  {:04}/{:02}/{:02} {:02}:{:02}  {}",
                        slot + 1,
                        header.date[0],
                        header.date[1],
                        header.date[2],
                        header.date[4],
                        header.date[5],
                        header.title
                    ),
                    enabled: true,
                },
                None => Row {
                    text: format!("{:03}  {nodata}", slot + 1),
                    enabled: saving,
                },
            })
            .collect();
        let latest = machine.latest_save.max(0) as usize;
        Self {
            kind,
            overlay: Overlay {
                title: Self::dialog_title(&machine.gameexe, saving),
                rows,
                selected: latest,
                ..Overlay::default()
            },
        }
    }
}

impl LongOp for SlotMenu {
    fn step(&mut self, machine: &mut Machine) -> Result<bool> {
        if let Some(overlay) = &machine.sys.ui.overlay {
            self.overlay.hit_rects.clone_from(&overlay.hit_rects);
        }
        let choice = navigate(machine, &mut self.overlay);
        let Some(choice) = choice else {
            machine.sys.ui.overlay = Some(self.overlay.clone());
            return Ok(false);
        };
        machine.sys.ui.overlay = None;
        let slot = choice.map_or(-1, |row| row as i32);
        machine.store = slot;
        if slot >= 0 {
            match self.kind {
                SlotMenuKind::Save => crate::save::save_slot(machine, slot)?,
                SlotMenuKind::Load => crate::save::load_slot(machine, slot)?,
                _ => {}
            }
        }
        Ok(true)
    }

    fn name(&self) -> &'static str {
        "slot menu"
    }
}

/// `nwSingle`/`nwMulti`: edits one or more name variables.
#[derive(Debug)]
pub struct NameEntry {
    local: bool,
    fields: Vec<(i32, String)>,
    values: Vec<String>,
    current: usize,
}

impl NameEntry {
    pub fn new(machine: &Machine, local: bool, fields: Vec<(i32, String)>) -> Self {
        let values = fields
            .iter()
            .map(|(index, _)| {
                machine
                    .memory
                    .name(local, (*index).max(0) as usize)
                    .to_owned()
            })
            .collect();
        Self {
            local,
            fields,
            values,
            current: 0,
        }
    }

    fn max_len(machine: &Machine) -> usize {
        machine.gameexe.int("NAME_MAXLEN").unwrap_or(6).clamp(6, 10) as usize
    }
}

impl LongOp for NameEntry {
    fn step(&mut self, machine: &mut Machine) -> Result<bool> {
        if self.fields.is_empty() {
            return Ok(true);
        }
        let max = Self::max_len(machine);
        let events = std::mem::take(&mut machine.sys.input.events);
        let mut done = false;
        for event in events {
            let value = &mut self.values[self.current];
            match event {
                InputEvent::Text(text) => {
                    for c in text.chars().filter(|c| !c.is_control()) {
                        if value.chars().count() < max {
                            value.push(c);
                        }
                    }
                }
                InputEvent::KeyDown(Key::Backspace) => {
                    value.pop();
                }
                InputEvent::KeyDown(Key::Up) => {
                    self.current = self.current.saturating_sub(1);
                }
                InputEvent::KeyDown(Key::Down | Key::Tab) => {
                    self.current = (self.current + 1).min(self.fields.len() - 1);
                }
                InputEvent::KeyDown(Key::Enter) => {
                    if self.current + 1 < self.fields.len() {
                        self.current += 1;
                    } else if self.values.iter().all(|value| !value.trim().is_empty()) {
                        done = true;
                    }
                }
                _ => {}
            }
        }
        if done {
            for ((index, _), value) in self.fields.iter().zip(&self.values) {
                machine.memory.set_name(
                    self.local,
                    (*index).max(0) as usize,
                    value.trim().to_owned(),
                );
            }
            machine.sys.ui.overlay = None;
            return Ok(true);
        }
        machine.sys.ui.overlay = Some(Overlay {
            title: "名前の入力".into(),
            rows: self
                .fields
                .iter()
                .zip(&self.values)
                .map(|((_, label), value)| Row {
                    text: format!("{label}  {value}"),
                    enabled: true,
                })
                .collect(),
            selected: self.current,
            editing: Some(self.values[self.current].clone()),
            ..Overlay::default()
        });
        Ok(false)
    }

    fn name(&self) -> &'static str {
        "name entry"
    }
}

/// The built-in system command menu (right click without `#CANCELCALL`).
#[derive(Debug)]
pub struct SyscomMenu {
    commands: Vec<i32>,
    overlay: Overlay,
}

impl SyscomMenu {
    pub fn new(machine: &Machine) -> Self {
        use crate::settings::syscom;
        let order = [
            syscom::SAVE,
            syscom::LOAD,
            syscom::RETURN_TO_PREVIOUS_SELECTION,
            syscom::SET_SKIP_MODE,
            syscom::AUTO_MODE,
            syscom::SHOW_BACKGROUND,
            syscom::MESSAGE_SPEED,
            syscom::VOLUME_SETTINGS,
            syscom::MENU_RETURN,
            syscom::EXIT_GAME,
        ];
        let mut commands = Vec::new();
        let mut rows = Vec::new();
        for index in order {
            // State 0 hides, 1 shows, 2 shows disabled.
            let state = machine.sys.syscom.state(index);
            if state == 0 {
                continue;
            }
            let label = machine
                .gameexe
                .str(&format!("SYSCOM.{index:03}"))
                .filter(|label| !label.is_empty())
                .map_or_else(
                    || crate::settings::syscom::default_label(index).to_owned(),
                    str::to_owned,
                );
            let enabled = state == 1
                && (index != syscom::RETURN_TO_PREVIOUS_SELECTION
                    || machine.previous_selection.is_some());
            commands.push(index);
            rows.push(Row {
                text: label,
                enabled,
            });
        }
        Self {
            commands,
            overlay: Overlay {
                title: "システム".into(),
                rows,
                ..Overlay::default()
            },
        }
    }
}

impl LongOp for SyscomMenu {
    fn step(&mut self, machine: &mut Machine) -> Result<bool> {
        if let Some(overlay) = &machine.sys.ui.overlay {
            self.overlay.hit_rects.clone_from(&overlay.hit_rects);
        }
        let Some(choice) = navigate(machine, &mut self.overlay) else {
            machine.sys.ui.overlay = Some(self.overlay.clone());
            return Ok(false);
        };
        machine.sys.ui.overlay = None;
        machine.sys.in_menu = false;
        if let Some(row) = choice {
            crate::modules::menu::invoke_syscom(machine, self.commands[row], None)?;
        }
        Ok(true)
    }

    fn name(&self) -> &'static str {
        "system menu"
    }
}

/// `MsgBox`: a message with OK (and Cancel) buttons; `store` receives 0
/// for OK and 1 for Cancel (matching VisualArt's RealLive/Siglus `MESSAGEBOX_*`
/// conventions).
#[derive(Debug)]
pub struct MessageBox {
    overlay: Overlay,
    results: Vec<i32>,
}

impl MessageBox {
    pub fn new(title: String, message: String, cancel: bool) -> Self {
        if cancel {
            Self::with_buttons(title, message, &[("OK", 0), ("キャンセル", 1)])
        } else {
            Self::with_buttons(title, message, &[("OK", 0)])
        }
    }

    /// A box with the given buttons and what each stores.
    pub fn with_buttons(title: String, message: String, buttons: &[(&str, i32)]) -> Self {
        let rows = buttons
            .iter()
            .map(|(text, _)| Row {
                text: (*text).into(),
                enabled: true,
            })
            .collect();
        let title = if title.is_empty() {
            message
        } else {
            format!("{title}\n{message}")
        };
        Self {
            overlay: Overlay {
                title,
                rows,
                ..Overlay::default()
            },
            results: buttons.iter().map(|b| b.1).collect(),
        }
    }
}

impl LongOp for MessageBox {
    fn step(&mut self, machine: &mut Machine) -> Result<bool> {
        if let Some(overlay) = &machine.sys.ui.overlay {
            self.overlay.hit_rects.clone_from(&overlay.hit_rects);
        }
        let Some(choice) = navigate(machine, &mut self.overlay) else {
            machine.sys.ui.overlay = Some(self.overlay.clone());
            return Ok(false);
        };
        machine.sys.ui.overlay = None;
        // Cancelling picks the last button.
        let index = choice.unwrap_or(self.results.len() - 1);
        machine.store = self.results.get(index).copied().unwrap_or(0);
        Ok(true)
    }

    fn name(&self) -> &'static str {
        "message box"
    }
}

/// Self-drawn in-canvas settings dialog for `Request::SettingsDialog`.
#[derive(Debug)]
pub struct SettingsDialog {
    kind: i32,
    overlay: Overlay,
}

impl SettingsDialog {
    pub fn new(machine: &Machine, kind: i32) -> Self {
        let mut dialog = Self {
            kind,
            overlay: Overlay::default(),
        };
        dialog.rebuild(machine);
        dialog
    }

    fn rebuild(&mut self, machine: &Machine) {
        use crate::settings::{channel, syscom};
        let s = &machine.sys.settings;
        let title = machine
            .gameexe
            .str(&format!("SYSCOM.{:03}", self.kind))
            .filter(|label| !label.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| {
                let fallback = syscom::default_label(self.kind);
                if fallback.is_empty() {
                    "設定".to_owned()
                } else {
                    fallback.to_owned()
                }
            });
        let rows = match self.kind {
            syscom::MESSAGE_SPEED => {
                let mark = |active: bool| if active { " ✓" } else { "" };
                vec![
                    Row {
                        text: format!("瞬間{}", mark(s.message_no_wait)),
                        enabled: true,
                    },
                    Row {
                        text: format!("速い{}", mark(!s.message_no_wait && s.message_speed >= 200)),
                        enabled: true,
                    },
                    Row {
                        text: format!(
                            "普通{}",
                            mark(!s.message_no_wait && (100..200).contains(&s.message_speed))
                        ),
                        enabled: true,
                    },
                    Row {
                        text: format!(
                            "遅い{}",
                            mark(!s.message_no_wait && s.message_speed < 100)
                        ),
                        enabled: true,
                    },
                    Row {
                        text: "閉じる".into(),
                        enabled: true,
                    },
                ]
            }
            syscom::VOLUME_SETTINGS | syscom::BGM_SETTINGS | syscom::VOICE_SETTINGS => {
                let fmt_ch = |name: &str, ch: usize| {
                    let pct = (s.volume[ch].clamp(0, 255) * 100 + 127) / 255;
                    if s.enabled[ch] {
                        format!("{name}: {pct}%")
                    } else {
                        format!("{name}: OFF")
                    }
                };
                vec![
                    Row {
                        text: format!("{}  (+)", fmt_ch("BGM", channel::BGM)),
                        enabled: true,
                    },
                    Row {
                        text: format!("{}  (-)", fmt_ch("BGM", channel::BGM)),
                        enabled: true,
                    },
                    Row {
                        text: format!("{}  (+)", fmt_ch("VOICE", channel::KOE)),
                        enabled: true,
                    },
                    Row {
                        text: format!("{}  (-)", fmt_ch("VOICE", channel::KOE)),
                        enabled: true,
                    },
                    Row {
                        text: format!("{}  (+)", fmt_ch("SFX", channel::PCM)),
                        enabled: true,
                    },
                    Row {
                        text: format!("{}  (-)", fmt_ch("SFX", channel::PCM)),
                        enabled: true,
                    },
                    Row {
                        text: format!("{}  (+)", fmt_ch("SE", channel::SE)),
                        enabled: true,
                    },
                    Row {
                        text: format!("{}  (-)", fmt_ch("SE", channel::SE)),
                        enabled: true,
                    },
                    Row {
                        text: "閉じる".into(),
                        enabled: true,
                    },
                ]
            }
            _ => vec![
                Row {
                    text: format!(
                        "既読スキップ: {}",
                        if machine.sys.syscom.skip_mode { "ON" } else { "OFF" }
                    ),
                    enabled: true,
                },
                Row {
                    text: format!("オートモード: {}", if s.auto_mode { "ON" } else { "OFF" }),
                    enabled: true,
                },
                Row {
                    text: format!("BGMフェード: {}", if s.bgm_koe_fade { "ON" } else { "OFF" }),
                    enabled: true,
                },
                Row {
                    text: "閉じる".into(),
                    enabled: true,
                },
            ],
        };
        let selected = self.overlay.selected.min(rows.len().saturating_sub(1));
        self.overlay.title = title;
        self.overlay.rows = rows;
        self.overlay.selected = selected;
    }

    fn apply(&mut self, machine: &mut Machine, row: usize) -> bool {
        use crate::settings::{channel, syscom};
        let s = &mut machine.sys.settings;
        match self.kind {
            syscom::MESSAGE_SPEED => match row {
                0 => {
                    s.message_no_wait = true;
                    s.message_speed = 255;
                    true
                }
                1 => {
                    s.message_no_wait = false;
                    s.message_speed = 220;
                    true
                }
                2 => {
                    s.message_no_wait = false;
                    s.message_speed = 140;
                    true
                }
                3 => {
                    s.message_no_wait = false;
                    s.message_speed = 60;
                    true
                }
                _ => true,
            },
            syscom::VOLUME_SETTINGS | syscom::BGM_SETTINGS | syscom::VOICE_SETTINGS => {
                let adjust = |s: &mut crate::settings::Settings, ch: usize, delta: i32| {
                    let next = (s.volume[ch] + delta).clamp(0, 255);
                    s.volume[ch] = next;
                    s.enabled[ch] = next > 0;
                };
                match row {
                    0 => adjust(s, channel::BGM, 26),
                    1 => adjust(s, channel::BGM, -26),
                    2 => adjust(s, channel::KOE, 26),
                    3 => adjust(s, channel::KOE, -26),
                    4 => adjust(s, channel::PCM, 26),
                    5 => adjust(s, channel::PCM, -26),
                    6 => adjust(s, channel::SE, 26),
                    7 => adjust(s, channel::SE, -26),
                    _ => return true,
                }
                self.rebuild(machine);
                false
            }
            _ => match row {
                0 => {
                    machine.sys.syscom.skip_mode = !machine.sys.syscom.skip_mode;
                    self.rebuild(machine);
                    false
                }
                1 => {
                    s.auto_mode = !s.auto_mode;
                    self.rebuild(machine);
                    false
                }
                2 => {
                    s.bgm_koe_fade = !s.bgm_koe_fade;
                    self.rebuild(machine);
                    false
                }
                _ => true,
            },
        }
    }
}

impl LongOp for SettingsDialog {
    fn step(&mut self, machine: &mut Machine) -> Result<bool> {
        if let Some(overlay) = &machine.sys.ui.overlay {
            self.overlay.hit_rects.clone_from(&overlay.hit_rects);
        }
        let Some(choice) = navigate(machine, &mut self.overlay) else {
            machine.sys.ui.overlay = Some(self.overlay.clone());
            return Ok(false);
        };
        let done = match choice {
            Some(row) => self.apply(machine, row),
            None => true,
        };
        if done {
            machine.sys.ui.overlay = None;
            Ok(true)
        } else {
            machine.sys.ui.overlay = Some(self.overlay.clone());
            Ok(false)
        }
    }

    fn name(&self) -> &'static str {
        "settings dialog"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_input_handles_focus_typing_and_editbox_events() {
        let mut ui = Ui::default();
        ui.create_input(1, &[10, 20, 210, 50, 16, 0, 0, 0, 255, 255, 255]);
        ui.create_input(2, &[10, 70, 210, 100, 16, 0, 0, 0, 255, 255, 255]);
        assert_eq!(ui.focused_input, Some(1));

        let mut events = vec![
            InputEvent::Press(Button::Left),
            InputEvent::Text("ab".into()),
            InputEvent::KeyDown(Key::Backspace),
            InputEvent::Text("c".into()),
            InputEvent::KeyDown(Key::Enter),
        ];
        ui.handle_inputs((50, 80), &mut events);
        assert_eq!(ui.focused_input, Some(2));
        assert_eq!(ui.inputs[&2].text, "ac");
        assert!(ui.editbox_events[0], "enter event recorded");
        assert!(ui.editbox_events[3], "changed event recorded");
    }

    #[test]
    fn message_box_uses_reallive_zero_ok_nonzero_cancel_codes() {
        let ok_cancel = MessageBox::new("Quit?".into(), "Exit game?".into(), true);
        assert_eq!(ok_cancel.results, vec![0, 1]);
        assert_eq!(ok_cancel.overlay.rows.len(), 2);

        let ok_only = MessageBox::new("Info".into(), "Saved".into(), false);
        assert_eq!(ok_only.results, vec![0]);
    }

    #[test]
    fn slot_menu_prefers_localized_gameexe_labels() {
        let localized = crate::gameexe::Gameexe::parse(
            "#DLGSAVEMESSAGE_TITLE_STR=\"保存\"\n\
             #DLGLOADMESSAGE_TITLE_STR=\"读取\"\n\
             #SAVE_NODATA=\"没有数据\"\n",
        );
        assert_eq!(SlotMenu::dialog_title(&localized, true), "保存");
        assert_eq!(SlotMenu::dialog_title(&localized, false), "读取");
        assert_eq!(SlotMenu::nodata_label(&localized), "没有数据");

        let syscom_only = crate::gameexe::Gameexe::parse(
            "#SYSCOM.000=\"存档\"\n#SYSCOM.001=\"读档\"\n",
        );
        assert_eq!(SlotMenu::dialog_title(&syscom_only, true), "存档");
        assert_eq!(SlotMenu::dialog_title(&syscom_only, false), "读档");
        assert_eq!(SlotMenu::nodata_label(&syscom_only), "----");

        let empty = crate::gameexe::Gameexe::parse("");
        assert_eq!(SlotMenu::dialog_title(&empty, true), "セーブ");
        assert_eq!(SlotMenu::dialog_title(&empty, false), "ロード");
        assert_eq!(SlotMenu::nodata_label(&empty), "----");
    }
}
