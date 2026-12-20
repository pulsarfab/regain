//! A simulated Sky-Watcher motor controller (an EQ6-R Pro's gearing),
//! answering at the level of the protocol: encoders, goto and tracking
//! motion, and the controller's refusals.
//!
//! It keeps apart where each axis is and what its count says, which differ
//! after a power cut away from home or a move by hand. With
//! [`Simulation::features`] set it has an EQ8's home sensors, at the true
//! home, and auxiliary encoders, which follow the axis itself.
use crate::protocol::{
    INQUIRE_FEATURES, Motor, READ_INDEX, RESET_INDEX, ZERO, check, hex24, parse24,
};
use anyhow::{Result, bail};
use std::sync::{Arc, Mutex};
use std::time::Instant;

#[derive(Debug, Clone)]
struct Axis {
    position: f64,
    running: bool,
    tracking_mode: bool,
    reverse: bool,
    period: u32,
    increment: u32,
    remaining: f64,
}

pub struct Simulation {
    /// The `e` reply: firmware bytes and the mount code.
    pub version: String,
    pub cpr: u32,
    pub timer: u32,
    /// Goto speed in degrees per second.
    pub goto_speed: f64,
    /// The feature nibble `q` reports: 4 home sensors, 1 auxiliary
    /// encoders. Zero, as on an EQ6-R, refuses `q`, `W` and `d`.
    pub features: u8,
    /// Auxiliary encoder ticks per motor step.
    pub aux_ratio: f64,
    axes: [Axis; 2],
    /// Where each axis is, less its count, in steps.
    offset: [f64; 2],
    /// The count at which each home sensor tripped since its reset.
    tripped: [Option<u32>; 2],
    initialized: bool,
    last: Instant,
}

/// A controller at the power-on position, slewing at 30°/s.
pub fn new() -> Simulation {
    let axis = Axis {
        position: f64::from(ZERO),
        running: false,
        tracking_mode: false,
        reverse: false,
        period: 0,
        increment: 0,
        remaining: 0.0,
    };
    Simulation {
        version: "032423".into(),
        cpr: 9_024_000,
        timer: 64_935,
        goto_speed: 30.0,
        features: 0,
        aux_ratio: 0.25,
        axes: [axis.clone(), axis],
        offset: [0.0; 2],
        tripped: [None; 2],
        initialized: false,
        last: Instant::now(),
    }
}

impl Simulation {
    /// Loses power and comes back: the axes stop, both counts start again
    /// at the power-on value wherever the mount stands, and the
    /// controller waits to be initialized.
    pub fn power_cycle(&mut self) {
        for (a, offset) in self.axes.iter_mut().zip(&mut self.offset) {
            *offset += a.position - f64::from(ZERO);
            a.position = f64::from(ZERO);
            a.running = false;
            a.tracking_mode = false;
            a.remaining = 0.0;
        }
        self.tripped = [None; 2];
        self.initialized = false;
    }

    /// Turns an axis by hand with its clutch open: the axis moves, its
    /// count does not.
    pub fn move_by_hand(&mut self, axis: u8, degrees: f64) {
        self.offset[usize::from(axis - 1)] += degrees * f64::from(self.cpr) / 360.0;
    }

    /// How far an axis is from its true home, in degrees.
    pub fn from_home(&self, axis: u8) -> f64 {
        let i = usize::from(axis - 1);
        (self.axes[i].position + self.offset[i] - f64::from(ZERO)) * 360.0 / f64::from(self.cpr)
    }

    fn update(&mut self, now: Instant) {
        let dt = now.saturating_duration_since(self.last).as_secs_f64();
        self.last = now;
        let goto = self.goto_speed * f64::from(self.cpr) / 360.0;
        let timer = f64::from(self.timer);
        let home = f64::from(ZERO);
        for (i, a) in self.axes.iter_mut().enumerate() {
            if !a.running {
                continue;
            }
            let before = a.position;
            let sign = if a.reverse { -1.0 } else { 1.0 };
            if a.tracking_mode {
                if a.period > 0 {
                    a.position += sign * dt * timer / f64::from(a.period);
                }
            } else {
                let step = goto * dt;
                if a.remaining <= step {
                    a.position += sign * a.remaining;
                    a.remaining = 0.0;
                    a.running = false;
                } else {
                    a.position += sign * step;
                    a.remaining -= step;
                }
            }
            // the sensor trips where the axis passes its true home
            let (from, to) = (before + self.offset[i], a.position + self.offset[i]);
            if self.features & 4 != 0
                && self.tripped[i].is_none()
                && from != to
                && (from - home) * (to - home) <= 0.0
            {
                self.tripped[i] = Some((home - self.offset[i]).round() as u32);
            }
        }
    }

