//! A simulated ZWO AM5 for tests and `--simulate`.
use anyhow::Result;
use regain_mount::lx200sim::{Extension, Lx200Sim};
use regain_mount::sim::SimMount;
use regain_mount::{Site, angle};
use std::time::Instant;

pub type Simulation = Lx200Sim<Am>;

/// The AM commands beyond the shared LX200 set.
pub struct Am {
    pub model: String,
}

/// A simulated AM5 at home, at 40°N 75°W, local sidereal time 6h. It
/// slews at 30°/s so that tests and trials do not wait.
pub fn new() -> Simulation {
    let site = Site {
        latitude: 40.0,
        longitude: -75.0,
    };
    let mut mount = SimMount::new(site, 6.0, Instant::now());
    mount.slew_rate = 30.0;
    Lx200Sim::new(
        mount,
        Am {
            model: "AM5".into(),
        },
    )
}

impl Extension for Am {
    fn answer(&mut self, m: &mut SimMount, body: &str, now: Instant) -> Option<Result<String>> {
        m.update(now);
        let r = match body {
            "GVP" => format!("{}#", self.model),
            "GV" => "1.2.3#".into(),
            "GU" => {
                let mut flags = String::from("G");
                if !m.slewing() {
                    flags.push('N');
                }
                if !m.tracking {
                    flags.push('n');
                }
                if m.at_home {
                    flags.push('H');
                }
                flags + "#"
            }
            "GAT" => format!("{}#", u8::from(m.tracking)),
            "Te" | "Td" => {
                return Some(Ok(if m.set_tracking(body == "Te", now).is_ok() {
                    "1"
                } else {
                    "0"
                }
                .into()));
            }
            "hC" => {
                return Some(m.home(now).map(|_| String::new()));
            }
            "Ggr" => format!("{:.2}#", m.guide_rate),
            _ if body.starts_with("Rg") => {
                return Some(body[2..].parse::<f64>().map_err(Into::into).map(|r| {
                    m.guide_rate = r;
                    String::new()
                }));
            }
            _ if body.starts_with("SG") => {
                let ok = angle::parse(&body[2..]).is_ok_and(|h| h.abs() <= 14.0);
                format!("{}", u8::from(ok))
            }
            _ if body.starts_with("SC") || body.starts_with("SL") => "1".into(),
            _ => return None,
        };
        Some(Ok(r))
    }
}
