//! Selections (module 0:2).

use anyhow::Result;

use crate::bytecode::{Command, CommandKind};
use crate::machine::{Machine, Next, SavepointKind};
use crate::select::{self, ObjectButtonSelect};

fn savepoint(machine: &mut Machine) {
    if machine.should_set_savepoint(SavepointKind::Selcom) {
        machine.mark_savepoint();
    }
}

/// The special-case select elements (`select_w`, `select`, `select_s`).
pub fn select(machine: &mut Machine, command: &Command) -> Result<Next> {
    let CommandKind::Select(element) = &command.kind else {
        return machine.unimplemented(command);
    };
    savepoint(machine);
    match command.op.opcode {
        0 => select::window_select(machine, element, true)?,
        1 => select::window_select(machine, element, false)?,
        2 | 3 => select::button_select(machine, element)?,
        _ => {
            // `select_??` (10): treat as a plain window selection.
            machine.note_unimplemented(format!("select variant {}", command.op));
            select::window_select(machine, element, false)?;
        }
    }
    Ok(Next::Advance)
}

pub fn dispatch(machine: &mut Machine, command: &Command) -> Result<Next> {
    if matches!(command.kind, CommandKind::Select(_)) {
        return select(machine, command);
    }
    match command.op.opcode {
        4 | 14 => {
            savepoint(machine);
            let group = machine.int_param_or(command, 0, 0)?;
            let op = ObjectButtonSelect::new(group, command.op.opcode == 14);
            machine.push_long_op(Box::new(op));
        }
        // select_btnobjinit(group) / select_btnobjinit()
        20 => {
            if command.params.first().is_some() {
                let group = machine.int_param(command, 0)?;
                if let Some(mut polled) = machine.sys.polled_buttons.take() {
                    if polled.group == group {
                        polled.reset(&mut machine.sys);
                        machine.sys.polled_buttons = Some(polled);
                    } else {
                        polled.finish(&mut machine.sys);
                    }
                }
            } else if let Some(mut polled) = machine.sys.polled_buttons.take() {
                polled.finish(&mut machine.sys);
            }
        }
        // select_btnobjinitall / select_btnobjend
        21 | 23 => {
            if let Some(mut polled) = machine.sys.polled_buttons.take() {
                polled.finish(&mut machine.sys);
            }
        }
        // select_btnobjstart(group[, cancel_mod]) / _with_right_click(group[, cancel_mod])
        // Scripts commonly call this on every iteration of a polling loop, so
        // keep any pending hover/push/decide state when the same group is active.
        22 | 122 => {
            let group = machine.int_param_or(command, 0, 0)?;
            let cancel_mod = machine.int_param_or(command, 1, -1)?;
            let right_click = command.op.opcode == 122;
            let mut polled = match machine.sys.polled_buttons.take() {
                Some(existing) if existing.group == group => existing,
                Some(mut existing) => {
                    existing.finish(&mut machine.sys);
                    crate::select::PolledButtons::new(group)
                }
                None => crate::select::PolledButtons::new(group),
            };
            polled.right_click = right_click;
            polled.cancel_mod = cancel_mod;
            if machine.sys.ui.overlay.is_none() && machine.sys.text.backlog_view.is_none() {
                polled.update(&mut machine.sys);
            } else {
                polled.clear_pushed();
            }
            machine.sys.polled_buttons = Some(polled);
        }
        // select_btnobjnow_hit / select_btnobjnow_decide
        30 => {
            machine.store = machine
                .sys
                .polled_buttons
                .as_ref()
                .map_or(-1, |p| p.hovered());
            machine.note_frame_poll(0x2000 | i32::from(command.op.opcode));
        }
        // select_btnobjnow_push (_left, _right) / _decide (_left, _right)
        31 | 33 | 35 => {
            let right = [None, Some(false), Some(true)][usize::from((command.op.opcode - 31) / 2)];
            machine.store = machine
                .sys
                .polled_buttons
                .as_ref()
                .map_or(-1, |p| p.pushed(right));
            machine.note_frame_poll(0x2000 | i32::from(command.op.opcode));
        }
        32 | 34 | 36 => {
            let right = [None, Some(false), Some(true)][usize::from((command.op.opcode - 32) / 2)];
            machine.store = machine
                .sys
                .polled_buttons
                .as_mut()
                .map_or(-2, |p| p.take_decided(right));
            machine.note_frame_poll(0x2000 | i32::from(command.op.opcode));
        }
        _ => return machine.unimplemented(command),
    }
    Ok(Next::Advance)
}
