//! ZWO AM-series mounts (AM3, AM5, AM5N) over their LX200-style serial
//! protocol, by USB serial or the hand controller's serial port.
//!
//! Written from the protocol as INDI's `lx200am5` driver uses it, read for
//! behaviour only. Park is the home position (`:hC#`) with tracking
//! stopped, as INDI does: older firmware parks horizontally with `:hP#`,
//! and only `:Spu#` releases that latch. The parked state is held by this
//! driver, not read back from the mount, and kept between sessions in the
//! worker's state file.
//!
//! The AM mounts keep their own position; the protocol has no home search
//! (INDI's `lx200am5` notes none) and no way to take the present position
//! as home, so the position is as the mount assumes it.
use anyhow::{Result, ensure};
use regain_mount::lx200::{Exchange, Reply, Session, commands};
use regain_mount::{
    Capabilities, Equatorial, GuideDirection, Identity, Mount, PositionState, Site, Status,
    check_guide_rate,
};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

pub mod simulation;
pub mod worker;

/// The serial rate of the AM mounts' USB port.
pub const BAUD: u32 = 9600;
/// ZWO's firmware answers well inside this.
pub const TIMEOUT: Duration = Duration::from_secs(3);

pub struct AmMount<E: Exchange> {
    session: Session<E>,
    identity: Identity,
    pulse_until: Option<Instant>,
    parking: bool,
    parked: bool,
}

impl<E: Exchange> AmMount<E> {
    /// Checks that the mount is a ZWO AM and reads its firmware.
    pub fn new(exchange: E) -> Result<Self> {
        let mut session = Session::new(exchange);
        let model = session.send(":GVP#", Reply::Hash)?;
        ensure!(
            model.starts_with("AM") && model.len() <= 16,
            "Not a ZWO AM mount: {model:?}"
        );
        let firmware = session.send(":GV#", Reply::Hash)?;
        ensure!(
            !firmware.is_empty() && firmware.len() <= 16,
            "Invalid firmware version {firmware:?}"
        );
        let mut mount = Self {
            session,
            identity: Identity {
                model: format!("ZWO {model}"),
                firmware,
            },
            pulse_until: None,
            parking: false,
            parked: false,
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

    fn refuse_when_parked(&self) -> Result<()> {
        ensure!(!self.parked, "The mount is parked; unpark it first");
        Ok(())
    }
}

impl<E: Exchange> Mount for AmMount<E> {
    fn identity(&self) -> &Identity {
        &self.identity
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            park: true,
            unpark: true,
            home: true,
            home_search: false,
            set_home: false,
            absolute_encoders: false,
            sync: true,
            pulse_guide: true,
            set_guide_rate: true,
            set_site: true,
            set_time: true,
        }
    }

    fn status(&mut self) -> Result<Status> {
        let position = commands::position(&mut self.session, "")?;
        let flags = self.session.send(":GU#", Reply::Hash)?;
        let tracking = self.session.send(":GAT#", Reply::Hash)? == "1";
        let pier_side = commands::pier_side(&mut self.session, "")?;
        let rate = self.session.send(":Ggr#", Reply::Hash)?;
        let slewing = !flags.contains('N');
        let at_home = flags.contains('H');
        if self.parking && !slewing && at_home {
            self.parking = false;
            self.parked = true;
        }
        Ok(Status {
            position,
            position_state: PositionState::Assumed,
            pier_side,
            tracking,
            slewing,
            parked: self.parked,
            at_home,
            pulse_guiding: self.pulse_until.is_some_and(|t| Instant::now() < t),
            guide_rate: rate.trim().parse().ok().filter(|r: &f64| r.is_finite()),
            fault: self.session.fault().map(str::to_owned),
        })
    }

    fn slew(&mut self, target: Equatorial) -> Result<()> {
        self.refuse_when_parked()?;
        commands::set_target(&mut self.session, "", target, 0, 0)?;
        commands::slew_to_target(&mut self.session, "")
    }

    fn abort(&mut self) -> Result<()> {
        self.parking = false;
        self.session.stop(":Q#")
    }

    fn set_tracking(&mut self, enabled: bool) -> Result<()> {
        if enabled {
            self.refuse_when_parked()?;
        }
        self.session.ack(if enabled { ":Te#" } else { ":Td#" }, "1")
    }

    fn pulse_guide(&mut self, direction: GuideDirection, ms: u32) -> Result<()> {
        self.refuse_when_parked()?;
        commands::pulse(&mut self.session, "", direction, ms)?;
        self.pulse_until = Some(Instant::now() + Duration::from_millis(u64::from(ms)));
        Ok(())
    }

    fn sync(&mut self, position: Equatorial) -> Result<()> {
        self.refuse_when_parked()?;
        commands::set_target(&mut self.session, "", position, 0, 0)?;
        self.session.send(":CM#", Reply::Hash).map(|_| ())
    }

    fn set_guide_rate(&mut self, rate: f64) -> Result<()> {
        check_guide_rate(rate)?;
        ensure!(
            rate <= 0.9,
            "ZWO AM guide rates are 0.1 to 0.9 times sidereal"
        );
        self.session
            .send(&format!(":Rg{rate:.2}#"), Reply::None)
            .map(|_| ())
    }

    fn park(&mut self) -> Result<()> {
        self.session.ack(":Td#", "1")?;
        self.session.send(":hC#", Reply::None)?;
        self.parking = true;
        Ok(())
    }

    fn unpark(&mut self) -> Result<()> {
        self.parking = false;
        self.parked = false;
        Ok(())
    }

    fn find_home(&mut self) -> Result<()> {
        self.refuse_when_parked()?;
        self.session.send(":hC#", Reply::None).map(|_| ())
    }

    fn set_site(&mut self, site: Site) -> Result<()> {
        commands::site(&mut self.session, "", site)
    }

    fn memory(&self) -> Value {
        json!({"parked": self.parked, "parking": self.parking})
    }

    fn restore(&mut self, memory: &Value) {
        self.parked = memory["parked"] == true;
        self.parking = !self.parked && memory["parking"] == true;
    }

    fn set_time(&mut self, unix_seconds: i64, utc_offset_hours: f64) -> Result<()> {
        // LX200's offset is the hours to add to local time to get UTC
        let west = -utc_offset_hours;
        let minutes = (west.abs() * 60.0).round() as u32;
        let sign = if west < 0.0 { '-' } else { '+' };
        self.session.ack(
            &format!(":SG{sign}{:02}:{:02}#", minutes / 60, minutes % 60),
            "1",
        )?;
        let (y, mo, d, h, mi, s) = regain_mount::civil(unix_seconds, utc_offset_hours);
        self.session
            .ack(&format!(":SC{mo:02}/{d:02}/{:02}#", y.rem_euclid(100)), "1")?;
        self.session
            .ack(&format!(":SL{h:02}:{mi:02}:{s:02}#",), "1")
    }
}

#[cfg(test)]
mod tests {
    use super::simulation::{self, Simulation};
    use super::*;
    use regain_mount::PierSide;

