//! 10Micron GM-series mounts (GM1000HPS, GM2000HPS, GM3000HPS, GM4000HPS)
//! over their LX200-extended protocol, by TCP (port 3490) or serial.
//!
//! Written from the protocol as INDI's `lx200_10micron` driver uses it,
//! read for behaviour only; needs firmware 2.14.9 or newer for `:Ginfo#`.
//! Every command starts with `#`, which the firmware takes as "discard any
//! partial command". The connection switches the mount to ultra precision
//! (`:U2#`). The mount keeps its own clock and site (from GPS or the
//! hand pad); this driver sets the site but not the time.
//!
//! The HPS mounts have absolute encoders on both axes, so their position
//! is always known, whatever happened to the power or the driver.
use anyhow::{Context, Result, bail, ensure};
use regain_mount::lx200::{Exchange, Reply, Session, commands};
use regain_mount::{
    Capabilities, Equatorial, GuideDirection, Identity, Mount, PierSide, PositionState, Site,
    Status,
};
use std::time::{Duration, Instant};

pub mod simulation;
pub mod worker;

/// The mount's command port.
pub const TCP_PORT: u16 = 3490;
pub const BAUD: u32 = 9600;
pub const TIMEOUT: Duration = Duration::from_secs(3);

/// What `:Gstat#` (and `:Ginfo#`'s seventh field) reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gstat {
    Tracking,
    Stopped,
    Parking,
    Unparking,
    SlewingToHome,
    Parked,
    SlewingOrStopping,
    NotTracking,
    MotorsTooCold,
    TrackingOutsideLimits,
    FollowingSatellite,
    NeedsUserOk,
    Unknown,
    Error,
}
impl Gstat {
    pub fn from_code(code: i32) -> Self {
        match code {
            0 => Self::Tracking,
            1 => Self::Stopped,
            2 => Self::Parking,
            3 => Self::Unparking,
            4 => Self::SlewingToHome,
            5 => Self::Parked,
            6 => Self::SlewingOrStopping,
            7 => Self::NotTracking,
            8 => Self::MotorsTooCold,
            9 => Self::TrackingOutsideLimits,
            10 => Self::FollowingSatellite,
            11 => Self::NeedsUserOk,
            99 => Self::Error,
            _ => Self::Unknown,
        }
    }
    /// A condition that stops the mount until someone acts.
    pub fn problem(self) -> Option<&'static str> {
        match self {
            Self::MotorsTooCold => Some("The mount reports its motors are too cold"),
            Self::NeedsUserOk => Some("The mount needs confirmation at its hand pad"),
            Self::Error => Some("The mount reports an error"),
            Self::TrackingOutsideLimits => Some("The mount is tracking outside its limits"),
            _ => None,
        }
    }
}

/// `:Ginfo#`'s fields that this driver uses.
#[derive(Debug, Clone, PartialEq)]
pub struct Info {
    pub position: Equatorial,
    pub pier_side: Option<PierSide>,
    pub gstat: Gstat,
    pub slewing: bool,
}

/// Parses `RA,Dec,E|W,Az,Alt,JD,Gstat,Slew[,more]`.
pub fn parse_info(reply: &str) -> Result<Info> {
    let f: Vec<&str> = reply.split(',').collect();
    ensure!(f.len() >= 8, "Invalid :Ginfo# reply {reply:?}");
    let ra: f64 = f[0].trim().parse().context("Invalid right ascension")?;
    let dec: f64 = f[1].trim().parse().context("Invalid declination")?;
    ensure!((0.0..=24.0).contains(&ra), "Invalid right ascension {ra}");
    let pier_side = match f[2].trim() {
        "E" => Some(PierSide::East),
        "W" => Some(PierSide::West),
        _ => None,
    };
    let gstat = Gstat::from_code(f[6].trim().parse().context("Invalid status")?);
    let slewing = match f[7].trim() {
        "0" => false,
        "1" => true,
        v => bail!("Invalid slew flag {v:?}"),
    };
    Ok(Info {
        position: Equatorial::new(ra.rem_euclid(24.0), dec)?,
        pier_side,
        gstat,
        slewing,
    })
}

pub struct GmMount<E: Exchange> {
    session: Session<E>,
    identity: Identity,
    pulse_until: Option<Instant>,
}

