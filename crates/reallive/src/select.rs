//! Selections: options listed in a text window (`select`, `select_w`),
//! `#SELBTN` buttons (`select_s`) and button objects (`select_objbtn`).
//!
//! All five option effects are honoured: `colour(n)`, `title` (shown but
//! not selectable), `hide`, `blank` (an empty unselectable slot) and
//! `cursor` (initial highlight). Each applies when its condition is absent
//! or true. The store register receives the option's position in the
//! source, hidden options included.

use anyhow::Result;

use crate::bytecode::{Select, SelectOption, select_effect};
use crate::input::{Button, InputEvent, Key};
use crate::machine::{LongOp, Machine};
use crate::nls::cell_width;
use crate::surface::{Rect, Surface};
use crate::system::System;
use crate::textout;

/// An option after its conditions were evaluated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    /// Position in the source (the value stored on selection).
    pub index: usize,
    pub text: String,
    pub enabled: bool,
    /// Occupies a slot without text.
    pub blank: bool,
    pub colour: Option<i32>,
}

/// Evaluates options; returns the visible ones and the initial cursor.
pub fn evaluate(machine: &mut Machine, select: &Select) -> Result<(Vec<Choice>, Option<usize>)> {
    let (mut choices, cursor) = evaluate_options(machine, &select.options)?;
    for choice in &mut choices {
        if !choice.blank {
            choice.text = machine.sys.translate_hook_text(&choice.text);
        }
    }
    Ok((choices, cursor))
}

/// Evaluates a slice of select-style options (used by `select` and `MULTI_MESSAGE`).
pub fn evaluate_options(
    machine: &mut Machine,
    options: &[SelectOption],
) -> Result<(Vec<Choice>, Option<usize>)> {
    let mut choices = Vec::new();
    let mut cursor = None;
    for (index, option) in options.iter().enumerate() {
        let text = machine.eval_str(&option.text)?;
        let mut choice = Choice {
            index,
            text,
            enabled: true,
            blank: false,
            colour: None,
        };
        let mut hidden = false;
        for condition in &option.conditions {
            let applies = match &condition.condition {
                Some(expression) => machine.eval_int(expression)? != 0,
                None => true,
            };
            if !applies {
                continue;
            }
            let argument = match &condition.argument {
                Some(expression) => Some(machine.eval_int(expression)?),
                None => None,
            };
            match condition.effect {
                select_effect::COLOUR => choice.colour = Some(argument.unwrap_or(0)),
                select_effect::TITLE => {
                    choice.enabled = false;
                    if let Some(colour) = argument {
                        choice.colour = Some(colour);
                    }
                }
                select_effect::HIDE => hidden = true,
                select_effect::BLANK => {
                    choice.blank = true;
                    choice.enabled = false;
                }
                select_effect::CURSOR => cursor = Some(choices.len()),
                other => machine.note_unimplemented(format!("select effect {:?}", other as char)),
            }
        }
        if !hidden {
            choices.push(choice);
        }
    }
    Ok((choices, cursor))
}

/// One laid-out option.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub choice: Choice,
    pub rect: Rect,
}

/// `#SELBTN.nnn` presentation.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ButtonStyle {
    pub name: Option<String>,
    pub back: Option<String>,
    pub moji_size: i32,
    pub moji_rep_x: i32,
    pub moji_pos_rep: (i32, i32),
    /// 0 left-aligned, 1 centered (default), 2 right-aligned.
    pub moji_pos_mod: i32,
    pub moji_dark: i32,
    pub moji_shadow: bool,
    pub default_colour: i32,
    pub select_colour: i32,
    /// (pattern, dx, dy) for normal, highlighted, pushed, disabled.
    pub frames: [(i32, i32, i32); 4],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Layout {
    /// In a text window; rects are relative to its text origin.
    Window(usize),
    /// `#SELBTN` buttons in screen coordinates.
    Buttons(ButtonStyle),
}

/// What the renderer shows while a selection is running.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selection {
    pub layout: Layout,
    pub items: Vec<Item>,
    pub highlighted: Option<usize>,
    pub pressed: Option<usize>,
}

impl Selection {
    fn hit(&self, sys: &mut System, (mx, my): (i32, i32)) -> Option<usize> {
        let origin = match self.layout {
            Layout::Window(window) => {
                let geometry = textout::geometry(sys, window);
                (geometry.text.x, geometry.text.y)
            }
            Layout::Buttons(_) => (0, 0),
        };
        self.items.iter().position(|item| {
            let r = item.rect;
            let (x, y) = (mx - origin.0, my - origin.1);
            x >= r.x && y >= r.y && x < r.right() && y < r.bottom()
        })
    }