    fn wait_for(m: &mut AmMount<Simulation>, f: impl Fn(&Status) -> bool) -> Status {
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
    fn identifies_slews_guides_and_parks() {
        let mut m = AmMount::new(simulation::new()).unwrap();
        assert_eq!(m.identity().model, "ZWO AM5");
        let s = m.status().unwrap();
        assert!(s.at_home && !s.tracking && !s.slewing);
        assert_eq!(s.guide_rate, Some(0.5));
        let ra = (m.exchange_mut().mount.lst(Instant::now()) - 1.0).rem_euclid(24.0);
        m.slew(Equatorial::new(ra, 30.0).unwrap()).unwrap();
        assert!(m.status().unwrap().slewing);
        let s = wait_for(&mut m, |s| !s.slewing);
        assert!(s.tracking && !s.at_home);
        assert_eq!(s.pier_side, Some(PierSide::East));
        assert!((s.position.dec_degrees - 30.0).abs() < 1.0 / 3600.0);
        m.pulse_guide(GuideDirection::North, 500).unwrap();
        assert!(m.status().unwrap().pulse_guiding);
        std::thread::sleep(Duration::from_millis(600));
        let s = m.status().unwrap();
        assert!(!s.pulse_guiding);
        assert!(s.position.dec_degrees > 30.0);
        m.set_guide_rate(0.9).unwrap();
        assert_eq!(m.status().unwrap().guide_rate, Some(0.9));
        assert!(m.set_guide_rate(1.0).is_err());
        m.park().unwrap();
        let s = wait_for(&mut m, |s| s.parked);
        assert!(s.at_home && !s.tracking);
        assert!(m.slew(Equatorial::new(ra, 30.0).unwrap()).is_err());
        assert!(m.pulse_guide(GuideDirection::East, 100).is_err());
        m.unpark().unwrap();
        m.set_tracking(true).unwrap();
        assert!(m.status().unwrap().tracking);
        assert!(m.fault().is_none());
    }

    #[test]
    fn site_time_and_sync() {
        let mut m = AmMount::new(simulation::new()).unwrap();
        m.set_site(Site::new(51.5, -0.125).unwrap()).unwrap();
        m.set_time(1_766_102_400, -8.0).unwrap();
        let log = &m.exchange_mut().log;
        for c in [
            ":Sg+000*07:30#",
            ":St+51*30:00#",
            ":SG+08:00#",
            ":SC12/18/25#",
            ":SL16:00:00#",
        ] {
            assert!(log.iter().any(|l| l == c), "{c} not in {log:?}");
        }
        m.sync(Equatorial::new(3.0, -10.0).unwrap()).unwrap();
        let p = m.status().unwrap().position;
        assert!(
            (p.ra_hours - 3.0).abs() < 2.0 / 3600.0 && (p.dec_degrees + 10.0).abs() < 1.0 / 3600.0
        );
    }

    #[test]
    fn the_parked_state_outlives_the_session() {
        let mut m = AmMount::new(simulation::new()).unwrap();
        let ra = (m.exchange_mut().mount.lst(Instant::now()) - 1.0).rem_euclid(24.0);
        m.slew(Equatorial::new(ra, 30.0).unwrap()).unwrap();
        wait_for(&mut m, |s| !s.slewing);
        m.park().unwrap();
        wait_for(&mut m, |s| s.parked);
        let memory = m.memory();

        // the next session starts on a mount at home that does not say it is parked
        let mut m = AmMount::new(simulation::new()).unwrap();
        assert!(!m.status().unwrap().parked);
        m.restore(&memory);
        assert!(m.status().unwrap().parked);
        assert!(m.slew(Equatorial::new(ra, 30.0).unwrap()).is_err());

        // a park the last session left under way finishes as parked
        let mut m = AmMount::new(simulation::new()).unwrap();
        m.restore(&json!({"parked": false, "parking": true}));
        assert!(m.status().unwrap().parked);
        let c = m.capabilities();
        assert!(c.home && !c.home_search && !c.set_home);
    }

    #[test]
    fn rejects_other_mounts() {
        let mut sim = simulation::new();
        sim.extension.model = "LX200GPS".into();
        assert!(AmMount::new(sim).is_err());
    }
}
