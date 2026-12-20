//! iOptron equatorial mounts that speak the RS-232 command language V3
//! (CEM26, CEM40, GEM28, GEM45, CEM70, CEM120 and their EC versions, the
//! HEM and HAE series in EQ mode), by USB serial or Wi-Fi bridge.
//!
//! Written from the protocol as INDI's `ioptronv3` driver uses it, read
//! for behaviour only. Positions are centi-arcseconds; RA is sent in
//! degrees of arc.
//!
//! Home is the mount's zero position: `:MH#` slews to it, `:SZP#` takes
//! the present position as zero, and `:MSH#` searches for it with the home
//! sensors of the models that have them, which re-establishes the
//! position after the mount lost it. INDI offers the search on the CEM,
//! GEM45, HAE, HAZ and HEM models; a mount without sensors refuses it.
use anyhow::{Context, Result, bail, ensure};
use regain_mount::lx200::{Exchange, Reply, Session};
use regain_mount::{
    Capabilities, Equatorial, GuideDirection, Identity, Mount, PierSide, PositionState, Site,
    Status, check_guide_rate, check_pulse,
};
use std::time::{Duration, Instant};

pub mod simulation;
pub mod worker;

/// Newer mounts (CEM40, GEM45, CEM70, CEM120) use 115200; older ones 9600.
pub const BAUD: u32 = 115_200;
pub const TIMEOUT: Duration = Duration::from_secs(3);
/// Unix seconds at J2000.0 (2000-01-01 12:00 UTC), iOptron's time origin.
pub const J2000_UNIX: i64 = 946_728_000;

/// The models INDI's `ioptronv3` lists, by `:MountInfo#` code.
pub fn model_name(code: &str) -> Option<&'static str> {
    Some(match code {
        "0026" => "CEM26",
        "0027" => "CEM26-EC",
        "0028" => "GEM28",
        "0029" => "GEM28-EC",
        "0040" => "CEM40",
        "0041" => "CEM40-EC",
        "0043" => "GEM45",
        "0044" => "GEM45-EC",
        "0060" => "CEM60",
        "0061" => "CEM60-EC",
        "0070" => "CEM70",
        "0071" => "CEM70-EC",
        "0072" => "CEM70-EC2",
        "0120" => "CEM120",
        "0121" => "CEM120-EC",
        "0122" => "CEM120-EC2",
        "0025" => "HEM27",
        "0030" => "HEM27-EC",
        "0045" => "HEM44-EC",
        "0046" => "HEM44A",
        "0047" => "HEM44A-EC",
        _ => return None,
    })
}

/// Whether a model has home sensors to search with, as INDI's `ioptronv3`
/// decides it.
pub fn has_home_sensors(model: &str) -> bool {
    ["CEM", "GEM45", "HAE", "HAZ", "HEM"]
        .iter()
        .any(|m| model.contains(m))
}

/// `:GLS#`'s system status digit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum System {
    Stopped,
    Tracking,
    Slewing,
    Guiding,
    MeridianFlipping,
    TrackingPec,
    Parked,
    Home,
}
impl System {
    pub fn from_digit(d: u8) -> Result<Self> {
        Ok(match d {
            b'0' => Self::Stopped,
            b'1' => Self::Tracking,
            b'2' => Self::Slewing,
            b'3' => Self::Guiding,
            b'4' => Self::MeridianFlipping,
            b'5' => Self::TrackingPec,
            b'6' => Self::Parked,
            b'7' => Self::Home,
            _ => bail!("Invalid system status {:?}", d as char),
        })
    }
}

fn digits(s: &str) -> Result<i64> {
    ensure!(
        !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()),
        "Invalid number {s:?}"
    );
    Ok(s.parse()?)
}

/// Parses `:GEP#`: `sDDDDDDDD` (Dec, centi-arcsec), `RRRRRRRRR` (RA,
/// centi-arcsec of arc), pier side digit, counterweight digit.
pub fn parse_position(reply: &str) -> Result<(Equatorial, Option<PierSide>)> {
    ensure!(
        reply.len() == 20 && reply.is_ascii(),
        "Invalid :GEP# reply {reply:?}"
    );
    let sign = match &reply[..1] {
        "+" => 1.0,
        "-" => -1.0,
        _ => bail!("Invalid :GEP# reply {reply:?}"),
    };
    let dec = sign * digits(&reply[1..9])? as f64 / 360_000.0;
    let ra = digits(&reply[9..18])? as f64 / 360_000.0 / 15.0;
    let pier = match &reply[18..19] {
        "0" => Some(PierSide::East),
        "1" => Some(PierSide::West),
        _ => None,
    };
    ensure!(
        matches!(&reply[19..], "0" | "1"),
        "Invalid :GEP# reply {reply:?}"
    );
    Ok((Equatorial::new(ra.rem_euclid(24.0), dec)?, pier))
}