    fn step(&mut self, sys: &mut System) -> Step {
        let count = self.items.len();
        let selectable = |items: &[Item], i: usize| items[i].choice.enabled;
        let move_by = |items: &[Item], from: Option<usize>, delta: isize| -> Option<usize> {
            let mut at = from.map_or(if delta > 0 { -1 } else { count as isize }, |i| i as isize);
            for _ in 0..count {
                at = (at + delta).rem_euclid(count as isize);
                if selectable(items, at as usize) {
                    return Some(at as usize);
                }
            }
            from
        };
        let mouse = sys.input.mouse;
        let hovered = self.hit(sys, mouse).filter(|&i| selectable(&self.items, i));
        if hovered.is_some() && hovered != self.highlighted {
            sys.play_se(0);
            self.highlighted = hovered;
        }
        let events = std::mem::take(&mut sys.input.events);
        let mut rest = Vec::new();
        let mut result = Step::Continue;
        for event in events {
            match event {
                InputEvent::KeyDown(Key::Up | Key::Left) => {
                    self.highlighted = move_by(&self.items, self.highlighted, -1);
                }
                InputEvent::KeyDown(Key::Down | Key::Right | Key::Tab) => {
                    self.highlighted = move_by(&self.items, self.highlighted, 1);
                }
                InputEvent::KeyDown(Key::Enter | Key::Space) => {
                    if let Some(i) = self.highlighted.filter(|&i| selectable(&self.items, i)) {
                        result = Step::Chosen(i);
                    }
                }
                InputEvent::KeyDown(Key::Char(c @ '1'..='9')) => {
                    let n = c as usize - '1' as usize;
                    let nth = (0..count).filter(|&i| selectable(&self.items, i)).nth(n);
                    if let Some(i) = nth {
                        result = Step::Chosen(i);
                    }
                }
                InputEvent::Press(Button::Left) => {
                    self.pressed = hovered;
                    if let Some(i) = hovered {
                        self.highlighted = Some(i);
                    }
                }
                InputEvent::Release(Button::Left) => {
                    let pressed = self.pressed.take();
                    if let Some(i) = hovered
                        && pressed == Some(i)
                    {
                        result = Step::Chosen(i);
                    }
                }
                InputEvent::Press(Button::Right) | InputEvent::KeyDown(Key::Escape) => {
                    result = Step::Menu;
                }
                InputEvent::Press(Button::WheelUp) | InputEvent::KeyDown(Key::PageUp) => {
                    crate::backlog::open(sys);
                }
                other => rest.push(other),
            }
            if result != Step::Continue {
                break;
            }
        }
        sys.input.events = rest;
        result
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    Continue,
    Chosen(usize),
    Menu,
}

fn lay_out_in_window(sys: &mut System, window: usize, choices: Vec<Choice>) -> Vec<Item> {
    let config = sys.text.windows[window].clone();
    let line = textout::line_height(&config);
    let cell = config.moji_size + config.moji_rep.0;
    let (_, rows) = config.moji_cnt;
    // Options go below any text already shown; clear if they do not fit.
    let state = &sys.text.states[window];
    let mut row = if state.chars.is_empty() {
        0
    } else {
        state.line + i32::from(state.x > 0)
    };
    if row + choices.len() as i32 > rows.max(1) {
        textout::clear_window(sys, window);
        row = 0;
    }
    let indent = if config.selcom_use {
        config.selcom_mojipos.max(0)
    } else {
        0
    };
    choices
        .into_iter()
        .enumerate()
        .map(|(i, choice)| {
            let width: i32 = choice
                .text
                .chars()
                .map(|c| cell_width(c) as i32 * cell / 2)
                .sum();
            let y = config.luby_size + (row + i as i32) * line;
            Item {
                rect: Rect::new(indent, y - config.moji_rep.1 / 2, width.max(cell), line),
                choice,
            }
        })
        .collect()
}

fn button_style(sys: &mut System, set: i32) -> (ButtonStyle, (i32, i32), (i32, i32), (bool, bool)) {
    let exe = sys.gameexe.clone();
    let key = |part: &str| format!("SELBTN.{set:03}.{part}");
    let pair = |part: &str| {
        let values = exe.ints(&key(part));
        (
            values.first().copied().unwrap_or(0),
            values.get(1).copied().unwrap_or(0),
        )
    };
    let frame = |part: &str| {
        let values = exe.ints(&key(part));
        (
            values.first().copied().unwrap_or(0),
            values.get(1).copied().unwrap_or(0),
            values.get(2).copied().unwrap_or(0),
        )
    };
    let named = |part: &str| {
        exe.str(&key(part))
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    let default_colour = exe.int(&key("MOJIDEFAULTCOL")).unwrap_or(0);
    let mut select_colour = exe.int(&key("MOJISELECTCOL")).unwrap_or(1);
    if select_colour == default_colour {
        // Highlighting in the default colour would be invisible.
        select_colour = 1;
    }
    if select_colour < 0 {
        select_colour = default_colour;
    }
    let centering = pair("CENTERING");
    let moji_size_vals = exe.ints(&key("MOJISIZE"));
    let moji_size = moji_size_vals.first().copied().unwrap_or(24).max(1);
    let moji_rep_x = moji_size_vals.get(1).copied().unwrap_or(0);
    let moji_pos_rep = pair("MOJIPOSREP");
    let moji_pos_mod = exe.int(&key("MOJIPOSMOD")).unwrap_or(1);
    let moji_dark = exe.int(&key("MOJIDARK")).unwrap_or(0).clamp(0, 255);
    let moji_shadow = exe.int(&key("MOJISHADOW")).unwrap_or(1) != 0;
    let style = ButtonStyle {
        name: named("NAME"),
        back: named("BACK"),
        moji_size,
        moji_rep_x,
        moji_pos_rep,
        moji_pos_mod,
        moji_dark,
        moji_shadow,
        default_colour,
        select_colour,
        frames: [
            frame("NORMAL"),
            frame("SELECT"),
            frame("PUSH"),
            frame("DONTSEL"),
        ],
    };
    (
        style,
        pair("BASEPOS"),
        pair("REPPOS"),
        (centering.0 != 0, centering.1 != 0),
    )
}

fn lay_out_buttons(sys: &mut System, set: i32, choices: Vec<Choice>) -> (ButtonStyle, Vec<Item>) {
    let (style, base, rep, centre) = button_style(sys, set);
    let pattern = style.frames[0].0;
    let size = style
        .name
        .as_deref()
        .and_then(|name| textout::load_named(sys, name))
        .map(|image| {
            let region = image.region(pattern);
            (region.width(), region.height())
        })
        .or_else(|| {
            let image = textout::load_named(sys, style.back.as_deref()?)?;
            let region = image.region(pattern);
            Some((region.width(), region.height()))
        })
        .unwrap_or((style.moji_size * 12, style.moji_size * 3 / 2));
    let count = choices.len() as i32;
    let x = if centre.0 {
        (sys.gfx.width - ((count - 1) * rep.0 + size.0)) / 2
    } else {
        base.0
    };
    let y = if centre.1 {
        (sys.gfx.height - ((count - 1) * rep.1 + size.1)) / 2
    } else {
        base.1
    };
    let items = choices
        .into_iter()
        .enumerate()
        .map(|(i, choice)| Item {
            rect: Rect::new(x + rep.0 * i as i32, y + rep.1 * i as i32, size.0, size.1),
            choice,
        })
        .collect();
    (style, items)
}

/// Runs a selection built from a select element.
#[derive(Debug)]
pub struct SelectOp {
    selection: Selection,
    /// `select_w`: the window to restore afterwards.
    restore_window: Option<usize>,
}

impl SelectOp {
    fn new(
        machine: &mut Machine,
        layout: Layout,
        items: Vec<Item>,
        cursor: Option<usize>,
        restore_window: Option<usize>,
    ) -> Self {
        let sys = &mut machine.sys;
        // Skip mode stops at choices.
        sys.syscom.skip_mode = false;
        let highlighted = cursor.or_else(|| items.iter().position(|item| item.choice.enabled));
        let selection = Selection {
            layout,
            items,
            highlighted: if sys.input.key_mouse || cursor.is_some() {
                highlighted
            } else {
                None
            },
            pressed: None,
        };
        sys.selection = Some(selection.clone());
        Self {
            selection,
            restore_window,
        }
    }
}

impl LongOp for SelectOp {
    fn step(&mut self, machine: &mut Machine) -> Result<bool> {
        if machine.sys.text.backlog_view.is_some() {
            crate::backlog::handle_input(&mut machine.sys);
            return Ok(false);
        }
        let step = self.selection.step(&mut machine.sys);
        machine.sys.selection = Some(self.selection.clone());
        match step {
            Step::Continue => Ok(false),
            Step::Menu => {
                if !crate::modules::menu::invoke_cancel_call(machine)? {
                    crate::modules::menu::open_context_menu(machine)?;
                }
                Ok(false)
            }
            Step::Chosen(i) => {
                let choice = self.selection.items[i].choice.clone();
                machine.sys.play_se(1);
                machine.sys.selection = None;
                if machine.selpoint_auto {
                    crate::save::remember_selection(machine);
                }
                if machine.sys.read_jump_cancel {
                    machine.sys.syscom.skip_mode = false;
                }
                machine.store = choice.index as i32;
                let sys = &mut machine.sys;
                sys.text.log.push(format!("→ {}", choice.text));
                sys.text
                    .current_page
                    .lines
                    .push(format!("→ {}", choice.text));
                sys.text.commit_page();
                match (&self.selection.layout, self.restore_window) {
                    (Layout::Window(window), Some(restore)) => {
                        textout::close_window(sys, *window);
                        sys.text.active = restore;
                    }
                    (Layout::Window(window), None) => textout::clear_window(sys, *window),
                    _ => {}
                }
                Ok(true)
            }
        }
    }

    fn name(&self) -> &'static str {
        "select"
    }
}

/// `select` / `select_w`: options in a text window.
pub fn window_select(machine: &mut Machine, select: &Select, separate_window: bool) -> Result<()> {
    let (choices, cursor) = evaluate(machine, select)?;
    let active = machine.sys.text.active;
    let mut restore = None;
    let mut window = active;
    if separate_window {
        let computed = match &select.window {
            Some(expression) => machine.eval_int(expression)?,
            None => -1,
        };
        let default = machine.gameexe.int("DEFAULT_SEL_WINDOW").unwrap_or(-1);
        let chosen = if computed >= 0 { computed } else { default };
        if chosen >= 0 && (chosen as usize) < machine.sys.text.states.len() {
            window = chosen as usize;
            restore = Some(active);
            for index in 0..machine.sys.text.states.len() {
                if index != window {
                    textout::close_window(&mut machine.sys, index);
                }
            }
            textout::clear_window(&mut machine.sys, window);
            machine.sys.text.active = window;
        }
    }
    textout::open_window(&mut machine.sys, window);
    let items = lay_out_in_window(&mut machine.sys, window, choices);
    let op = SelectOp::new(machine, Layout::Window(window), items, cursor, restore);
    machine.push_long_op(Box::new(op));
    Ok(())
}

/// `select_s`: `#SELBTN` buttons.
pub fn button_select(machine: &mut Machine, select: &Select) -> Result<()> {
    let (choices, cursor) = evaluate(machine, select)?;
    let requested = match &select.window {
        Some(expression) => machine.eval_int(expression)?,
        None => 0,
    };
    let set = if machine
        .gameexe
        .filter(&format!("SELBTN.{requested:03}"))
        .next()
        .is_some()
    {
        requested
    } else {
        0
    };
    let (style, items) = lay_out_buttons(&mut machine.sys, set, choices);
    let op = SelectOp::new(machine, Layout::Buttons(style), items, cursor, None);
    machine.push_long_op(Box::new(op));
    Ok(())
}

/// Draws the options of a window selection (called by the text renderer).
pub fn draw_window_items(
    sys: &mut System,
    frame: &mut Surface,
    window: usize,
    origin: (i32, i32),
    alpha: u8,
) {
    let Some(selection) = sys.selection.clone() else {
        return;
    };
    if selection.layout != Layout::Window(window) {
        return;
    }
    let config = sys.text.windows[window].clone();
    let size = config.moji_size;
    let cell = size + config.moji_rep.0;
    for (i, item) in selection.items.iter().enumerate() {
        if item.choice.blank {
            continue;
        }
        let highlighted = selection.highlighted == Some(i);
        let r = item.rect;
        if highlighted {
            let bar = Rect::new(origin.0 + r.x - 2, origin.1 + r.y, r.w + 4, r.h);
            let attr = crate::settings::WindowAttr {
                r: 255,
                g: 255,
                b: 255,
                alpha: 64,
                filter: 1,
            };
            textout::draw_backing(frame, bar, None, attr, alpha);
        }
        let colour_index = item.choice.colour.unwrap_or(0);
        let mut colour = textout::colour_index(sys, colour_index);
        if !item.choice.enabled
            || (config.selcom_mojidark != 0 && !highlighted && selection.highlighted.is_some())
        {
            colour = colour.map(|c| c / 2);
        }
        let mut x = origin.0 + r.x;
        let y = origin.1 + r.y + config.moji_rep.1 / 2;
        let shadow = config.moji_shadow.then_some([0, 0, 0]);
        for c in item.choice.text.chars() {
            textout::draw_glyph(frame, sys, c, x, y, size, colour, shadow, alpha);
            x += cell_width(c) as i32 * cell / 2;
        }
    }
}

/// Draws `#SELBTN` buttons.
pub fn draw_buttons(sys: &mut System, frame: &mut Surface) {
    if sys.gfx.ccom_hide_buttons {
        return;
    }
    let Some(selection) = sys.selection.clone() else {
        return;
    };
    let Layout::Buttons(style) = &selection.layout else {
        return;
    };
    let attr = sys.settings.window_attr;
    let name = style
        .name
        .as_deref()
        .and_then(|name| textout::load_named(sys, name));
    let back = style
        .back
        .as_deref()
        .and_then(|back| textout::load_named(sys, back));
    for (i, item) in selection.items.iter().enumerate() {
        if item.choice.blank {
            continue;
        }
        let r = item.rect;
        let highlighted = selection.highlighted == Some(i);
        let state = if !item.choice.enabled {
            3
        } else if highlighted && selection.pressed == Some(i) {
            2
        } else if highlighted {
            1
        } else {
            0
        };
        let (pattern, dx, dy) = style.frames[state];
        if let Some(back) = &back {
            let region = back.region(pattern);
            let mask_rect = Rect::from_corners(region.x1, region.y1, region.x2, region.y2);
            textout::draw_backing_region(
                frame,
                Rect::new(r.x + dx, r.y + dy, mask_rect.w, mask_rect.h),
                Some((&back.surface, mask_rect)),
                attr,
                255,
            );
        }
        if let Some(name) = &name {
            textout::draw_image(frame, name, pattern, r.x + dx, r.y + dy, 255);
        } else if back.is_none() {
            textout::draw_backing(
                frame,
                Rect::new(r.x + dx, r.y + dy, r.w, r.h),
                None,
                attr,
                255,
            );
        }
        let colour_index = match item.choice.colour {
            Some(colour) if !highlighted || !item.choice.enabled => colour,
            _ if highlighted => style.select_colour,
            _ => style.default_colour,
        };
        let mut colour = textout::colour_index(sys, colour_index);
        if !item.choice.enabled {
            colour = colour.map(|c| c / 2);
        } else if style.moji_dark > 0 && !highlighted && selection.highlighted.is_some() {
            let keep = (255 - style.moji_dark.min(200)) as u32;
            colour = colour.map(|c| (u32::from(c) * keep / 255) as u8);
        }
        let shadow = style.moji_shadow.then(|| textout::colour_index(sys, 255));
        let size = style.moji_size;
        let cell = (size + style.moji_rep_x).max(1);
        let width: i32 = item
            .choice
            .text
            .chars()
            .map(|c| cell_width(c) as i32 * cell / 2)
            .sum();
        let mut x = match style.moji_pos_mod {
            0 => r.x + dx + style.moji_pos_rep.0,
            2 => r.x + dx + r.w - width - style.moji_pos_rep.0,
            _ => r.x + dx + (r.w - width) / 2 + style.moji_pos_rep.0,
        };
        let y = r.y
            + dy
            + if style.moji_pos_rep.1 != 0 {
                style.moji_pos_rep.1
            } else {
                (r.h - size) / 2
            };
        for c in item.choice.text.chars() {
            textout::draw_glyph(frame, sys, c, x, y, size, colour, shadow, 255);
            x += cell_width(c) as i32 * cell / 2;
        }
    }
}

/// Address of a foreground button object (top-level or child inside a Parent object).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ButtonTarget {
    slot: usize,
    child: Option<usize>,
}

