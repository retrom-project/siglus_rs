//! Movie playback (1:26).

use anyhow::{Context, Result};

use crate::bytecode::Command;
use crate::machine::{LongOp, Machine, Next};
use crate::movie::Movie;
use crate::resource::Kind;
use crate::surface::Rect;

/// `movWait` and the blocking variants.
#[derive(Debug)]
struct MovieWait {
    cancellable: bool,
}

impl LongOp for MovieWait {
    fn step(&mut self, machine: &mut Machine) -> Result<bool> {
        let sys = &mut machine.sys;
        if sys.movie.is_none() {
            return Ok(true);
        }
        if self.cancellable && sys.input.take_click().is_some() {
            sys.stop_movie();
            return Ok(true);
        }
        Ok(false)
    }

    fn name(&self) -> &'static str {
        "movie"
    }
}

fn parse_movie_dest(values: &[i32]) -> Option<Rect> {
    if values.len() < 4 {
        return None;
    }
    let [x1, y1, x2, y2] = [values[0], values[1], values[2], values[3]];
    if [x1, y1, x2, y2].iter().all(|&v| v == 0) || [x1, y1, x2, y2].iter().all(|&v| v < 0) {
        return None;
    }
    if x2 < 0 || y2 < 0 {
        return None;
    }
    let rect = Rect::from_corners(x1, y1, x2, y2);
    (rect.w > 1 && rect.h > 1).then_some(rect)
}

pub fn dispatch(machine: &mut Machine, command: &Command) -> Result<Next> {
    let opcode = command.op.opcode;
    match opcode {
        // movPlay, movPlayEx, movLoop, movPlayExC
        0..=2 | 20 => {
            let name = machine.str_param(command, 0)?;
            let values = machine.int_params_from(command, 1)?;
            let dest = parse_movie_dest(&values);
            let path = machine
                .sys
                .resources
                .find(Kind::Movie, &name)
                .with_context(|| format!("reallive: movie {name:?} not found"))?;
            let now = machine.sys.now();
            machine.sys.stop_movie();
            machine.sys.movie = Some(Movie::open(path, dest, opcode == 2, now));
            if opcode == 1 || opcode == 20 {
                machine.push_long_op(Box::new(MovieWait {
                    cancellable: opcode == 20,
                }));
            }
        }
        3 => machine.push_long_op(Box::new(MovieWait { cancellable: false })),
        // MOVWAITKEY: wait for the movie; a click ends it.
        21 => machine.push_long_op(Box::new(MovieWait { cancellable: true })),
        // SET_WMP_VOL / SET_WMP_STOP_MOD: settings of the Windows Media
        // player the original used for some formats; remembered only.
        1000 | 1001 => {
            let value = machine.int_param(command, 0)?;
            machine
                .sys
                .remembered
                .insert(26000 + command.op.opcode, value);
        }
        4 => machine.store = i32::from(machine.sys.movie.is_some()),
        5 => machine.sys.stop_movie(),
        _ => return machine.unimplemented(command),
    }
    Ok(Next::Advance)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn movie_dest_treats_negative_and_zero_sentinels_as_fullscreen() {
        assert_eq!(parse_movie_dest(&[]), None);
        assert_eq!(parse_movie_dest(&[0, 0, 0, 0]), None);
        assert_eq!(parse_movie_dest(&[-1, -1, -1, -1]), None);
        assert_eq!(parse_movie_dest(&[100, 100, 100, 100]), None);
        assert_eq!(
            parse_movie_dest(&[0, 0, 1279, 719]),
            Some(Rect::new(0, 0, 1280, 720))
        );
        assert_eq!(
            parse_movie_dest(&[100, 50, 739, 529]),
            Some(Rect::new(100, 50, 640, 480))
        );
    }
}
