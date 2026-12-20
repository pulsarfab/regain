//! A simulated iOptron CEM40 for tests and `--simulate`.
use anyhow::{Result, bail, ensure};
use regain_mount::lx200::{Exchange, Reply, check_command};
use regain_mount::sim::SimMount;
use regain_mount::{Equatorial, GuideDirection, PierSide, Site};
use std::sync::{Arc, Mutex};
use std::time::Instant;

pub struct Simulation {
    pub mount: SimMount,
    target: (Option<f64>, Option<f64>),
    /// Commands received, for tests.
    pub log: Vec<String>,
}

/// A simulated CEM40 at home, at 40°N 75°W, local sidereal time 6h,
/// slewing at 30°/s.
pub fn new() -> Simulation {
    let site = Site {
        latitude: 40.0,
        longitude: -75.0,
    };
    let mut mount = SimMount::new(site, 6.0, Instant::now());
    mount.slew_rate = 30.0;
    Simulation {
        mount,
        target: (None, None),
        log: Vec::new(),
    }
}

fn number(s: &str) -> Result<f64> {
    ensure!(
        s.bytes().all(|b| b.is_ascii_digit()) && !s.is_empty(),
        "Invalid number"
    );
    Ok(s.parse()?)
}

impl Simulation {
    fn answer(&mut self, body: &str, now: Instant) -> Result<String> {
        let m = &mut self.mount;
        m.update(now);
        let flag = |r: Result<()>| -> String { if r.is_ok() { "1" } else { "0" }.into() };
        Ok(match body {
            "MountInfo" => "0040".into(),
            "FW1" => "210105210105#".into(),
            "GLS" => {
                let system = if m.parked {
                    6
                } else if m.slewing() {
                    2
                } else if m.tracking {
                    1
                } else if m.at_home {
                    7
                } else {
                    0
                };
                let lon = (m.site.longitude.abs() * 360_000.0).round() as u64;
                let lat = ((m.site.latitude + 90.0) * 360_000.0).round() as u64;
                let sign = if m.site.longitude < 0.0 { '-' } else { '+' };
                let hemisphere = u8::from(m.site.latitude >= 0.0);
                format!("{sign}{lon:08}{lat:08}1{system}051{hemisphere}#")
            }
            "GEP" => {
                let dec = (m.position.dec_degrees.abs() * 360_000.0).round() as u64;
                let ra = (m.position.ra_hours * 15.0 * 360_000.0).round() as u64 % 129_600_000;
                let sign = if m.position.dec_degrees < 0.0 {
                    '-'
                } else {
                    '+'
                };
                let side = match m.pier_side {
                    PierSide::East => 0,
                    PierSide::West => 1,
                };
                format!("{sign}{dec:08}{ra:09}{side}1#")
            }
            "AG" => {
                let r = (m.guide_rate * 100.0).round() as u32;
                format!("{r:02}{r:02}#")
            }
            "MS1" => {
                let target = match self.target {
                    (Some(ra), Some(dec)) => Equatorial::new(ra, dec)?,
                    _ => bail!("No target"),
                };
                flag(m.slew(target, now))
            }
            "CM" => {
                let target = match self.target {
                    (Some(ra), Some(dec)) => Equatorial::new(ra, dec)?,
                    _ => bail!("No target"),
                };
                flag(m.sync(target, now))
            }
            "Q" => {
                m.abort(now);
                "1".into()
            }
            "ST1" | "ST0" => flag(m.set_tracking(body == "ST1", now)),
            "MP1" => flag(m.park(now)),
            "MP0" => {
                m.unpark(now);
                "1".into()
            }
            "MH" => flag(m.home(now)),
            // the simulation's home sensors are where it already thinks home is
            "MSH" => flag(m.home(now)),
            "SZP" => {
                m.set_home_here(now);
                "1".into()
            }
            "SDS0" | "SDS1" => "1".into(),
            _ if body.starts_with("SRA") => {
                self.target.0 = Some(number(&body[3..])? / 360_000.0 / 15.0);
                "1".into()
            }
            _ if body.starts_with("Sd") && body.len() == 11 => {
                let sign = if &body[2..3] == "-" { -1.0 } else { 1.0 };
                self.target.1 = Some(sign * number(&body[3..])? / 360_000.0);
                "1".into()
            }
            _ if body.starts_with('Z') && body.len() == 7 => {
                let direction = match &body[1..2] {
                    "E" => GuideDirection::North,
                    "C" => GuideDirection::South,
                    "Q" => GuideDirection::West,
                    "S" => GuideDirection::East,
                    _ => bail!("Unknown command"),
                };
                m.pulse(direction, number(&body[2..])? as u32, now)?;
                String::new()
            }
            _ if body.starts_with("RG") && body.len() == 6 => {
                m.guide_rate = number(&body[2..4])? / 100.0;
                "1".into()
            }
            _ if body.starts_with("SLO") || body.starts_with("SLA") => {
                let sign = if &body[3..4] == "-" { -1.0 } else { 1.0 };
                let v = sign * number(&body[4..])? / 360_000.0;
                if body.starts_with("SLO") {
                    m.site.longitude = v;
                } else {
                    m.site.latitude = v;
                }
                "1".into()
            }
            _ if body.starts_with("SG") || body.starts_with("SUT") => "1".into(),
            _ => bail!("Unknown command :{body}#"),
        })
    }
}

/// One simulated mount for drivers that connect to it in turn, as a real
/// mount outlives a crashed driver.
#[derive(Clone)]
pub struct Shared(pub Arc<Mutex<Simulation>>);

impl Exchange for Shared {
    fn exchange(&mut self, command: &str, reply: Reply) -> Result<String> {
        self.0.lock().unwrap().exchange(command, reply)
    }
    fn read_hash(&mut self) -> Result<String> {
        self.0.lock().unwrap().read_hash()
    }
}

impl Exchange for Simulation {
    fn exchange(&mut self, command: &str, reply: Reply) -> Result<String> {
        check_command(command)?;
        self.log.push(command.to_owned());
        let full = self.answer(&command[1..command.len() - 1], Instant::now())?;
        Ok(match reply {
            Reply::None => String::new(),
            Reply::Byte => full.chars().next().map(String::from).unwrap_or_default(),
            Reply::Count(n) => full.get(..n).unwrap_or_default().to_owned(),
            Reply::Hash => full.strip_suffix('#').unwrap_or_default().to_owned(),
        })
    }
    fn read_hash(&mut self) -> Result<String> {
        bail!("Serial response timed out")
    }
}