/// `select_objbtn(group)`: waits for a click on a button object.
#[derive(Debug)]
pub struct ObjectButtonSelect {
    group: i32,
    cancelable: bool,
    hovered: Option<(ButtonTarget, i32, i32)>,
    pressed: Option<i32>,
}

impl ObjectButtonSelect {
    pub fn new(group: i32, cancelable: bool) -> Self {
        Self {
            group,
            cancelable,
            hovered: None,
            pressed: None,
        }
    }

    fn buttons(&self, sys: &mut System) -> Vec<(ButtonTarget, i32, i32, Rect)> {
        group_buttons(sys, self.group)
    }

    fn set_visual(sys: &mut System, target: ButtonTarget, visual: i32) {
        set_button_visual(sys, target, visual);
    }
}

/// Button objects of a group (including child objects inside `ObjectData::Parent`),
/// topmost first: `(target, button number, se profile, screen bounds)`.
fn group_buttons(sys: &mut System, group: i32) -> Vec<(ButtonTarget, i32, i32, Rect)> {
    let now = sys.now();
    let gfx = &mut sys.gfx;
    let mut entries: Vec<(ButtonTarget, i32, i32, Rect, (i32, i32, i32, usize, usize))> =
        Vec::new();
    for (slot, object) in gfx.fg.iter().enumerate() {
        let Some(object) = object else { continue };
        if !object.params.visible {
            continue;
        }
        let p = &object.params;
        let b = &p.button;
        if b.is_button != 0 && b.group == group && b.state == 0 {
            let bounds = object.bounds(now, &mut gfx.fonts, &gfx.colours, (0, 0));
            entries.push((
                ButtonTarget { slot, child: None },
                b.number,
                b.se,
                bounds,
                (p.z_order, p.z_layer, p.z_depth, slot, 0),
            ));
        }
        if let Some(crate::object::ObjectData::Parent(children)) = &object.data {
            let (ax, ay) = p.adjust_sum();
            let parent_off = (p.x + ax, p.y + ay);
            for (ci, child) in children.iter().enumerate() {
                let Some(child) = child else { continue };
                if !child.params.visible {
                    continue;
                }
                let cb = &child.params.button;
                if cb.is_button == 0 || cb.group != group || cb.state != 0 {
                    continue;
                }
                let bounds = child.bounds(now, &mut gfx.fonts, &gfx.colours, parent_off);
                entries.push((
                    ButtonTarget {
                        slot,
                        child: Some(ci),
                    },
                    cb.number,
                    cb.se,
                    bounds,
                    (p.z_order, p.z_layer, p.z_depth, slot, ci + 1),
                ));
            }
        }
    }
    entries.sort_by_key(|entry| std::cmp::Reverse(entry.4));
    entries
        .into_iter()
        .map(|(target, number, se, bounds, _)| (target, number, se, bounds))
        .collect()
}

