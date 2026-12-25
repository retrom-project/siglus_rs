//! Frame-by-frame driver shared by the player and headless tools.

use std::path::{Path, PathBuf};
use std::rc::Rc;

use anyhow::{Context, Result};

use crate::archive::Archive;
use crate::gameexe::Gameexe;
use crate::input::InputEvent;
use crate::machine::{Frame, FrameKind, Machine};
use crate::nls::Nls;
use crate::surface::Surface;
use crate::system::{System, SystemOptions};
use crate::ui::Request;

#[derive(Debug, Clone)]
pub struct EngineOptions {
    pub root: PathBuf,
    /// Text encoding; `None` uses the one RLdev recorded, else Shift-JIS.
    pub nls: Option<Nls>,
    pub virtual_clock: bool,
    pub audio: bool,
    pub persist: bool,
    pub save_dir: Option<PathBuf>,
    pub fonts: bool,
    /// Start here instead of `#SEEN_START`.
    pub start_scene: Option<i32>,
}

impl EngineOptions {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            nls: None,
            virtual_clock: false,
            audio: true,
            persist: true,
            save_dir: None,
            fonts: true,
            start_scene: None,
        }
    }

    /// Deterministic, silent and without side effects on disk.
    pub fn headless(root: impl Into<PathBuf>) -> Self {
        Self {
            virtual_clock: true,
            audio: false,
            persist: false,
            ..Self::new(root)
        }
    }
}

/// A file in `dir` by case-insensitive name.
fn find_case_insensitive(dir: &Path, name: &str) -> Option<PathBuf> {
    let wanted = name.to_ascii_lowercase();
    game_fs::read_dir(dir)
        .ok()?
        .flatten()
        .find(|entry| entry.file_name().to_string_lossy().to_ascii_lowercase() == wanted)
        .map(|entry| entry.path())
}

/// Locates `Gameexe.ini` (or localized `Gameexe.gbk` / `Gameexe.chs` when
/// Shift-JIS is not forced) or a renamed root `*.ini` containing `#`-directives.
fn find_gameexe_ini(root: &Path, explicit_nls: Option<Nls>) -> Option<PathBuf> {
    let prefer_localized = explicit_nls != Some(Nls::Sjis);
    if prefer_localized {
        for localized in ["Gameexe.gbk", "Gameexe.chs"] {
            if let Some(found) = find_case_insensitive(root, localized) {
                return Some(found);
            }
        }
    }
    if let Some(exact) = find_case_insensitive(root, "Gameexe.ini") {
        return Some(exact);
    }
    if !prefer_localized {
        for localized in ["Gameexe.gbk", "Gameexe.chs"] {
            if let Some(found) = find_case_insensitive(root, localized) {
                return Some(found);
            }
        }
    }
    let mut candidates: Vec<PathBuf> = game_fs::read_dir(root)
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                return false;
            };
            let lower = name.to_ascii_lowercase();
            lower.ends_with(".ini") && lower != "setup.ini" && lower != "save.ini"
        })
        .collect();
    candidates.sort();
    candidates.into_iter().find(|path| {
        let head = game_fs::read_head(path, 8192);
        if head.is_empty() {
            return false;
        }
        let directives = head
            .split(|&b| b == b'\n')
            .filter(|line| {
                let trimmed = line
                    .iter()
                    .copied()
                    .skip_while(|b| b.is_ascii_whitespace())
                    .collect::<Vec<_>>();
                trimmed.starts_with(b"#")
            })
            .count();
        directives >= 2
    })
}

/// Returns the `#FOLDNAME.TXT` folder directory when it exists under `root`.
fn configured_txt_dir(root: &Path, gameexe: &Gameexe) -> Option<PathBuf> {
    let entry = gameexe.get("FOLDNAME.TXT")?;
    let folder = entry.strs().first().copied().unwrap_or("");
    if folder.is_empty() {
        return None;
    }
    let dir = find_case_insensitive(root, folder)?;
    game_fs::is_dir(&dir).then_some(dir)
}

