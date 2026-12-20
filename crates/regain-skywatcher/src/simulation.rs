//! A simulated Sky-Watcher motor controller (an EQ6-R Pro's gearing),
//! answering at the level of the protocol: encoders, goto and tracking
//! motion, and the controller's refusals.
use crate::protocol::{Motor, ZERO, check, hex24, parse24};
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
    axes: [Axis; 2],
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
        axes: [axis.clone(), axis],
        initialized: false,
        last: Instant::now(),
    }
}

impl Simulation {
    /// Loses power and comes back: the axes stop, both counts start again
    /// at the power-on value wherever the mount stands, and the
    /// controller waits to be initialized.
    pub fn power_cycle(&mut self) {
        for a in &mut self.axes {
            a.position = f64::from(ZERO);
            a.running = false;
            a.tracking_mode = false;
            a.remaining = 0.0;
        }
        self.initialized = false;
    }

    fn update(&mut self, now: Instant) {
        let dt = now.saturating_duration_since(self.last).as_secs_f64();
        self.last = now;
        let goto = self.goto_speed * f64::from(self.cpr) / 360.0;
        let timer = f64::from(self.timer);
        for a in &mut self.axes {
            if !a.running {
                continue;
            }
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
        }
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
                a.position = f64::from(parse24(data)?);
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