fn set_button_visual(sys: &mut System, target: ButtonTarget, visual: i32) {
    let Some(object) = sys.gfx.fg.get_mut(target.slot).and_then(Option::as_mut) else {
        return;
    };
    match target.child {
        None => object.params.button.visual = visual,
        Some(ci) => {
            if let Some(crate::object::ObjectData::Parent(children)) = &mut object.data
                && let Some(child) = children.get_mut(ci).and_then(Option::as_mut)
            {
                child.params.button.visual = visual;
            }
        }
    }
}

fn play_button_se(sys: &mut System, profile: i32, event: &str, default_se: i32) {
    let key = format!("BTNOBJ.SE.{:03}.{event}", profile.max(0));
    let se = sys.gameexe.int(&key).unwrap_or(default_se);
    if se >= 0 {
        sys.play_se(se);
    }
}

/// `select_btnobjstart`..`select_btnobjend`: a button-object selection
/// the script polls (`select_btnobjnow_hit`, `select_btnobjnow_decide`)
/// instead of waiting for it.
#[derive(Debug, Clone, PartialEq)]
pub struct PolledButtons {
    pub group: i32,
    hovered: Option<(ButtonTarget, i32, i32)>,
    /// The button held down, and whether with the right button.
    pushed: Option<(i32, bool)>,
    /// A click (`>= 0`) or cancel (`-1`) not yet collected by `now_decide`,
    /// and whether it was a right click.
    decided: Option<(i32, bool)>,
    /// `select_btnobjstart_with_right_click`: right clicks work buttons too.
    pub right_click: bool,
    /// Optional 2nd parameter of `select_btnobjstart(group, cancel_mod)`:
    /// `>= 0` allows right-click / Escape cancellation (reporting `-1`).
    pub cancel_mod: i32,
}