/// Whether a `#:GVN#` version, such as `3.1.16`, is 2.14.9 or newer.
/// A version that does not parse is let through: the first `:Ginfo#`
/// still checks the mount.
pub fn firmware_supported(version: &str) -> bool {
    let parts: Vec<u32> = version
        .trim()
        .split('.')
        .map_while(|p| p.trim().parse().ok())
        .collect();
    if parts.len() < 2 {
        return true;
    }
    let v = (parts[0], parts[1], parts.get(2).copied().unwrap_or(0));
    v >= (2, 14, 9)
}

impl<E: Exchange> GmMount<E> {
    pub fn new(exchange: E) -> Result<Self> {
        let mut session = Session::new(exchange);
        let product = session.send("#:GVP#", Reply::Hash)?;
        ensure!(
            product.to_ascii_lowercase().starts_with("10micron") && product.len() <= 32,
            "Not a 10Micron mount: {product:?}"
        );
        let firmware = session.send("#:GVN#", Reply::Hash)?;
        ensure!(
            !firmware.is_empty() && firmware.len() <= 16,
            "Invalid firmware version {firmware:?}"
        );
        // :Ginfo#, which status depends on, arrived in 2.14.9.
        ensure!(
            firmware_supported(&firmware),
            "10Micron firmware {} is too old: 2.14.9 or newer is needed",
            firmware.trim()
        );
        session.send("#:U2#", Reply::None)?;
        let mut mount = Self {
            session,
            identity: Identity {
                model: product.trim().to_owned(),
                firmware: firmware.trim().to_owned(),
            },
            pulse_until: None,
        };
        mount.info()?;
        Ok(mount)
    }

    pub fn fault(&self) -> Option<&str> {
        self.session.fault()
    }

    /// The exchange underneath, for simulators in tests.
    pub fn exchange_mut(&mut self) -> &mut E {
        self.session.inner_mut()
    }

    pub fn info(&mut self) -> Result<Info> {
        let reply = self.session.send("#:Ginfo#", Reply::Hash)?;
        parse_info(&reply).map_err(|e| self.session.latch(format!("{e:#}")))
    }

    fn movable(&mut self) -> Result<()> {
        let info = self.info()?;
        ensure!(
            info.gstat != Gstat::Parked,
            "The mount is parked; unpark it first"
        );
        if let Some(problem) = info.gstat.problem()
            && info.gstat != Gstat::TrackingOutsideLimits
        {
            bail!("{problem}");
        }
        Ok(())
    }
}

impl<E: Exchange> Mount for GmMount<E> {
    fn identity(&self) -> &Identity {
        &self.identity
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            park: true,
            unpark: true,
            home: false,
            home_search: false,
            set_home: false,
            absolute_encoders: true,
            sync: true,
            pulse_guide: true,
            set_guide_rate: false,
            set_site: true,
            set_time: false,
        }
    }

    fn status(&mut self) -> Result<Status> {
        let info = self.info()?;
        let fault = self
            .session
            .fault()
            .map(str::to_owned)
            .or(info.gstat.problem().map(str::to_owned));
        Ok(Status {
            position: info.position,
            position_state: PositionState::Known,
            pier_side: info.pier_side,
            tracking: matches!(
                info.gstat,
                Gstat::Tracking | Gstat::TrackingOutsideLimits | Gstat::FollowingSatellite
            ),
            slewing: info.slewing
                || matches!(
                    info.gstat,
                    Gstat::Parking
                        | Gstat::Unparking
                        | Gstat::SlewingToHome
                        | Gstat::SlewingOrStopping
                ),
            parked: info.gstat == Gstat::Parked,
            at_home: false,
            pulse_guiding: self.pulse_until.is_some_and(|t| Instant::now() < t),
            guide_rate: None,
            fault,
        })
    }

    fn slew(&mut self, target: Equatorial) -> Result<()> {
        self.movable()?;
        commands::set_target(&mut self.session, "#", target, 2, 1)?;
        commands::slew_to_target(&mut self.session, "#")
    }

    fn abort(&mut self) -> Result<()> {
        self.session.stop("#:Q#")
    }

    fn set_tracking(&mut self, enabled: bool) -> Result<()> {
        if enabled {
            self.movable()?;
        }
        self.session
            .send(if enabled { "#:AP#" } else { "#:AL#" }, Reply::None)
            .map(|_| ())
    }

    fn pulse_guide(&mut self, direction: GuideDirection, ms: u32) -> Result<()> {
        commands::pulse(&mut self.session, "#", direction, ms)?;
        self.pulse_until = Some(Instant::now() + Duration::from_millis(u64::from(ms)));
        Ok(())
    }

    fn sync(&mut self, position: Equatorial) -> Result<()> {
        self.movable()?;
        commands::set_target(&mut self.session, "#", position, 2, 1)?;
        let r = self.session.send("#:CM#", Reply::Hash)?;
        ensure!(
            !r.to_ascii_lowercase().contains("fail"),
            "The mount refused the sync: {}",
            r.trim()
        );
        Ok(())
    }

    fn park(&mut self) -> Result<()> {
        self.session.send("#:KA#", Reply::None).map(|_| ())
    }

    fn unpark(&mut self) -> Result<()> {
        self.session.send("#:PO#", Reply::None).map(|_| ())
    }

    fn set_site(&mut self, site: Site) -> Result<()> {
        commands::site(&mut self.session, "#", site)
    }
}

