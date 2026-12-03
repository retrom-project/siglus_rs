//! Text window buttons: the boxes a window frame declares
//! (`#WAKU.set.no.CLEAR_BOX` and friends), drawn from the frame's `BTN`
//! image and clicked while the game waits for the player. Each button's
//! patterns start at a fixed base (eight per button); the pattern within
//! is its state: 0 normal, 1 under the pointer, 2 pressed, 3 on (for the
//! skip and auto mode toggles), 4 on and under the pointer. (The voice
//! replay button's patterns are a guess: no known frame draws one.)

use crate::surface::{Rect, Surface};
use crate::system::System;
use crate::textout::Geometry;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Clear,
    MsgBk,
    MsgBkLeft,
    MsgBkRight,
    KoePlay,
    ReadJump,
    AutoMode,
    /// `#WBCALL.nnn`: a script routine.
    Extra(usize),
}

impl Kind {
    const ALL: [Kind; 15] = [
        Kind::Clear,
        Kind::MsgBk,
        Kind::MsgBkLeft,
        Kind::MsgBkRight,
        Kind::Extra(0),
        Kind::Extra(1),
        Kind::Extra(2),
        Kind::Extra(3),
        Kind::Extra(4),
        Kind::Extra(5),
        Kind::Extra(6),
        Kind::Extra(7),
        Kind::KoePlay,
        Kind::ReadJump,
        Kind::AutoMode,
    ];

    fn name(self) -> String {
        match self {
            Kind::Clear => "CLEAR".into(),
            Kind::MsgBk => "MSGBK".into(),
            Kind::MsgBkLeft => "MSGBKLEFT".into(),
            Kind::MsgBkRight => "MSGBKRIGHT".into(),
            Kind::KoePlay => "KOEPLAY".into(),
            Kind::ReadJump => "READJUMP".into(),
            Kind::AutoMode => "AUTOMODE".into(),
            Kind::Extra(n) => format!("EXBTN_{n:03}"),
        }
    }

    /// The first pattern of the button in the `BTN` image.
    fn base_pattern(self) -> i32 {
        match self {
            Kind::Clear => 8,
            Kind::MsgBk => 16,
            Kind::MsgBkLeft => 24,
            Kind::MsgBkRight => 32,
            Kind::Extra(n) => 40 + 8 * n as i32,
            Kind::KoePlay => 120,
            Kind::ReadJump => 104,
            Kind::AutoMode => 112,
        }
    }