impl Default for PolledButtons {
    fn default() -> Self {
        Self {
            group: 0,
            hovered: None,
            pushed: None,
            decided: None,
            right_click: false,
            cancel_mod: -1,
        }
    }
}

impl PolledButtons {
    pub fn new(group: i32) -> Self {
        Self {
            group,
            ..Self::default()
        }
    }

    /// Resets transient push/decide/hover state while keeping polling active
    /// (`select_btnobjinit(group)` inside a polling loop).
    pub fn reset(&mut self, sys: &mut System) {
        if let Some((target, _, _)) = self.hovered.take() {
            set_button_visual(sys, target, 0);
        }
        self.pushed = None;
        self.decided = None;
    }

    /// Drops transient pressed state (e.g. while a modal overlay owns input)
    /// without discarding active polling or hover visuals.
    pub fn clear_pushed(&mut self) {
        self.pushed = None;
    }

    /// Per frame: hover highlighting and clicks.
    pub fn update(&mut self, sys: &mut System) {
        let buttons = group_buttons(sys, self.group);
        let (mx, my) = sys.input.mouse;
        let hit = buttons
            .iter()
            .find(|(_, _, _, r)| mx >= r.x && my >= r.y && mx < r.right() && my < r.bottom())
            .map(|&(target, number, se, _)| (target, number, se));
        if hit != self.hovered {
            if let Some((target, _, _)) = self.hovered {
                set_button_visual(sys, target, 0);
            }
            if let Some((target, _, se)) = hit {
                play_button_se(sys, se, "HIT", 0);
                set_button_visual(sys, target, 1);
            }
            self.hovered = hit;
        }
        if let Some((_, number, _)) = hit {
            if self.pushed.is_some_and(|(n, _)| n != number) {
                self.pushed = None;
            }
        } else {
            self.pushed = None;
        }
        let mut rest = Vec::new();
        for event in std::mem::take(&mut sys.input.events) {
            if !self.right_click
                && self.cancel_mod >= 0
                && matches!(
                    event,
                    InputEvent::Press(Button::Right) | InputEvent::KeyDown(Key::Escape)
                )
            {
                if self.decided.is_none() {
                    self.pushed = None;
                    self.decided = Some((-1, false));
                }
                continue;
            }
            let Some((target, number, se)) = hit else {
                rest.push(event);
                continue;
            };
            let right = match event {
                InputEvent::Press(Button::Left) | InputEvent::Release(Button::Left) => false,
                InputEvent::Press(Button::Right) | InputEvent::Release(Button::Right)
                    if self.right_click =>
                {
                    true
                }
                other => {
                    rest.push(other);
                    continue;
                }
            };
            if matches!(event, InputEvent::Press(_)) {
                set_button_visual(sys, target, if right { 3 } else { 2 });
                play_button_se(sys, se, "PUSH", -1);
                self.pushed = Some((number, right));
            } else if self.pushed == Some((number, right)) {
                set_button_visual(sys, target, 1);
                self.pushed = None;
                if self.decided.is_none() {
                    play_button_se(sys, se, "DECIDE", 1);
                    self.decided = Some((number, right));
                }
            }
        }
        sys.input.events = rest;
    }