#[cfg(test)]
mod tests {
    use super::simulation::{self, Simulation};
    use super::*;

    fn wait_for(m: &mut GmMount<Simulation>, f: impl Fn(&Status) -> bool) -> Status {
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
    fn firmware_versions() {
        for ok in ["2.14.9", "2.15.8", "3.1.16", "3.4", "10.0.0", "unknown"] {
            assert!(firmware_supported(ok), "{ok}");
        }
        for old in ["2.14.8", "2.9.19", "1.0.0"] {
            assert!(!firmware_supported(old), "{old}");
        }
    }

    #[test]
    fn parses_ginfo() {
        let i = parse_info(
            "12.50000,-45.5000,W,180.0000,+30.0000,2460000.50000000,0,0#".trim_end_matches('#'),
        )
        .unwrap();
        assert_eq!(i.position, Equatorial::new(12.5, -45.5).unwrap());
        assert_eq!(i.pier_side, Some(PierSide::West));
        assert_eq!(i.gstat, Gstat::Tracking);
        assert!(!i.slewing);
        assert!(parse_info("1,2,E,3,4,5,6,1,extra").unwrap().slewing);
        for bad in [
            "",
            "1,2,E,3,4,5,6",
            "x,2,E,3,4,5,0,0",
            "1,2,E,3,4,5,0,2",
            "25,2,E,3,4,5,0,0",
        ] {
            assert!(parse_info(bad).is_err(), "{bad:?}");
        }
        assert!(Gstat::from_code(11).problem().is_some());
    }

    #[test]
    fn slews_guides_syncs_and_parks() {
        let mut m = GmMount::new(simulation::new()).unwrap();
        assert_eq!(m.identity().model, "10micron GM1000HPS");
        assert_eq!(
            m.status().unwrap().position_state,
            PositionState::Known,
            "absolute encoders"
        );
        assert!(m.exchange_mut().log.contains(&"#:U2#".to_string()));
        let ra = (m.exchange_mut().mount.lst(Instant::now()) + 2.0).rem_euclid(24.0);
        let target = Equatorial::new(ra, -5.25).unwrap();
        m.slew(target).unwrap();
        let s = wait_for(&mut m, |s| !s.slewing);
        assert!(s.tracking);
        assert_eq!(s.pier_side, Some(PierSide::West));
        assert!((s.position.dec_degrees + 5.25).abs() < 0.001);
        assert!(
            m.exchange_mut()
                .log
                .iter()
                .any(|c| c.starts_with("#:Sd-05*15:00.0"))
        );
        m.pulse_guide(GuideDirection::South, 200).unwrap();
        assert!(m.status().unwrap().pulse_guiding);
        m.set_tracking(false).unwrap();
        assert!(!m.status().unwrap().tracking);
        m.sync(Equatorial::new(1.0, 1.0).unwrap()).unwrap();
        m.park().unwrap();
        let s = wait_for(&mut m, |s| s.parked);
        assert!(!s.tracking);
        assert!(m.slew(target).is_err());
        m.unpark().unwrap();
        m.set_tracking(true).unwrap();
        assert!(m.status().unwrap().tracking);
        m.exchange_mut().extension.gstat_override = Some(11);
        assert!(m.status().unwrap().fault.unwrap().contains("hand pad"));
        assert!(m.slew(target).is_err());
        assert!(
            m.fault().is_none(),
            "a mount condition is not a session fault"
        );
    }
}