/// `SEEN.CHS` / `SEEN.TXT`: `#FOLDNAME.TXT` names its folder and file; the
/// game root is the usual fallback. When `explicit_nls` is not explicitly
/// Shift-JIS, `SEEN.CHS` (used by Simplified Chinese patches) is preferred
/// over `SEEN.TXT`.
fn find_archive(root: &Path, gameexe: &Gameexe, explicit_nls: Option<Nls>) -> Option<PathBuf> {
    let prefer_chs = explicit_nls != Some(Nls::Sjis);
    let mut dirs = Vec::new();
    let mut configured_file = None;
    if let Some(entry) = gameexe.get("FOLDNAME.TXT") {
        let strs = entry.strs();
        let folder = strs.first().copied().unwrap_or("");
        if let Some(file) = strs.get(1).copied().filter(|s| !s.is_empty()) {
            configured_file = Some(file.to_owned());
        }
        if !folder.is_empty()
            && let Some(dir) = find_case_insensitive(root, folder)
        {
            dirs.push(dir);
        }
    }
    dirs.push(root.to_path_buf());

    let mut candidates = Vec::new();
    for dir in &dirs {
        if prefer_chs {
            candidates.push((dir.clone(), "SEEN.CHS".to_owned()));
        }
        if let Some(file) = &configured_file {
            candidates.push((dir.clone(), file.clone()));
        }
        candidates.push((dir.clone(), "SEEN.TXT".to_owned()));
        if !prefer_chs {
            candidates.push((dir.clone(), "SEEN.CHS".to_owned()));
        }
    }
    candidates
        .into_iter()
        .find_map(|(dir, file)| find_case_insensitive(&dir, &file))
}

pub struct Engine {
    pub machine: Machine,
    /// The last frame shown (manual drawing mode repeats it).
    shown: Option<Surface>,
    /// Incremented whenever `shown` is newly composed.
    frame_generation: u64,
    /// Game files the script asked to open (`shell`, e.g. its manual);
    /// the host decides what to do with them.
    pub files_to_open: Vec<PathBuf>,
}

impl std::fmt::Debug for Engine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Engine")
            .field("machine", &self.machine)
            .finish()
    }
}