    pub fn hovered(&self) -> i32 {
        self.hovered.map_or(-1, |(_, number, _)| number)
    }

    /// The button held down (`None`: either mouse button, else only the
    /// left or right one), or -1.
    pub fn pushed(&self, right: Option<bool>) -> i32 {
        match self.pushed {
            Some((number, r)) if right.is_none_or(|want| want == r) => number,
            _ => -1,
        }
    }

    /// Collects a click (`>= 0`) or cancel (`-1`), or `-2` when nothing has
    /// been decided yet (matching RealLive `select_btnobjnow_decide`).
    pub fn take_decided(&mut self, right: Option<bool>) -> i32 {
        match self.decided {
            Some((number, r)) if number < 0 || right.is_none_or(|want| want == r) => {
                self.decided = None;
                number
            }
            _ => -2,
        }
    }

    /// Returns the highlighted button to normal.
    pub fn finish(&mut self, sys: &mut System) {
        if let Some((target, _, _)) = self.hovered.take() {
            set_button_visual(sys, target, 0);
        }
    }
}

impl LongOp for ObjectButtonSelect {
    fn step(&mut self, machine: &mut Machine) -> Result<bool> {
        let sys = &mut machine.sys;
        let buttons = self.buttons(sys);
        let (mx, my) = sys.input.mouse;
        let hit = buttons
            .iter()
            .find(|(_, _, _, r)| mx >= r.x && my >= r.y && mx < r.right() && my < r.bottom())
            .map(|&(target, number, se, _)| (target, number, se));
        if hit != self.hovered {
            if let Some((target, _, _)) = self.hovered {
                Self::set_visual(sys, target, 0);
            }
            if let Some((target, _, se)) = hit {
                play_button_se(sys, se, "HIT", 0);
                Self::set_visual(sys, target, 1);
            }
            self.hovered = hit;
        }
        if self
            .pressed
            .is_some_and(|n| hit.map(|(_, number, _)| number) != Some(n))
        {
            self.pressed = None;
        }
        let events = std::mem::take(&mut sys.input.events);
        let mut rest = Vec::new();
        let mut result = None;
        for event in events {
            match event {
                InputEvent::Press(Button::Left) => {
                    if let Some((target, number, se)) = hit {
                        self.pressed = Some(number);
                        Self::set_visual(sys, target, 2);
                        play_button_se(sys, se, "PUSH", -1);
                    } else {
                        self.pressed = None;
                    }
                }
                InputEvent::Release(Button::Left) => {
                    let pressed = self.pressed.take();
                    if let Some((target, number, se)) = hit
                        && pressed == Some(number)
                    {
                        Self::set_visual(sys, target, 0);
                        result = Some((number, se));
                    }
                }
                InputEvent::Press(Button::Right) | InputEvent::KeyDown(Key::Escape)
                    if self.cancelable =>
                {
                    result = Some((-1, -1));
                }
                other => rest.push(other),
            }
            if result.is_some() {
                break;
            }
        }
        sys.input.events = rest;
        match result {
            Some((number, se)) => {
                if number >= 0 {
                    play_button_se(sys, se, "DECIDE", 1);
                }
                if let Some((target, _, _)) = self.hovered {
                    Self::set_visual(sys, target, 0);
                }
                machine.store = number;
                Ok(true)
            }
            None => Ok(false),
        }
    }

    fn name(&self) -> &'static str {
        "select_objbtn"
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::rc::Rc;