/// Parses `:GLS#` for its system status (the 19th character).
pub fn parse_system(reply: &str) -> Result<System> {
    ensure!(
        reply.len() == 23 && reply.is_ascii(),
        "Invalid :GLS# reply {reply:?}"
    );
    System::from_digit(reply.as_bytes()[18])
}

pub struct IoptronMount<E: Exchange> {
    session: Session<E>,
    identity: Identity,
    home_sensors: bool,
    pulse_until: Option<Instant>,
}

impl<E: Exchange> IoptronMount<E> {
    pub fn new(exchange: E) -> Result<Self> {
        let mut session = Session::new(exchange);
        let code = session.send(":MountInfo#", Reply::Count(4))?;
        ensure!(
            code.bytes().all(|b| b.is_ascii_digit()),
            "Not an iOptron mount: {code:?}"
        );
        let model =
            model_name(&code).with_context(|| format!("Unsupported iOptron model code {code}"))?;
        let firmware = session.send(":FW1#", Reply::Hash)?;
        ensure!(
            firmware.len() <= 16 && firmware.bytes().all(|b| b.is_ascii_alphanumeric()),
            "Invalid firmware {firmware:?}"
        );
        let mut mount = Self {
            session,
            identity: Identity {
                model: format!("iOptron {model}"),
                firmware,
            },
            home_sensors: has_home_sensors(model),
            pulse_until: None,
        };
        mount.status()?;
        Ok(mount)
    }

    pub fn fault(&self) -> Option<&str> {
        self.session.fault()
    }

    /// The exchange underneath, for simulators in tests.
    pub fn exchange_mut(&mut self) -> &mut E {
        self.session.inner_mut()
    }

    fn system(&mut self) -> Result<System> {
        let r = self.session.send(":GLS#", Reply::Hash)?;
        parse_system(&r).map_err(|e| self.session.latch(format!("{e:#}")))
    }

    fn movable(&mut self) -> Result<()> {
        ensure!(
            self.system()? != System::Parked,
            "The mount is parked; unpark it first"
        );
        Ok(())
    }

    fn set_target(&mut self, target: Equatorial) -> Result<()> {
        let ra = (target.ra_hours * 15.0 * 360_000.0).round() as u64;
        let dec = (target.dec_degrees.abs() * 360_000.0).round() as u64;
        let sign = if target.dec_degrees < 0.0 { '-' } else { '+' };
        self.session.ack(&format!(":SRA{ra:09}#"), "1")?;
        self.session.ack(&format!(":Sd{sign}{dec:08}#"), "1")
    }
}