    /// The global switch (`#WINDOW_CLEAR_USE`...).
    fn global_use(self) -> &'static str {
        match self {
            Kind::Clear => "WINDOW_CLEAR_USE",
            Kind::MsgBk => "WINDOW_MSGBK_USE",
            Kind::MsgBkLeft => "WINDOW_MSGBKLEFT_USE",
            Kind::MsgBkRight => "WINDOW_MSGBKRIGHT_USE",
            Kind::KoePlay => "WINDOW_KOEPLAY_USE",
            Kind::ReadJump => "WINDOW_READJUMP_USE",
            Kind::AutoMode => "WINDOW_AUTOMODE_USE",
            Kind::Extra(_) => "WINDOW_EXBTN_USE",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowButton {
    pub kind: Kind,
    pub rect: Rect,
}

/// Whether an extra button is switched on (`SET_WINDOW_EXBTN_MOD`,
/// `CCOM_SET_WINDOW_EXBTN_ON/OFF`).
pub fn extra_enabled(sys: &System, n: usize) -> bool {
    let key = crate::modules::sys_max::EXBTN_MOD + n as u16;
    sys.remembered.get(&key).copied().unwrap_or(1) != 0 && !sys.exbtn_hidden.contains(&n)
}

/// Resolves a per-button image key (used by `#WAKU.xxx.TYPE=5` frames, where
/// each button names its own multi-pattern image instead of sharing `BTN`).
fn individual_image_name(sys: &System, prefix: &str, kind: Kind) -> Option<(String, bool)> {
    let exe = &sys.gameexe;
    let get = |suffix: &str| {
        exe.str(&format!("{prefix}{suffix}"))
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
    };
    match kind {
        Kind::ReadJump | Kind::AutoMode => {
            let base = kind.name();
            let on_name = get(&format!("{base}_ON_BTN"));
            let off_name = get(&format!("{base}_OFF_BTN"));
            let shared_toggle_image =
                on_name.is_some() && on_name == off_name;
            let chosen = if toggled(sys, kind) {
                on_name.or(off_name)
            } else {
                off_name.or(on_name)
            }
            .or_else(|| get(&format!("{base}_BTN")));
            chosen.map(|name| (name, shared_toggle_image))
        }
        Kind::Extra(n) => {
            let key = crate::modules::sys_max::EXBTN_MOD + n as u16;
            let raw_mode = sys.remembered.get(&key).copied().unwrap_or(1);
            let zero_based = raw_mode.saturating_sub(1).max(0);
            let name = get(&format!("EXBTN_{n:03}_BTN.{zero_based:03}"))
                .or_else(|| get(&format!("EXBTN_{n:03}_BTN.{:03}", raw_mode.max(0))))
                .or_else(|| get(&format!("EXBTN_{n:03}_BTN.000")))
                .or_else(|| get(&format!("EXBTN_{n:03}_BTN")));
            name.map(|name| (name, false))
        }
        _ => get(&format!("{}_BTN", kind.name())).map(|name| (name, false)),
    }
}

/// The buttons of window `index` (placed on `geometry`).
pub fn buttons(sys: &System, index: usize, geometry: &Geometry) -> Vec<WindowButton> {
    let Some(config) = sys.text.windows.get(index) else {
        return Vec::new();
    };
    let exe = &sys.gameexe;
    let prefix = format!(
        "WAKU.{:03}.{:03}.",
        config.waku_setno,
        config.waku_pattern(sys.settings.waku_all)
    );
    let has_sheet = exe.str(&format!("{prefix}BTN")).is_some_and(|s| !s.is_empty());
    let window = geometry.window;
    let mut out = Vec::new();
    for kind in Kind::ALL {
        if exe.int(kind.global_use()).unwrap_or(1) == 0 {
            continue;
        }
        if config.buttons.get(&format!("{}_USE", kind.name())) == Some(&false) {
            continue;
        }
        if let Kind::Extra(n) = kind
            && !extra_enabled(sys, n)
        {
            continue;
        }
        if !has_sheet && individual_image_name(sys, &prefix, kind).is_none() {
            continue;
        }
        let values = exe.ints(&format!("{prefix}{}_BOX", kind.name()));
        let [origin, x, y, w, h] = values[..] else {
            continue;
        };
        if w <= 0 || h <= 0 {
            continue;
        }
        // The box is measured from a corner of the window.
        let bx = match origin {
            1 | 3 => window.right() - x - w,
            _ => window.x + x,
        };
        let by = match origin {
            2 | 3 => window.bottom() - y - h,
            _ => window.y + y,
        };
        out.push(WindowButton {
            kind,
            rect: Rect::new(bx, by, w, h),
        });
    }
    out
}

fn inside(rect: Rect, (x, y): (i32, i32)) -> bool {
    x >= rect.x && y >= rect.y && x < rect.right() && y < rect.bottom()
}

fn toggled(sys: &System, kind: Kind) -> bool {
    match kind {
        Kind::ReadJump => sys.syscom.skip_mode,
        Kind::AutoMode => sys.settings.auto_mode,
        _ => false,
    }
}

/// Draws the buttons of window `index` at `offset`.
pub fn draw(
    sys: &mut System,
    frame: &mut Surface,
    index: usize,
    geometry: &Geometry,
    offset: (i32, i32),
    alpha: u8,
) {
    let list = buttons(sys, index, geometry);
    if list.is_empty() {
        return;
    }
    let config = &sys.text.windows[index];
    let prefix = format!(
        "WAKU.{:03}.{:03}.",
        config.waku_setno,
        config.waku_pattern(sys.settings.waku_all)
    );
    let sheet_name = sys
        .gameexe
        .str(&format!("{prefix}BTN"))
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let sheet_image = sheet_name
        .as_deref()
        .and_then(|name| crate::textout::load_named(sys, name));
    let mouse = sys.input.mouse;
    let held = sys.input.keys_held.contains(&100);
    for button in list {
        let over = inside(button.rect, mouse);
        let is_on = toggled(sys, button.kind);
        if let Some((name, shared_toggle)) = individual_image_name(sys, &prefix, button.kind)
            && let Some(image) = crate::textout::load_named(sys, &name)
        {
            let desired = match (is_on && shared_toggle, over, held) {
                (true, true, _) => 1,
                (true, false, _) => 2,
                (false, true, true) => 2,
                (false, true, false) => 1,
                (false, false, _) => 0,
            };
            let region = image.region(desired);
            let pattern = if region.x2 > region.x1 { desired } else { 0 };
            crate::textout::draw_image(
                frame,
                &image,
                pattern,
                button.rect.x + offset.0,
                button.rect.y + offset.1,
                alpha,
            );
            continue;
        }
        let Some(image) = sheet_image.as_ref() else {
            continue;
        };
        let state = match (is_on, over) {
            (true, true) => 4,
            (true, false) => 3,
            (false, true) if held => 2,
            (false, true) => 1,
            (false, false) => 0,
        };
        let pattern = button.kind.base_pattern() + state;
        // Patterns a frame leaves empty fall back to the plain one.
        let region = image.region(pattern);
        let pattern = if region.x2 > region.x1 {
            pattern
        } else {
            button.kind.base_pattern()
        };
        crate::textout::draw_image(
            frame,
            image,
            pattern,
            button.rect.x + offset.0,
            button.rect.y + offset.1,
            alpha,
        );
    }
}

/// The button under the pointer in a visible window, if any.
pub fn hit(sys: &mut System) -> Option<Kind> {
    if sys.text.hidden_temporarily || sys.gfx.interface_hidden {
        return None;
    }
    let mouse = sys.input.mouse;
    for index in 0..sys.text.states.len() {
        if !sys.text.states[index].visible || sys.text.display_off[index] {
            continue;
        }
        let geometry = crate::textout::geometry(sys, index);
        if let Some(button) = buttons(sys, index, &geometry)
            .into_iter()
            .find(|b| inside(b.rect, mouse))
        {
            return Some(button.kind);
        }
    }
    None
}

/// Carries out a click on a button. Returns true when the machine jumped
/// (an extra button's routine was called).
pub fn press(machine: &mut crate::machine::Machine, kind: Kind) -> anyhow::Result<bool> {
    let sys = &mut machine.sys;
    match kind {
        Kind::Clear => sys.text.hidden_temporarily = true,
        Kind::MsgBk | Kind::MsgBkLeft => crate::backlog::open(sys),
        Kind::MsgBkRight => {}
        Kind::KoePlay => {
            let (koe, _) = sys.last_koe;
            if koe >= 0 {
                crate::modules::sound::koe_play(machine, koe, None);
            }
        }
        Kind::ReadJump => sys.syscom.skip_mode = !sys.syscom.skip_mode,
        Kind::AutoMode => sys.settings.auto_mode = !sys.settings.auto_mode,
        Kind::Extra(n) => {
            let values = machine.gameexe.ints(&format!("WBCALL.{n:03}"));
            let Some(&scene) = values.first() else {
                return Ok(false);
            };
            let entrypoint = values.get(1).copied().unwrap_or(0);
            let scenario = machine.archive.scenario(scene)?;
            let ip = scenario.entrypoint(entrypoint).unwrap_or(0);
            // The paused wait resumes when the routine returns
            // (`rtlButton`).
            machine.stack.push(crate::machine::Frame::new(
                scenario,
                ip,
                crate::machine::FrameKind::Farcall,
            ));
            machine.sys.push_menu_ui();
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::rc::Rc;

    use super::*;
    use crate::gameexe::Gameexe;
    use crate::system::SystemOptions;

    #[test]
    fn type5_per_button_images_resolve_buttons_without_btn_sheet() {
        let exe = Gameexe::parse(
            "#SCREENSIZE_MOD = 999, 1280, 720\n\
             #WAKU.000.TYPE = 5\n\
             #WAKU.000.000.NAME = \"_waku00\"\n\
             #WAKU.000.000.EXBTN_000_BTN.000 = \"save00\"\n\
             #WAKU.000.000.EXBTN_000_BOX = 0: 1075, 33, 50, 20\n\
             #WAKU.000.000.READJUMP_OFF_BTN = \"skip00\"\n\
             #WAKU.000.000.READJUMP_ON_BTN = \"skip00\"\n\
             #WAKU.000.000.READJUMP_BOX = 0: 1075, 80, 50, 20\n\
             #WINDOW.002.WAKU_SETNO = 0\n\
             #WINDOW.002.EXBTN_000_USE = 1\n\
             #WINDOW.002.READJUMP_USE = 1\n",
        );
        let sys = System::new(
            Rc::new(exe),
            PathBuf::new(),
            SystemOptions {
                virtual_clock: true,
                audio: false,
                persist: false,
                save_dir: None,
                nls: crate::nls::Nls::Sjis,
                fonts: false,
            },
        );
        let geom = Geometry {
            window: Rect::new(0, 586, 1280, 134),
            text: Rect::new(220, 608, 832, 100),
        };
        let list = buttons(&sys, 2, &geom);
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].kind, Kind::Extra(0));
        assert_eq!(list[0].rect, Rect::new(1075, 619, 50, 20));
        assert_eq!(list[1].kind, Kind::ReadJump);
        assert_eq!(list[1].rect, Rect::new(1075, 666, 50, 20));
    }
}