    use super::*;
    use crate::gameexe::Gameexe;
    use crate::object::{Object, ObjectData};
    use crate::system::SystemOptions;

    fn test_system() -> System {
        let exe = Gameexe::parse(
            "#BTNOBJ.SE.000.HIT = -1\n\
             #BTNOBJ.SE.000.PUSH = -1\n\
             #BTNOBJ.SE.000.DECIDE = -1\n",
        );
        System::new(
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
        )
    }

    #[test]
    fn polled_buttons_handles_parent_children_cancel_and_reset() {
        let mut sys = test_system();

        let mut enabled_child = Object::new(ObjectData::Rect(Rect::new(0, 0, 80, 30)));
        enabled_child.params.visible = true;
        enabled_child.params.x = 10;
        enabled_child.params.y = 20;
        enabled_child.params.button.is_button = 1;
        enabled_child.params.button.group = 3;
        enabled_child.params.button.number = 7;

        let mut disabled_child = Object::new(ObjectData::Rect(Rect::new(0, 0, 80, 30)));
        disabled_child.params.visible = true;
        disabled_child.params.x = 100;
        disabled_child.params.y = 20;
        disabled_child.params.button.is_button = 1;
        disabled_child.params.button.group = 3;
        disabled_child.params.button.number = 8;
        disabled_child.params.button.state = 1;

        let mut parent = Object::new(ObjectData::Parent(vec![
            Some(enabled_child),
            Some(disabled_child),
        ]));
        parent.params.visible = true;
        parent.params.x = 100;
        parent.params.y = 200;
        sys.gfx.fg[10] = Some(parent);

        let mut polled = PolledButtons::new(3);
        polled.cancel_mod = 2;
        assert_eq!(polled.take_decided(None), -2);

        // Disabled child (state == 1) is ignored.
        sys.input.mouse = (220, 230);
        polled.update(&mut sys);
        assert_eq!(polled.hovered(), -1);

        // Hover & click enabled child at (100+10..190, 200+20..250).
        sys.input.mouse = (130, 230);
        sys.input.push(InputEvent::Press(Button::Left));
        polled.update(&mut sys);
        assert_eq!(polled.hovered(), 7);
        assert_eq!(polled.pushed(None), 7);
        assert_eq!(polled.take_decided(None), -2);

        sys.input.push(InputEvent::Release(Button::Left));
        polled.update(&mut sys);
        assert_eq!(polled.take_decided(None), 7);
        assert_eq!(polled.take_decided(None), -2);

        // Reset keeps polling active; right-click on empty space cancels with -1.
        polled.reset(&mut sys);
        sys.input.mouse = (10, 10);
        sys.input.push(InputEvent::Press(Button::Right));
        polled.update(&mut sys);
        assert_eq!(polled.take_decided(None), -1);
    }

    #[test]
    fn polled_buttons_ignores_unpaired_and_cross_button_release() {
        let mut sys = test_system();
        for (slot, (x, num)) in [(10, (100, 1)), (11, (220, 2))] {
            let mut obj = Object::new(ObjectData::Rect(Rect::new(0, 0, 80, 30)));
            obj.params.visible = true;
            obj.params.x = x;
            obj.params.y = 200;
            obj.params.button.is_button = 1;
            obj.params.button.group = 0;
            obj.params.button.number = num;
            sys.gfx.fg[slot] = Some(obj);
        }

        let mut polled = PolledButtons::new(0);

        // Unpaired Release directly over button 1 must NOT decide it (e.g.
        // mouse-up arriving after a modal overlay closed on mouse-down).
        sys.input.mouse = (120, 210);
        sys.input.push(InputEvent::Release(Button::Left));
        polled.update(&mut sys);
        assert_eq!(polled.take_decided(None), -2);

        // Press outside any button, move onto button 1 on the next frame, then release: ignored.
        sys.input.mouse = (10, 10);
        sys.input.push(InputEvent::Press(Button::Left));
        polled.update(&mut sys);
        sys.input.end_frame();
        sys.input.mouse = (120, 210);
        sys.input.push(InputEvent::Release(Button::Left));
        polled.update(&mut sys);
        assert_eq!(polled.take_decided(None), -2);

        // Press on button 1, drag to button 2, release on button 2: ignored.
        sys.input.mouse = (120, 210);
        sys.input.push(InputEvent::Press(Button::Left));
        polled.update(&mut sys);
        assert_eq!(polled.pushed(None), 1);
        sys.input.mouse = (240, 210);
        sys.input.push(InputEvent::Release(Button::Left));
        polled.update(&mut sys);
        assert_eq!(polled.take_decided(None), -2);

        // Press on button 1, cleared by modal overlay, then release: ignored.
        sys.input.mouse = (120, 210);
        sys.input.push(InputEvent::Press(Button::Left));
        polled.update(&mut sys);
        polled.clear_pushed();
        sys.input.push(InputEvent::Release(Button::Left));
        polled.update(&mut sys);
        assert_eq!(polled.take_decided(None), -2);

        // Same-frame paired Press + Release on button 1 decides button 1.
        sys.input.mouse = (120, 210);
        sys.input.push(InputEvent::Press(Button::Left));
        sys.input.push(InputEvent::Release(Button::Left));
        polled.update(&mut sys);
        assert_eq!(polled.take_decided(None), 1);
    }