impl<E: Exchange> Mount for IoptronMount<E> {
    fn identity(&self) -> &Identity {
        &self.identity
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            park: true,
            unpark: true,
            home: true,
            home_search: self.home_sensors,
            set_home: true,
            sync: true,
            pulse_guide: true,
            set_guide_rate: true,
            set_site: true,
            set_time: true,
        }
    }

    fn status(&mut self) -> Result<Status> {
        let system = self.system()?;
        let r = self.session.send(":GEP#", Reply::Hash)?;
        let (position, pier_side) =
            parse_position(&r).map_err(|e| self.session.latch(format!("{e:#}")))?;
        let rate = self.session.send(":AG#", Reply::Hash)?;
        let guide_rate = (rate.len() == 4)
            .then(|| digits(&rate[..2]).ok())
            .flatten()
            .map(|r| r as f64 / 100.0);
        Ok(Status {
            position,
            position_state: PositionState::Assumed,
            pier_side,
            tracking: matches!(
                system,
                System::Tracking | System::Guiding | System::TrackingPec
            ),
            slewing: matches!(system, System::Slewing | System::MeridianFlipping),
            parked: system == System::Parked,
            at_home: system == System::Home,
            pulse_guiding: self.pulse_until.is_some_and(|t| Instant::now() < t),
            guide_rate,
            fault: self.session.fault().map(str::to_owned),
        })
    }

    fn slew(&mut self, target: Equatorial) -> Result<()> {
        self.movable()?;
        self.set_target(target)?;
        let r = self.session.send(":MS1#", Reply::Byte)?;
        ensure!(r == "1", "The mount refused the slew (outside its limits)");
        Ok(())
    }

    fn abort(&mut self) -> Result<()> {
        self.session.stop(":Q#")
    }

    fn set_tracking(&mut self, enabled: bool) -> Result<()> {
        if enabled {
            self.movable()?;
        }
        self.session
            .ack(if enabled { ":ST1#" } else { ":ST0#" }, "1")
    }

    fn pulse_guide(&mut self, direction: GuideDirection, ms: u32) -> Result<()> {
        check_pulse(ms)?;
        let d = match direction {
            GuideDirection::North => 'E',
            GuideDirection::South => 'C',
            GuideDirection::West => 'Q',
            GuideDirection::East => 'S',
        };
        self.session.send(&format!(":Z{d}{ms:05}#"), Reply::None)?;
        self.pulse_until = Some(Instant::now() + Duration::from_millis(u64::from(ms)));
        Ok(())
    }

    fn sync(&mut self, position: Equatorial) -> Result<()> {
        self.movable()?;
        self.set_target(position)?;
        self.session.ack(":CM#", "1")
    }

    fn set_guide_rate(&mut self, rate: f64) -> Result<()> {
        check_guide_rate(rate)?;
        ensure!(
            rate <= 0.9,
            "iOptron guide rates are 0.1 to 0.9 times sidereal"
        );
        let r = (rate * 100.0).round() as u32;
        self.session.ack(&format!(":RG{r:02}{r:02}#"), "1")
    }

    fn park(&mut self) -> Result<()> {
        self.session.ack(":MP1#", "1")
    }

    fn unpark(&mut self) -> Result<()> {
        self.session.ack(":MP0#", "1")
    }

    fn find_home(&mut self) -> Result<()> {
        self.movable()?;
        self.session.ack(":MH#", "1")
    }

    fn search_home(&mut self) -> Result<()> {
        ensure!(
            self.home_sensors,
            "The {} has no home sensors to search with",
            self.identity.model
        );
        self.movable()?;
        let r = self.session.send(":MSH#", Reply::Byte)?;
        ensure!(r == "1", "The mount refused the home search");
        Ok(())
    }

    fn set_home_here(&mut self) -> Result<()> {
        self.movable()?;
        self.session.ack(":SZP#", "1")
    }

    fn set_site(&mut self, site: Site) -> Result<()> {
        let lon = (site.longitude.abs() * 360_000.0).round() as u64;
        let lat = (site.latitude.abs() * 360_000.0).round() as u64;
        let ls = if site.longitude < 0.0 { '-' } else { '+' };
        let as_ = if site.latitude < 0.0 { '-' } else { '+' };
        self.session.ack(&format!(":SLO{ls}{lon:08}#"), "1")?;
        self.session.ack(&format!(":SLA{as_}{lat:08}#"), "1")
    }

    fn set_time(&mut self, unix_seconds: i64, utc_offset_hours: f64) -> Result<()> {
        let minutes = (utc_offset_hours * 60.0).round() as i64;
        let sign = if minutes < 0 { '-' } else { '+' };
        self.session
            .ack(&format!(":SG{sign}{:03}#", minutes.abs()), "1")?;
        self.session.ack(":SDS0#", "1")?;
        let ms = (unix_seconds - J2000_UNIX) * 1000;
        ensure!(ms >= 0, "Times before J2000 cannot be sent");
        self.session.ack(&format!(":SUT{ms:013}#"), "1")
    }
}

#[cfg(test)]
mod tests {
    use super::simulation::{self, Simulation};
    use super::*;