impl Engine {
    pub fn open(options: EngineOptions) -> Result<Self> {
        let root = options.root.clone();
        let ini = find_gameexe_ini(&root, options.nls)
            .with_context(|| format!("reallive: no Gameexe.ini in {}", root.display()))?;
        let is_gbk_ini = ini
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| {
                ext.eq_ignore_ascii_case("gbk") || ext.eq_ignore_ascii_case("chs")
            });
        let configured = options
            .nls
            .unwrap_or(if is_gbk_ini { Nls::Gbk } else { Nls::Sjis });
        let gameexe = Gameexe::open(&ini, configured)?;
        let seen = find_archive(&root, &gameexe, options.nls)
            .with_context(|| format!("reallive: no SEEN.TXT under {}", root.display()))?;
        let is_chs_archive = seen
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("chs"));
        let regname = gameexe.str("REGNAME").unwrap_or("").to_owned();
        let extra_loose_dirs: Vec<PathBuf> = configured_txt_dir(&root, &gameexe).into_iter().collect();
        let mut archive = Archive::open_with_loose_dirs(&seen, &extra_loose_dirs, &regname, configured)?;
        let nls = match options.nls {
            Some(nls) => nls,
            None => archive.probable_encoding().unwrap_or(if is_chs_archive || is_gbk_ini {
                Nls::Gbk
            } else {
                configured
            }),
        };
        let gameexe = if nls != configured {
            archive = Archive::open_with_loose_dirs(&seen, &extra_loose_dirs, &regname, nls)?;
            Gameexe::open(&ini, nls)?
        } else {
            gameexe
        };
        let gameexe = Rc::new(gameexe);
        let sys = System::new(
            gameexe.clone(),
            root,
            SystemOptions {
                virtual_clock: options.virtual_clock,
                audio: options.audio,
                persist: options.persist,
                save_dir: options.save_dir,
                nls,
                fonts: options.fonts,
            },
        );
        let mut machine = Machine::new(Rc::new(archive), gameexe, sys)?;
        if let Some(scene) = options.start_scene {
            machine.jump(scene, 0)?;
        }
        Ok(Self {
            machine,
            shown: None,
            frame_generation: 0,
            files_to_open: Vec::new(),
        })
    }

    pub fn input(&mut self, event: InputEvent) {
        self.machine.sys.input.push(event);
    }

    /// Advances one frame. `elapsed` is only used by the virtual clock.
    pub fn tick(&mut self, elapsed_ms: u64) {
        let machine = &mut self.machine;
        machine.sys.clock.advance(elapsed_ms);
        machine.sys.input.now = machine.sys.clock.now();
        if let Some((x1, y1, x2, y2)) = machine.sys.mouse_area {
            let (x, y) = machine.sys.input.mouse;
            let clamped = (x.clamp(x1, x2.max(x1)), y.clamp(y1, y2.max(y1)));
            if clamped != (x, y) {
                machine.sys.input.mouse = clamped;
                machine.sys.warp_cursor = Some(clamped);
            }
        }
        for request in std::mem::take(&mut machine.sys.ui.requests) {
            match request {
                Request::SyscomMenu => {
                    machine.sys.in_menu = true;
                    let menu = crate::ui::SyscomMenu::new(machine);
                    machine.push_long_op(Box::new(menu));
                }
                Request::SettingsDialog(index) => {
                    let dialog = crate::ui::SettingsDialog::new(machine, index);
                    machine.push_long_op(Box::new(dialog));
                }
                Request::OpenFile(path) => self.files_to_open.push(path),
            }
        }
        machine
            .sys
            .ui
            .handle_inputs(machine.sys.input.mouse, &mut machine.sys.input.events);
        if machine.sys.ui.overlay.is_none() && machine.sys.text.backlog_view.is_none() {
            if let Some(mut polled) = machine.sys.polled_buttons.take() {
                polled.update(&mut machine.sys);
                machine.sys.polled_buttons = Some(polled);
            }
        } else if let Some(polled) = machine.sys.polled_buttons.as_mut() {
            polled.clear_pushed();
        }
        self.call_interrupt();
        let machine = &mut self.machine;
        machine.run();
        let now = machine.sys.now();
        let sys = &mut machine.sys;
        sys.update_movie();
        crate::pcm_event::update_all(sys);
        sys.sound.update(&sys.resources, &sys.settings, now);
        sys.gfx.update(now);
        sys.input.end_frame();
    }

    /// `SetInterrupt`: the handler runs at the start of every frame and
    /// returns with `yield`.
    fn call_interrupt(&mut self) {
        let machine = &mut self.machine;
        let Some((scene, entrypoint)) = machine.interrupt else {
            return;
        };
        if machine.in_interrupt || machine.interrupt_suspended || machine.halted {
            return;
        }
        match machine.archive.scenario(scene) {
            Ok(scenario) => {
                let ip = scenario.entrypoint(entrypoint).unwrap_or(0);
                machine
                    .stack
                    .push(Frame::new(scenario, ip, FrameKind::Farcall));
                machine.in_interrupt = true;
            }
            Err(error) => {
                machine.report(format!("interrupt handler: {error:#}"));
                machine.interrupt = None;
            }
        }
    }

    pub fn render(&mut self) -> Surface {
        self.render_in_place();
        self.shown
            .as_ref()
            .cloned()
            .unwrap_or_else(|| Surface::new(0, 0))
    }

    /// Pre-allocates the internal frame buffer at the current screen size so
    /// [`Self::frame_rgba`] always has valid dimensions even before the first
    /// render, without consuming `refresh_requested`.
    pub fn alloc_frame_buffer(&mut self) {
        let (w, h) = (self.machine.sys.gfx.width, self.machine.sys.gfx.height);
        if self
            .shown
            .as_ref()
            .is_none_or(|s| s.width != w || s.height != h)
        {
            self.shown = Some(Surface::new(w, h));
        }
    }

    /// Composes into the internal frame buffer (reusing its allocation) and
    /// returns the current RGBA8 bytes without an extra full-frame copy.
    pub fn render_in_place(&mut self) -> &[u8] {
        let has_overlay = self.machine.sys.ui.overlay.is_some()
            || self.machine.sys.text.backlog_view.is_some()
            || self.machine.sys.movie.is_some();
        let gfx = &mut self.machine.sys.gfx;
        let manual = gfx.draw_mode == crate::graphics::DrawMode::Manual;
        let refresh = std::mem::take(&mut gfx.refresh_requested);
        if !manual
            || refresh
            || has_overlay
            || gfx.transition_frame.is_some()
            || self.frame_generation == 0
            || self.shown.is_none()
        {
            let mut buf = self.shown.take().unwrap_or_else(|| Surface::new(0, 0));
            crate::screen::compose_into(&mut self.machine.sys, &mut buf);
            self.shown = Some(buf);
            self.frame_generation = self.frame_generation.wrapping_add(1);
        }
        self.frame_rgba()
    }

    /// The last rendered RGBA8 frame buffer.
    pub fn frame_rgba(&self) -> &[u8] {
        self.shown.as_ref().map_or(&[], |frame| frame.rgba.as_slice())
    }

    /// Monotonic counter incremented each time a new frame is composed.
    pub fn frame_generation(&self) -> u64 {
        self.frame_generation
    }

    /// Writes the current RGBA8 frame into `rgba`, reusing its allocation and
    /// skipping redundant full-frame allocations/clones across frames.
    pub fn render_rgba_into(&mut self, rgba: &mut Vec<u8>) {
        let src = self.render_in_place();
        if rgba.len() != src.len() {
            rgba.resize(src.len(), 0);
        }
        rgba.copy_from_slice(src);
    }

    pub fn has_save_progress(&self) -> bool {
        crate::save::has_any_save(&self.machine)
    }

    pub fn persist(&mut self) {
        if self.has_save_progress() {
            let _ = crate::save::save_global(&self.machine);
        }
    }

    pub fn set_host_volume(&mut self, volume: f64) {
        self.machine.sys.sound.set_host_volume(volume);
    }

    pub fn set_host_paused(&mut self, paused: bool) {
        self.machine.sys.sound.set_host_paused(paused);
    }

    pub fn finished(&self) -> bool {
        self.machine.halted || self.machine.sys.quit_requested
    }

    /// Whether the game is waiting for the player (text or a choice).
    pub fn waiting_for_input(&self) -> bool {
        matches!(
            self.machine.current_long_op().map(|op| op.name()),
            Some(
                "pause"
                    | "select"
                    | "select_objbtn"
                    | "slot menu"
                    | "system menu"
                    | "name entry"
                    | "message box"
                    | "settings dialog"
            )
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bytecode::asm;
    use crate::input::Button;
    use crate::object::{Object, ObjectData};
    use crate::select::{ObjectButtonSelect, PolledButtons};
    use crate::surface::Rect;
    use crate::ui::MessageBox;

    fn test_engine() -> Engine {
        let dir = std::env::temp_dir().join(format!(
            "reallive-engine-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("Gameexe.ini"),
            "#SCREENSIZE_MOD = 999\n#SCREENSIZE_X = 1280\n#SCREENSIZE_Y = 720\n\
             #SEEN_START = 0\n#BTNOBJ.SE.000.HIT = -1\n#BTNOBJ.SE.000.PUSH = -1\n#BTNOBJ.SE.000.DECIDE = -1\n",
        )
        .unwrap();
        let seen0 = crate::scenario::build(&asm::marker(0), &[1_000_000], &[]);
        std::fs::write(dir.join("SEEN.TXT"), crate::archive::build(&[(0, seen0)])).unwrap();
        let mut opts = EngineOptions::headless(&dir);
        opts.fonts = false;
        let engine = Engine::open(opts).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        engine
    }

    #[test]
    fn modal_message_box_over_polled_button_closes_without_stealing_or_clickthrough() {
        let mut engine = test_engine();
        // Open MessageBox first so we can render its exact cancel row hit rect,
        // then place an active PolledButtons button directly underneath it.
        engine.machine.push_long_op(Box::new(MessageBox::new(
            "Exit".into(),
            "Quit game?".into(),
            true,
        )));
        engine.tick(16);
        let _ = engine.render();
        let cancel_rect = engine
            .machine
            .sys
            .ui
            .overlay
            .as_ref()
            .expect("overlay visible")
            .hit_rects
            .iter()
            .find(|(row, ..)| *row == 1)
            .copied()
            .expect("cancel row hit rect");
        let cx = cancel_rect.1 + 40;
        let cy = cancel_rect.2 + cancel_rect.4 / 2;

        // Place an active polled button directly beneath the cancel label.
        let mut bg_btn = Object::new(ObjectData::Rect(Rect::new(0, 0, 200, 80)));
        bg_btn.params.visible = true;
        bg_btn.params.x = cx - 40;
        bg_btn.params.y = cy - 40;
        bg_btn.params.button.is_button = 1;
        bg_btn.params.button.group = 0;
        bg_btn.params.button.number = 1;
        engine.machine.sys.gfx.fg[5] = Some(bg_btn);
        engine.machine.sys.polled_buttons = Some(PolledButtons::new(0));

        // Split-frame click (move + down + 100ms hold + up) directly on Cancel label.
        engine.machine.sys.input.mouse = (cx, cy);
        engine.tick(16);
        engine.input(InputEvent::Press(Button::Left));
        engine.tick(16);
        // PolledButtons must not steal press while overlay is open.
        assert_eq!(
            engine.machine.sys.polled_buttons.as_ref().unwrap().pushed(None),
            -1
        );
        assert!(engine.machine.sys.ui.overlay.is_some());

        // Hold for ~100ms, then release.
        for _ in 0..5 {
            engine.tick(16);
        }
        engine.input(InputEvent::Release(Button::Left));
        engine.tick(16);

        // Dialog closed with Cancel (store == 1), and underlying polled button was NOT decided.
        assert!(engine.machine.sys.ui.overlay.is_none());
        assert_eq!(engine.machine.store, 1);
        assert_eq!(
            engine
                .machine
                .sys
                .polled_buttons
                .as_mut()
                .unwrap()
                .take_decided(None),
            -2
        );

        // Subsequent frame with no new click also stays idle (no leaked click-through).
        engine.tick(16);
        assert_eq!(
            engine
                .machine
                .sys
                .polled_buttons
                .as_mut()
                .unwrap()
                .take_decided(None),
            -2
        );

        // Now verify right-click cancel followed by delayed left/right release
        // also cannot click through to PolledButtons or ObjectButtonSelect.
        engine.machine.halted = false;
        engine.machine.store = -99;
        engine.machine.push_long_op(Box::new(MessageBox::new(
            "Exit".into(),
            "Quit game?".into(),
            true,
        )));
        engine.tick(16);
        let _ = engine.render();
        engine.input(InputEvent::Press(Button::Right));
        engine.tick(16);
        assert!(engine.machine.sys.ui.overlay.is_none());
        assert_eq!(engine.machine.store, 1);
        engine.input(InputEvent::Release(Button::Right));
        engine.input(InputEvent::Release(Button::Left));
        engine.tick(16);
        assert_eq!(
            engine
                .machine
                .sys
                .polled_buttons
                .as_mut()
                .unwrap()
                .take_decided(None),
            -2
        );

        // Verify ObjectButtonSelect also rejects unpaired Release(Left) on button 1.
        engine.machine.halted = false;
        engine.machine.sys.polled_buttons = None;
        engine.machine.store = -99;
        engine
            .machine
            .push_long_op(Box::new(ObjectButtonSelect::new(0, true)));
        engine.tick(16);
        engine.input(InputEvent::Release(Button::Left));
        engine.tick(16);
        assert_eq!(engine.machine.store, -99);
        assert!(engine.waiting_for_input());
        // Paired Press + Release decides button 1.
        engine.input(InputEvent::Press(Button::Left));
        engine.tick(16);
        engine.input(InputEvent::Release(Button::Left));
        engine.tick(16);
        assert_eq!(engine.machine.store, 1);
    }

    #[test]
    fn multi_message_outputs_to_multiple_windows_and_respects_hide_without_changing_active() {
        use crate::bytecode::{Opcode, asm, select_effect};
        use crate::expr::encode::{int, quoted};

        let dir = std::env::temp_dir().join(format!(
            "reallive-multimsg-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("Gameexe.ini"),
            "#SCREENSIZE_MOD=0\n#WINDOW.000.MOJI_SIZE=20\n#WINDOW.000.MOJI_CNT=20,4\n#WINDOW.001.MOJI_SIZE=20\n#WINDOW.001.MOJI_CNT=20,4\n",
        )
        .unwrap();

        let mut code = asm::marker(0);
        // 1) MULTI_MESSAGE without window list: both lines target active window 0
        //    with a line break between them.
        code.extend(asm::command(Opcode::new(0, 3, 112, 0), 2, &[]));
        code.push(b'{');
        code.extend(asm::line(1));
        code.extend(quoted(b"Alpha"));
        code.extend(asm::line(2));
        code.extend(quoted(b"Beta"));
        code.extend(asm::line(3));
        code.push(b'}');
        // 2) MULTI_MESSAGE with explicit (0, 1) window list and a hidden option.
        code.extend(asm::command(Opcode::new(0, 3, 112, 0), 2, &[]));
        code.push(b'(');
        code.extend(int(0));
        code.push(b',');
        code.extend(int(1));
        code.push(b')');
        code.push(b'{');
        code.extend(asm::line(4));
        code.push(b'(');
        code.push(b'(');
        code.extend(int(1));
        code.push(b')');
        code.push(select_effect::HIDE);
        code.push(b')');
        code.extend(quoted(b"SkipMe"));
        code.extend(asm::line(5));
        code.extend(quoted(b"W0"));
        code.extend(asm::line(6));
        code.extend(quoted(b"W1"));
        code.extend(asm::line(7));
        code.push(b'}');
        // Trailing marker so the final MultiMessageOp executes before scene EOF.
        code.extend(asm::line(8));

        let seen0 = crate::scenario::build(&code, &[1_000_000], &[]);
        std::fs::write(dir.join("SEEN.TXT"), crate::archive::build(&[(0, seen0)])).unwrap();

        let mut opts = EngineOptions::headless(&dir);
        opts.fonts = false;
        let mut engine = Engine::open(opts).unwrap();
        let _ = std::fs::remove_dir_all(&dir);

        engine.machine.sys.settings.message_no_wait = true;
        engine.machine.sys.text.active = 0;
        for _ in 0..8 {
            engine.tick(16);
        }

        assert_eq!(engine.machine.sys.text.active, 0);
        assert_eq!(
            engine.machine.sys.text.log,
            vec!["Alpha", "Beta", "W0", "W1"]
        );
        let win0: String = engine.machine.sys.text.states[0]
            .chars
            .iter()
            .map(|c| c.c)
            .collect();
        let win1: String = engine.machine.sys.text.states[1]
            .chars
            .iter()
            .map(|c| c.c)
            .collect();
        assert_eq!(win0, "AlphaBetaW0");
        assert_eq!(win1, "W1");
        // Alpha and Beta were placed on distinct lines in window 0.
        assert!(engine.machine.sys.text.states[0].chars[5].y > engine.machine.sys.text.states[0].chars[0].y);
    }

    #[test]
    fn input_polling_loop_yields_frame_without_spinning_and_reacts_immediately_to_click() {
        use crate::bytecode::{Opcode, asm};
        use crate::expr::encode::{binary, int, int_a};
        use crate::expr::op;

        let dir = std::env::temp_dir().join(format!(
            "reallive-poll-yield-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("Gameexe.ini"), "#SCREENSIZE_MOD=0\n").unwrap();

        // @loop (byte offset 0):
        //   intA[0] = intA[0] + 1
        //   GetCursorPos(intA[1], intA[2], intA[3], intA[4])
        //   goto_unless (intA[3] != 0) @loop   // jumps to @loop while intA[3] == 0
        //   intA[5] = 42
        let mut code = Vec::new();
        code.extend(binary(
            &int_a(0),
            op::ASSIGN,
            &binary(&int_a(0), op::ADD, &int(1)),
        ));
        code.extend(asm::command(
            Opcode::new(1, 4, 133, 0),
            4,
            &[int_a(1), int_a(2), int_a(3), int_a(4)],
        ));
        // 0:1:2 = goto_unless(cond) <target:i32>
        code.extend(asm::command(
            Opcode::new(0, 1, 2, 0),
            0,
            &[binary(&int_a(3), op::NE, &int(0))],
        ));
        code.extend_from_slice(&0i32.to_le_bytes());
        code.extend(binary(&int_a(5), op::ASSIGN, &int(42)));

        let seen0 = crate::scenario::build(&code, &[1_000_000], &[]);
        std::fs::write(dir.join("SEEN.TXT"), crate::archive::build(&[(0, seen0)])).unwrap();

        let mut opts = EngineOptions::headless(&dir);
        opts.fonts = false;
        let mut engine = Engine::open(opts).unwrap();
        let _ = std::fs::remove_dir_all(&dir);

        // Idle frame: must yield after at most 2 iterations instead of spinning 200,000 steps.
        engine.tick(16);
        assert!(engine.machine.yield_frame);
        let iters = engine.machine.memory.local.ints[0][0];
        assert!(
            iters <= 3,
            "polling loop spun {iters} iterations in one frame"
        );
        assert_eq!(engine.machine.memory.local.ints[0][5], 0);

        // Click arrives: loop exits on the very same frame with zero extra frame latency.
        engine.input(InputEvent::Press(Button::Left));
        engine.tick(16);
        assert_eq!(engine.machine.memory.local.ints[0][5], 42);
    }

    #[test]
    fn ctrl_fast_forward_yields_per_page_and_wait_without_skipping_everything_in_one_frame() {
        use crate::bytecode::{Opcode, asm};
        use crate::expr::encode::{int, quoted};
        use crate::input::Key;

        let dir = std::env::temp_dir().join(format!(
            "reallive-ctrl-yield-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("Gameexe.ini"), "#SCREENSIZE_MOD=0\n").unwrap();

        let mut code = asm::marker(0);
        // Page 1 + pause
        code.extend(quoted(b"PageOne"));
        code.extend(asm::command(Opcode::new(0, 3, 17, 0), 0, &[])); // pause
        // Wait 5000ms
        code.extend(asm::command(
            Opcode::new(1, 4, 100, 0),
            1,
            &[int(5000)],
        ));
        // Page 2 + pause
        code.extend(quoted(b"PageTwo"));
        code.extend(asm::command(Opcode::new(0, 3, 17, 0), 0, &[])); // pause
        // Page 3 + pause
        code.extend(quoted(b"PageThree"));
        code.extend(asm::command(Opcode::new(0, 3, 17, 0), 0, &[])); // pause
        code.extend(asm::line(1));

        let seen0 = crate::scenario::build(&code, &[1_000_000], &[]);
        std::fs::write(dir.join("SEEN.TXT"), crate::archive::build(&[(0, seen0)])).unwrap();

        let mut opts = EngineOptions::headless(&dir);
        opts.fonts = false;
        let mut engine = Engine::open(opts).unwrap();
        let _ = std::fs::remove_dir_all(&dir);

        // Hold Ctrl from the start.
        engine.input(InputEvent::KeyDown(Key::Ctrl));

        // Frame 1: draws PageOne and yields at its PauseOp with PageOne still visible.
        engine.tick(16);
        assert_eq!(engine.machine.sys.text.log, vec!["PageOne"]);
        assert_eq!(
            engine.machine.current_long_op().map(|op| op.name()),
            Some("pause")
        );
        let win_text: String = engine.machine.sys.text.states[0]
            .chars
            .iter()
            .map(|c| c.c)
            .collect();
        assert_eq!(win_text, "PageOne");

        // Frame 2: finishes PageOne's pause, skips the 5000ms wait and yields before PageTwo.
        engine.tick(16);
        assert!(engine.machine.yield_frame);
        assert_eq!(engine.machine.sys.text.log, vec!["PageOne"]);

        // Frame 3: draws PageTwo and yields at PageTwo's pause.
        engine.tick(16);
        assert_eq!(engine.machine.sys.text.log, vec!["PageOne", "PageTwo"]);
        assert_eq!(
            engine.machine.current_long_op().map(|op| op.name()),
            Some("pause")
        );

        // Frame 4: advances to PageThree and yields at PageThree's pause.
        engine.tick(16);
        assert_eq!(
            engine.machine.sys.text.log,
            vec!["PageOne", "PageTwo", "PageThree"]
        );

        // Releasing Ctrl stops fast-forward cleanly.
        engine.input(InputEvent::KeyUp(Key::Ctrl));
        engine.tick(16);
        assert!(!engine.machine.halted);
        assert_eq!(
            engine.machine.current_long_op().map(|op| op.name()),
            Some("pause")
        );
    }

    #[test]
    fn ctrl_fast_forward_does_not_skip_indefinite_click_wait_or_spin_ctrl_poll() {
        use crate::bytecode::{Opcode, asm};
        use crate::expr::encode::{binary, int, int_a};
        use crate::expr::op;
        use crate::input::Key;

        let dir = std::env::temp_dir().join(format!(
            "reallive-ctrl-clickwait-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("Gameexe.ini"), "#SCREENSIZE_MOD=0\n").unwrap();

        // 1) GetClick(intA[0], intA[1]) in a retry loop while store == 0.
        // 2) Then poll CtrlPressed() in a loop while Ctrl is held.
        let mut code = Vec::new();
        // @click_loop (offset 0):
        //   intA[2] = intA[2] + 1
        //   GetClick(intA[0], intA[1])
        //   goto_unless (store != 0) @click_loop
        code.extend(binary(
            &int_a(2),
            op::ASSIGN,
            &binary(&int_a(2), op::ADD, &int(1)),
        ));
        code.extend(asm::command(
            Opcode::new(1, 4, 131, 0),
            2,
            &[int_a(0), int_a(1)],
        ));
        code.extend(asm::command(
            Opcode::new(0, 1, 2, 0),
            0,
            &[binary(&[b'$', 0xc8], op::NE, &int(0))],
        ));
        code.extend_from_slice(&0i32.to_le_bytes());

        // @ctrl_loop:
        //   intA[3] = intA[3] + 1
        //   CtrlPressed()
        //   goto_unless (store == 0) @ctrl_loop
        //   intA[4] = 99
        let ctrl_loop_offset = code.len() as i32;
        code.extend(binary(
            &int_a(3),
            op::ASSIGN,
            &binary(&int_a(3), op::ADD, &int(1)),
        ));
        code.extend(asm::command(Opcode::new(1, 4, 353, 0), 0, &[]));
        code.extend(asm::command(
            Opcode::new(0, 1, 2, 0),
            0,
            &[binary(&[b'$', 0xc8], op::EQ, &int(0))],
        ));
        code.extend_from_slice(&ctrl_loop_offset.to_le_bytes());
        code.extend(binary(&int_a(4), op::ASSIGN, &int(99)));

        let seen0 = crate::scenario::build(&code, &[1_000_000], &[]);
        std::fs::write(dir.join("SEEN.TXT"), crate::archive::build(&[(0, seen0)])).unwrap();

        let mut opts = EngineOptions::headless(&dir);
        opts.fonts = false;
        let mut engine = Engine::open(opts).unwrap();
        let _ = std::fs::remove_dir_all(&dir);

        // Hold Ctrl across several ticks: GetClick must stay blocked and not spin.
        engine.input(InputEvent::KeyDown(Key::Ctrl));
        for _ in 0..4 {
            engine.tick(16);
        }
        assert_eq!(engine.machine.memory.local.ints[0][2], 1);
        assert_eq!(
            engine.machine.current_long_op().map(|op| op.name()),
            Some("wait")
        );

        // A real click satisfies GetClick and enters @ctrl_loop, where CtrlPressed
        // polls must yield cleanly instead of burning the instruction budget.
        engine.machine.sys.input.mouse = (120, 240);
        engine.input(InputEvent::Press(Button::Left));
        engine.tick(16);
        assert_eq!(engine.machine.memory.local.ints[0][0], 120);
        assert_eq!(engine.machine.memory.local.ints[0][1], 240);
        assert!(engine.machine.yield_frame);
        let ctrl_iters = engine.machine.memory.local.ints[0][3];
        assert!(
            ctrl_iters <= 3,
            "CtrlPressed polling loop spun {ctrl_iters} iterations in one frame"
        );
        assert_eq!(engine.machine.memory.local.ints[0][4], 0);

        // Releasing Ctrl exits @ctrl_loop cleanly on the next frame.
        engine.input(InputEvent::KeyUp(Key::Ctrl));
        engine.tick(16);
        assert_eq!(engine.machine.memory.local.ints[0][4], 99);
    }
}