    #[test]
    fn selection_ignores_unpaired_release_and_requires_matching_press() {
        let mut sys = test_system();
        let mut selection = Selection {
            layout: Layout::Buttons(ButtonStyle::default()),
            items: vec![
                Item {
                    choice: Choice {
                        index: 0,
                        text: "A".into(),
                        enabled: true,
                        blank: false,
                        colour: None,
                    },
                    rect: Rect::new(10, 10, 100, 30),
                },
                Item {
                    choice: Choice {
                        index: 1,
                        text: "B".into(),
                        enabled: true,
                        blank: false,
                        colour: None,
                    },
                    rect: Rect::new(10, 50, 100, 30),
                },
            ],
            highlighted: None,
            pressed: None,
        };

        // Unpaired release over item 0 must not choose it.
        sys.input.mouse = (20, 20);
        sys.input.push(InputEvent::Release(Button::Left));
        assert_eq!(selection.step(&mut sys), Step::Continue);

        // Press on item 0, drag to item 1, release: must not choose item 1.
        sys.input.mouse = (20, 20);
        sys.input.push(InputEvent::Press(Button::Left));
        assert_eq!(selection.step(&mut sys), Step::Continue);
        sys.input.mouse = (20, 60);
        sys.input.push(InputEvent::Release(Button::Left));
        assert_eq!(selection.step(&mut sys), Step::Continue);

        // Paired press + release on item 1 chooses item 1.
        sys.input.mouse = (20, 60);
        sys.input.push(InputEvent::Press(Button::Left));
        sys.input.push(InputEvent::Release(Button::Left));
        assert_eq!(selection.step(&mut sys), Step::Chosen(1));
    }

    #[test]
    fn multiregion_selbtn_back_uses_active_region_size_and_clips_mask() {
        let exe = crate::gameexe::Gameexe::parse(
            "#SCREENSIZE_MOD=999\n#SCREENSIZE_X=400\n#SCREENSIZE_Y=300\n\
             #WINDOW_ATTR=0,0,0,200,0\n\
             #SELBTN.000.NAME=\"btn\"\n#SELBTN.000.BACK=\"btnb\"\n\
             #SELBTN.000.BASEPOS=0,0\n#SELBTN.000.REPPOS=0,60\n\
             #SELBTN.000.CENTERING=1,1\n#SELBTN.000.MOJISIZE=20\n\
             #SELBTN.000.MOJIPOSREP=0,15\n#SELBTN.000.MOJIPOSMOD=1\n\
             #SELBTN.000.NORMAL=0,0,0,255,0\n#SELBTN.000.SELECT=1,0,0,255,0\n",
        );
        let mut sys = System::new(
            std::rc::Rc::new(exe),
            std::path::PathBuf::new(),
            crate::system::SystemOptions {
                virtual_clock: true,
                audio: false,
                persist: false,
                save_dir: None,
                nls: crate::nls::Nls::Sjis,
                fonts: false,
            },
        );
        // Two-region 200x100 button & backing sheets (each region is 200x50).
        let regions = vec![
            crate::image::Region {
                x1: 0,
                y1: 0,
                x2: 199,
                y2: 49,
                origin_x: 0,
                origin_y: 0,
            },
            crate::image::Region {
                x1: 0,
                y1: 50,
                x2: 199,
                y2: 99,
                origin_x: 0,
                origin_y: 0,
            },
        ];
        let mut btn = crate::image::Image::new(200, 100);
        btn.regions = regions.clone();
        let mut btnb = crate::image::Image::new(200, 100);
        btnb.regions = regions;
        // Fill both regions of backing mask with alpha=255.
        for px in btnb.surface.rgba.chunks_exact_mut(4) {
            px[3] = 255;
        }
        sys.gfx.images.insert("btn".into(), std::rc::Rc::new(btn));
        sys.gfx.images.insert("btnb".into(), std::rc::Rc::new(btnb));

        let choices = vec![
            Choice {
                index: 0,
                text: "One".into(),
                enabled: true,
                blank: false,
                colour: None,
            },
            Choice {
                index: 1,
                text: "Two".into(),
                enabled: true,
                blank: false,
                colour: None,
            },
        ];
        let (style, items) = lay_out_buttons(&mut sys, 0, choices);
        assert_eq!(items.len(), 2);
        // Must use single-region height (50), not full spritesheet height (100).
        assert_eq!(items[0].rect.w, 200);
        assert_eq!(items[0].rect.h, 50);
        assert_eq!(items[1].rect.y - items[0].rect.y, 60);

        sys.selection = Some(Selection {
            layout: Layout::Buttons(style),
            items: items.clone(),
            highlighted: Some(0),
            pressed: None,
        });
        let mut frame = Surface::new(sys.gfx.width, sys.gfx.height);
        frame.fill(frame.rect(), [200, 200, 200, 255], 255);
        draw_buttons(&mut sys, &mut frame);

        // Interior of button 0 and button 1 must be darkened by backing mask.
        let sample_x = items[0].rect.x + 20;
        let p0 = frame.pixel(sample_x, items[0].rect.y + 25);
        let p1 = frame.pixel(sample_x, items[1].rect.y + 25);
        assert!(p0[0] < 150, "button 0 interior not darkened: p0={p0:?}");
        assert!(p1[0] < 150, "button 1 interior not darkened: p1={p1:?}");
        // Gap between button 0 and button 1 (5px below button 0) and area below
        // button 1 (phantom 3rd box region) must remain completely untouched.
        assert_eq!(frame.pixel(sample_x, items[0].rect.bottom() + 4)[0], 200);
        assert_eq!(frame.pixel(sample_x, items[1].rect.bottom() + 10)[0], 200);
    }
}