    /// The `q`, `W` and `d` commands of controllers with features.
    fn feature(&mut self, command: char, i: usize, data: &str) -> Result<String> {
        let refused = || bail!("The motor controller refused the command: unknown command (!0)");
        if self.features == 0 {
            return refused();
        }
        let physical = self.axes[i].position + self.offset[i];
        Ok(match command {
            'q' => match parse24(data) {
                Ok(INQUIRE_FEATURES) => format!("0{:X}0000", self.features),
                Ok(READ_INDEX) => match self.tripped[i] {
                    Some(count) => hex24(count),
                    None if physical < f64::from(ZERO) => hex24(0),
                    None => hex24(0xFF_FFFF),
                },
                _ => return refused(),
            },
            'W' => {
                if parse24(data).ok() == Some(RESET_INDEX) {
                    self.tripped[i] = None;
                }
                String::new()
            }
            'd' if self.features & 1 != 0 => {
                let ticks = (physical * self.aux_ratio + 1234.0).round();
                hex24(ticks.rem_euclid(16_777_216.0) as u32)
            }
            _ => return refused(),
        })
    }
}

/// One simulated controller for drivers that connect to it in turn, as a
/// real controller outlives a crashed driver.
#[derive(Clone)]
pub struct Shared(pub Arc<Mutex<Simulation>>);

impl Motor for Shared {
    fn talk(&mut self, command: char, axis: u8, data: &str) -> Result<String> {
        self.0.lock().unwrap().talk(command, axis, data)
    }
}

impl Motor for Simulation {
    fn talk(&mut self, command: char, axis: u8, data: &str) -> Result<String> {
        check(command, axis, data)?;
        self.update(Instant::now());
        if axis == 3 {
            bail!("The motor controller refused the command: unknown command (!0)");
        }
        let i = usize::from(axis - 1);
        if matches!(command, 'q' | 'W' | 'd') {
            return self.feature(command, i, data);
        }
        let offset = &mut self.offset[i];
        let refuse = |code: &str| -> Result<String> {
            bail!(
                "The motor controller refused the command: {} (!{code})",
                crate::protocol::error_text(code)
            )
        };
        let a = &mut self.axes[usize::from(axis - 1)];
        Ok(match command {
            'e' => self.version.clone(),
            'a' => hex24(self.cpr),
            'b' => hex24(self.timer),
            'F' => {
                self.initialized = true;
                String::new()
            }
            'j' => hex24(a.position.round().clamp(0.0, 16_777_215.0) as u32),
            'f' => format!(
                "{:X}{:X}{:X}",
                u8::from(a.tracking_mode) | u8::from(a.reverse) << 1,
                u8::from(a.running),
                u8::from(self.initialized)
            ),
            'K' | 'L' => {
                a.running = false;
                a.remaining = 0.0;
                String::new()
            }
            _ if !self.initialized => return refuse("4"),
            'G' => {
                if a.running {
                    return refuse("2");
                }
                let b = data.as_bytes();
                if b.len() != 2 || !(b'0'..=b'3').contains(&b[0]) || !b"01".contains(&b[1]) {
                    return refuse("3");
                }
                a.tracking_mode = b[0] == b'1' || b[0] == b'3';
                a.reverse = b[1] == b'1';
                String::new()
            }
            'H' => {
                if a.running {
                    return refuse("2");
                }
                a.increment = parse24(data)?;
                String::new()
            }
            'M' => {
                parse24(data)?;
                String::new()
            }
            'E' => {
                if a.running {
                    return refuse("2");
                }
                // a new count for the same place
                let count = f64::from(parse24(data)?);
                *offset += a.position - count;
                a.position = count;
                String::new()
            }
            'I' => {
                if a.running && !a.tracking_mode {
                    return refuse("2");
                }
                a.period = parse24(data)?;
                String::new()
            }
            'J' => {
                if a.tracking_mode {
                    a.running = a.period > 0;
                } else {
                    a.remaining = f64::from(a.increment);
                    a.running = a.increment > 0;
                }
                String::new()
            }
            _ => return refuse("0"),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn refuses_as_a_controller_does() {
        let mut s = new();
        assert!(s.talk('G', 1, "00").unwrap_err().to_string().contains("!4"));
        s.talk('F', 1, "").unwrap();
        s.talk('G', 1, "00").unwrap();
        s.talk('H', 1, &hex24(1000)).unwrap();
        s.talk('J', 1, "").unwrap();
        assert!(s.talk('G', 1, "10").unwrap_err().to_string().contains("!2"));
        assert!(s.talk('Z', 1, "").is_err());
        assert!(s.talk('G', 1, "4").is_err());
    }
}
