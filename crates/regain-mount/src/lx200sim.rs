//! A simulated LX200-family mount: [`SimMount`] behind the commands that
//! [`crate::lx200::commands`] sends, with vendor commands answered by an
//! [`Extension`].
use crate::lx200::{Exchange, Reply};
use crate::sim::SimMount;
use crate::{Equatorial, GuideDirection, PierSide, angle};
use anyhow::{Result, bail};
use std::time::Instant;

/// Vendor commands. Return `None` for a command the extension does not
/// know, and the shared simulator answers it or fails.
pub trait Extension: Send {
    fn answer(
        &mut self,
        mount: &mut SimMount,
        command: &str,
        now: Instant,
    ) -> Option<Result<String>>;
}

/// A simulated LX200 mount. Commands are checked as the real framing
/// checks them, and every reply is shaped as the caller asked.
pub struct Lx200Sim<X: Extension> {
    pub mount: SimMount,
    pub extension: X,
    target: (Option<f64>, Option<f64>),
    pending: Option<String>,
    /// Commands received, for tests.
    pub log: Vec<String>,
}

impl<X: Extension> Lx200Sim<X> {
    pub fn new(mount: SimMount, extension: X) -> Self {
        Self {
            mount,
            extension,
            target: (None, None),
            pending: None,
            log: Vec::new(),
        }
    }

    fn target(target: (Option<f64>, Option<f64>)) -> Result<Equatorial> {
        match target {
            (Some(ra), Some(dec)) => Equatorial::new(ra, dec),
            _ => bail!("No target set"),
        }
    }

    fn answer(&mut self, body: &str, now: Instant) -> Result<String> {
        let m = &mut self.mount;
        m.update(now);
        let ok = |r: Result<()>| -> Result<String> { Ok(if r.is_ok() { "1" } else { "0" }.into()) };
        Ok(match body {
            "GR" => format!("{}#", angle::format_hours(m.position.ra_hours, 0)),
            "GD" => format!(
                "{}#",
                angle::format_degrees(m.position.dec_degrees, 0).replace('*', "\u{df}")
            ),
            "Gm" => match m.pier_side {
                PierSide::East => "E#".into(),
                PierSide::West => "W#".into(),
            },
            "Q" => {
                m.abort(now);
                String::new()
            }
            "MS" => {
                let target = Self::target(self.target)?;
                if m.slew(target, now).is_ok() {
                    "0".into()
                } else {
                    self.pending = Some("Parked#".into());
                    "1".into()
                }
            }
            "CM" => {
                let target = Self::target(self.target)?;
                m.sync(target, now)?;
                "Coordinates matched        #".into()
            }
            _ if body.starts_with("Sr") => {
                let v = angle::parse(&body[2..]);
                self.target.0 = v.as_ref().ok().copied();
                ok(v.map(|_| ()))?
            }
            _ if body.starts_with("Sd") => {
                let v = angle::parse(&body[2..]).and_then(|d| {
                    anyhow::ensure!((-90.0..=90.0).contains(&d), "out of range");
                    Ok(d)
                });
                self.target.1 = v.as_ref().ok().copied();
                ok(v.map(|_| ()))?
            }
            _ if body.starts_with("Mg") && body.len() == 7 => {
                let direction = GuideDirection::parse(&body[2..3])?;
                let ms: u32 = body[3..].parse()?;
                m.pulse(direction, ms, now)?;
                String::new()
            }
            _ if body.starts_with("St") => {
                let lat = angle::parse(&body[2..]);
                if let Ok(lat) = lat {
                    m.site.latitude = lat;
                }
                ok(lat.map(|_| ()))?
            }
            _ if body.starts_with("Sg") => {
                let lon = angle::parse(&body[2..]);
                if let Ok(lon) = lon {
                    m.site.longitude = -lon;
                }
                ok(lon.map(|_| ()))?
            }
            _ => bail!("Unknown command :{body}#"),
        })
    }
}

