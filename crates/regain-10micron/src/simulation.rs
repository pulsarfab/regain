//! A simulated 10Micron GM1000HPS for tests and `--simulate`.
use anyhow::Result;
use regain_mount::lx200sim::{Extension, Lx200Sim};
use regain_mount::sim::SimMount;
use regain_mount::{PierSide, Site};
use std::time::Instant;

pub type Simulation = Lx200Sim<Gm>;

/// The 10Micron commands beyond the shared LX200 set.
pub struct Gm {
    /// Reports this `Gstat` code instead of the simulated one.
    pub gstat_override: Option<i32>,
}

/// A simulated GM1000HPS at home, at 40°N 75°W, local sidereal time 6h,
/// slewing at 30°/s.
pub fn new() -> Simulation {
    let site = Site {
        latitude: 40.0,
        longitude: -75.0,
    };
    let mut mount = SimMount::new(site, 6.0, Instant::now());
    mount.slew_rate = 30.0;
    Lx200Sim::new(
        mount,
        Gm {
            gstat_override: None,
        },
    )
}

impl Extension for Gm {
    fn answer(&mut self, m: &mut SimMount, body: &str, now: Instant) -> Option<Result<String>> {
        m.update(now);
        let r = match body {
            "GVP" => "10micron GM1000HPS#".into(),
            "GVN" => "3.1.16#".into(),
            "U2" => String::new(),
            "Ginfo" => {
                let gstat = self.gstat_override.unwrap_or(if m.parked {
                    5
                } else if m.slewing() {
                    6
                } else if m.tracking {
                    0
                } else {
                    7
                });
                format!(
                    "{:.5},{:+.4},{},180.0000,+45.0000,2460000.50000000,{gstat},{}#",
                    m.position.ra_hours,
                    m.position.dec_degrees,
                    match m.pier_side {
                        PierSide::East => 'E',
                        PierSide::West => 'W',
                    },
                    u8::from(m.slewing())
                )
            }
            "AP" | "AL" => return Some(m.set_tracking(body == "AP", now).map(|_| String::new())),
            "KA" => return Some(m.park(now).map(|_| String::new())),
            "PO" => {
                m.unpark(now);
                String::new()
            }
            _ => return None,
        };
        Some(Ok(r))
    }
}