    fn wait_for(m: &mut IoptronMount<Simulation>, f: impl Fn(&Status) -> bool) -> Status {
        let end = Instant::now() + Duration::from_secs(10);
        loop {
            let s = m.status().unwrap();
            if f(&s) {
                return s;
            }
            assert!(Instant::now() < end, "timed out: {s:?}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn home_sensor_models() {
        for m in ["CEM40", "CEM70-EC", "CEM120-EC2", "GEM45", "HEM44A"] {
            assert!(has_home_sensors(m), "{m}");
        }
        assert!(!has_home_sensors("GEM28"));
        let m = IoptronMount::new(simulation::new()).unwrap();
        let c = m.capabilities();
        assert!(c.home_search && c.set_home && c.home);
    }

    #[test]
    fn a_power_cut_away_from_home_is_recovered_by_a_home_search() {
        use regain_mount::guard::Guarded;
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("ioptron.state.json");
        let sim = simulation::Shared(std::sync::Arc::new(
            std::sync::Mutex::new(simulation::new()),
        ));
        let open = || {
            let m = IoptronMount::new(sim.clone()).unwrap();
            Guarded::open(Box::new(m), Some(state.clone())).unwrap()
        };
        let until = |g: &mut Guarded, f: &dyn Fn(&Status) -> bool| {
            let end = Instant::now() + Duration::from_secs(10);
            loop {
                let s = g.status().unwrap();
                if f(&s) {
                    return s;
                }
                assert!(Instant::now() < end, "timed out: {s:?}");
                std::thread::sleep(Duration::from_millis(20));
            }
        };
        let target = Equatorial::new(8.0, 30.0).unwrap();

        let mut g = open();
        g.set_tracking(true).unwrap();
        g.slew(target).unwrap();
        until(&mut g, &|s| !s.slewing && !s.at_home);
        drop(g);

        // a restart with the power on keeps the position
        let mut g = open();
        assert_eq!(g.status().unwrap().position_state, PositionState::Assumed);
        drop(g);

        // the power goes; the mount comes back calling where it stands zero
        sim.0.lock().unwrap().mount.power_cycle(Instant::now());
        let mut g = open();
        let s = g.status().unwrap();
        assert!(s.at_home, "{s:?}");
        assert_eq!(s.position_state, PositionState::Unknown);
        assert!(g.slew(target).is_err());
        assert!(g.set_tracking(true).is_err());

        g.search_home().unwrap();
        {
            let log = &sim.0.lock().unwrap().log;
            assert!(log.iter().any(|c| c == ":MSH#"), "{log:?}");
        }
        let s = until(&mut g, &|s| !s.slewing && s.at_home);
        assert_eq!(s.position_state, PositionState::Known);
        g.set_tracking(true).unwrap();
        g.slew(target).unwrap();

        // or set zero by hand
        drop(g);
        sim.0.lock().unwrap().mount.power_cycle(Instant::now());
        let mut g = open();
        assert_eq!(g.status().unwrap().position_state, PositionState::Unknown);
        g.set_home_here().unwrap();
        assert_eq!(g.status().unwrap().position_state, PositionState::Assumed);
    }

    #[test]
    fn parses_replies() {
        let (p, side) = parse_position("-1638000001620000011").unwrap();
        assert!((p.dec_degrees + 45.5).abs() < 1e-9, "{p:?}");
        assert!((p.ra_hours - 3.0).abs() < 1e-9, "{p:?}");
        assert_eq!(side, Some(PierSide::West));
        for bad in [
            "",
            "x0163800001620000000",
            "-0163800001620000009",
            "+01638000016200000",
        ] {
            assert!(parse_position(bad).is_err(), "{bad:?}");
        }
        assert_eq!(
            parse_system("+0027000018450000170511").unwrap(),
            System::Home
        );
        assert!(parse_system("+0027000018450000190511").is_err());
        assert_eq!(model_name("0043"), Some("GEM45"));
    }

    #[test]
    fn reports_right_ascension_past_eight_hours() {
        // :GEP# carries RA up to 129,599,999 hundredths of an arcsecond.
        let mut m = IoptronMount::new(simulation::new()).unwrap();
        m.exchange_mut().mount.position = Equatorial {
            ra_hours: 22.0,
            dec_degrees: 10.0,
        };
        let ra = m.status().unwrap().position.ra_hours;
        assert!((ra - 22.0).abs() < 1e-3, "{ra}");
    }

    #[test]
    fn slews_guides_parks_and_homes() {
        let mut m = IoptronMount::new(simulation::new()).unwrap();
        assert_eq!(m.identity().model, "iOptron CEM40");
        let s = m.status().unwrap();
        assert!(s.at_home && !s.tracking);
        assert_eq!(s.guide_rate, Some(0.5));
        let ra = (m.exchange_mut().mount.lst(Instant::now()) - 3.0).rem_euclid(24.0);
        m.slew(Equatorial::new(ra, 12.5).unwrap()).unwrap();
        let s = wait_for(&mut m, |s| !s.slewing);
        assert!(s.tracking);
        assert_eq!(s.pier_side, Some(PierSide::East));
        assert!((s.position.dec_degrees - 12.5).abs() < 1e-6);
        m.set_guide_rate(0.25).unwrap();
        assert_eq!(m.status().unwrap().guide_rate, Some(0.25));
        m.pulse_guide(GuideDirection::West, 1000).unwrap();
        assert!(m.status().unwrap().pulse_guiding);
        assert!(m.exchange_mut().log.contains(&":ZQ01000#".to_string()));
        m.park().unwrap();
        let s = wait_for(&mut m, |s| s.parked);
        assert!(!s.tracking);
        assert!(m.set_tracking(true).is_err());
        m.unpark().unwrap();
        m.find_home().unwrap();
        wait_for(&mut m, |s| s.at_home);
        m.set_site(Site::new(-33.875, 151.25).unwrap()).unwrap();
        m.set_time(1_766_102_400, 11.0).unwrap();
        let log = &m.exchange_mut().log;
        for c in [
            ":SLO+54450000#",
            ":SLA-12195000#",
            ":SG+660#",
            ":SUT0819374400000#",
        ] {
            assert!(log.iter().any(|l| l == c), "{c} not in {log:?}");
        }
        assert!(m.fault().is_none());
    }
}