impl<X: Extension> Exchange for Lx200Sim<X> {
    fn exchange(&mut self, command: &str, reply: Reply) -> Result<String> {
        crate::lx200::check_command(command)?;
        self.log.push(command.to_owned());
        self.pending = None;
        let now = Instant::now();
        let body = command.trim_start_matches('#');
        let body = &body[1..body.len() - 1];
        let full = match self.extension.answer(&mut self.mount, body, now) {
            Some(r) => r?,
            None => self.answer(body, now)?,
        };
        Ok(match reply {
            Reply::None => String::new(),
            Reply::Byte => {
                let mut chars = full.chars();
                let first = chars.next().map(String::from).unwrap_or_default();
                let rest: String = chars.collect();
                if !rest.is_empty() {
                    self.pending = Some(rest);
                }
                anyhow::ensure!(!first.is_empty(), "No reply to {command}");
                first
            }
            Reply::Count(n) => {
                anyhow::ensure!(full.len() >= n, "No reply to {command}");
                full[..n].to_owned()
            }
            Reply::Hash => full
                .strip_suffix('#')
                .ok_or_else(|| anyhow::anyhow!("No reply to {command}"))?
                .to_owned(),
        })
    }
    fn read_hash(&mut self) -> Result<String> {
        let p = self
            .pending
            .take()
            .ok_or_else(|| anyhow::anyhow!("Serial response timed out"))?;
        Ok(p.strip_suffix('#').unwrap_or(&p).to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Site;
    use crate::lx200::{Session, commands};

    struct NoExtension;
    impl Extension for NoExtension {
        fn answer(&mut self, _: &mut SimMount, _: &str, _: Instant) -> Option<Result<String>> {
            None
        }
    }

    #[test]
    fn shared_commands_drive_the_simulated_mount() {
        let site = Site::new(40.0, -75.0).unwrap();
        let sim = Lx200Sim::new(SimMount::new(site, 6.0, Instant::now()), NoExtension);
        let mut s = Session::new(sim);
        let start = commands::position(&mut s, "").unwrap();
        assert_eq!(start.dec_degrees, 90.0);
        let target = Equatorial::new(5.5, 20.25).unwrap();
        commands::set_target(&mut s, "", target, 0, 0).unwrap();
        commands::slew_to_target(&mut s, "").unwrap();
        commands::pulse(&mut s, "", GuideDirection::North, 100).unwrap_err();
        assert!(s.fault().is_some(), "a refused pulse is a fault");
        let sim = Lx200Sim::new(SimMount::new(site, 6.0, Instant::now()), NoExtension);
        let mut s = Session::new(sim);
        commands::set_target(&mut s, "", target, 2, 1).unwrap();
        s.send(":CM#", Reply::Hash).unwrap();
        let p = commands::position(&mut s, "").unwrap();
        assert!(
            (p.ra_hours - 5.5).abs() < 1.0 / 3600.0 && (p.dec_degrees - 20.25).abs() < 1.0 / 3600.0
        );
        assert_eq!(
            commands::pier_side(&mut s, "").unwrap(),
            Some(PierSide::East)
        );
        commands::site(&mut s, "", Site::new(-33.5, 151.25).unwrap()).unwrap();
        assert_eq!(s.inner_mut().mount.site, Site::new(-33.5, 151.25).unwrap());
        assert!(s.inner_mut().log.contains(&":Sg-151*15:00#".to_string()));
        s.inner_mut().mount.park(Instant::now()).unwrap();
        s.inner_mut().mount.parked = true;
        commands::set_target(&mut s, "", target, 0, 0).unwrap();
        let e = commands::slew_to_target(&mut s, "").unwrap_err();
        assert!(format!("{e}").contains("Parked"), "{e}");
        assert!(s.fault().is_none(), "a refused slew is not a fault");
    }
}
