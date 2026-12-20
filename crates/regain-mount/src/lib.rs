//! Shared parts of PulsarFab regain's native mount drivers.
//!
//! Each vendor protocol lives in its vendor crate (`regain-zwo::mount`,
//! `regain-ioptron`, `regain-skywatcher`, `regain-10micron`) and implements
//! [`Mount`]. This crate holds what they share: the types below, bounded
//! serial and TCP [`link`]s, `#`-terminated [`lx200`] framing, sexagesimal
//! [`angle`] codecs, a time-based simulated mount ([`sim`]) that each
//! vendor simulator speaks its wire protocol over, and the JSON-line
//! [`worker`] that `regain-device VENDOR mount` runs.
//!
//! Safety follows regain's accessory rules. Writes are never retried: a
//! failed or unacknowledged exchange latches a session fault, and further
//! motion is refused until the worker reconnects. Stopping is the
//! exception: [`Mount::abort`] is attempted even after a fault. Slew limits,
//! horizon and meridian limits are the mount firmware's; this crate adds
//! no horizon model. Coordinates are as the mount reports them (JNow for
//! the mounts supported so far).
use anyhow::{Result, bail, ensure};
use serde::{Deserialize, Serialize};

pub mod angle;
pub mod guard;
pub mod link;
pub mod lx200;
pub mod lx200sim;
pub mod sim;
pub mod worker;

/// The longest guide pulse a driver accepts, in milliseconds.
pub const MAX_PULSE_MS: u32 = 9_999;

/// Right ascension in hours and declination in degrees.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Equatorial {
    pub ra_hours: f64,
    pub dec_degrees: f64,
}
impl Equatorial {
    /// Checked coordinates: RA in [0, 24) hours, Dec in [-90, 90] degrees.
    pub fn new(ra_hours: f64, dec_degrees: f64) -> Result<Self> {
        ensure!(
            ra_hours.is_finite() && (0.0..24.0).contains(&ra_hours),
            "Right ascension must be in [0, 24) hours"
        );
        ensure!(
            dec_degrees.is_finite() && (-90.0..=90.0).contains(&dec_degrees),
            "Declination must be in [-90, 90] degrees"
        );
        Ok(Self {
            ra_hours,
            dec_degrees,
        })
    }

    /// The angle between two positions on the sky, in degrees.
    pub fn separation(self, other: Self) -> f64 {
        let (a, b) = (
            self.dec_degrees.to_radians(),
            other.dec_degrees.to_radians(),
        );
        let dra = ((self.ra_hours - other.ra_hours) * 15.0).to_radians();
        // haversine, which stays accurate for small angles
        let h = ((b - a) / 2.0).sin().powi(2) + a.cos() * b.cos() * (dra / 2.0).sin().powi(2);
        (2.0 * h.sqrt().min(1.0).asin()).to_degrees()
    }
}

/// The observing site, as the mount uses it for its pointing model.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Site {
    /// Degrees, north positive.
    pub latitude: f64,
    /// Degrees, east positive.
    pub longitude: f64,
}
impl Site {
    pub fn new(latitude: f64, longitude: f64) -> Result<Self> {
        ensure!(
            latitude.is_finite() && (-90.0..=90.0).contains(&latitude),
            "Latitude must be in [-90, 90] degrees"
        );
        ensure!(
            longitude.is_finite() && (-180.0..=180.0).contains(&longitude),
            "Longitude must be in [-180, 180] degrees"
        );
        Ok(Self {
            latitude,
            longitude,
        })
    }
}

/// Which side of the pier the telescope is on, ASCOM's convention: East
/// means pointing west of the meridian (normal side, counterweight down).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PierSide {
    East,
    West,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GuideDirection {
    North,
    South,
    East,
    West,
}
impl GuideDirection {
    pub fn parse(s: &str) -> Result<Self> {
        Ok(match s.to_ascii_lowercase().as_str() {
            "north" | "n" => Self::North,
            "south" | "s" => Self::South,
            "east" | "e" => Self::East,
            "west" | "w" => Self::West,
            _ => bail!("Guide direction must be north, south, east or west"),
        })
    }
    /// The LX200 letter: n, s, e or w.
    pub fn letter(self) -> char {
        match self {
            Self::North => 'n',
            Self::South => 's',
            Self::East => 'e',
            Self::West => 'w',
        }
    }
}

/// How far a mount's reported position can be trusted.
///
/// Most mounts count motor steps from where they were when they powered
/// on, and take that place as home. If the mount powers on anywhere else
/// (power lost during a slew, a mount moved by hand), every position it
/// reports afterwards is wrong, and slews go to the wrong place.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PositionState {
    /// Measured: the mount has absolute encoders, or found home with its
    /// home sensors since it powered on.
    Known,
    /// Counted from where the mount was when it powered on, taken to be
    /// home. Right if the mount was at home then.
    #[default]
    Assumed,
    /// The mount lost its count away from home. Motion is refused until
    /// it searches for home, or is put at home by hand and told so.
    Unknown,
}

/// What a mount reports.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Status {
    pub position: Equatorial,
    /// How far `position` can be trusted. Drivers report [`Known`] for
    /// absolute encoders and [`Assumed`] otherwise; the worker's
    /// [`guard`] lowers it to [`Unknown`] when the mount lost its count,
    /// and raises it to [`Known`] after a home search.
    ///
    /// [`Known`]: PositionState::Known
    /// [`Assumed`]: PositionState::Assumed
    /// [`Unknown`]: PositionState::Unknown
    pub position_state: PositionState,
    pub pier_side: Option<PierSide>,
    pub tracking: bool,
    pub slewing: bool,
    pub parked: bool,
    pub at_home: bool,
    /// A guide pulse is still running, by the driver's own clock.
    pub pulse_guiding: bool,
    /// The guide rate as a fraction of sidereal, when the mount reports it.
    pub guide_rate: Option<f64>,
    /// A latched session fault; motion is refused until reconnecting.
    pub fault: Option<String>,
}

/// What a driver can do beyond the basics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
pub struct Capabilities {
    pub park: bool,
    pub unpark: bool,
    /// Slews to the home position the mount already knows.
    pub home: bool,
    /// Searches for home with home sensors, which re-establishes the
    /// mount's position.
    pub home_search: bool,
    /// Takes the mount's present position as home, for a mount put at
    /// home by hand.
    pub set_home: bool,
    /// The axes carry absolute encoders: the position is always known.
    pub absolute_encoders: bool,
    pub sync: bool,
    pub pulse_guide: bool,
    pub set_guide_rate: bool,
    pub set_site: bool,
    pub set_time: bool,
}

/// Who the mount says it is.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Identity {
    pub model: String,
    pub firmware: String,
}

/// A connected mount. Every motion call returns once the mount has
/// accepted the command; poll [`Mount::status`] for completion.
pub trait Mount: Send {
    fn identity(&self) -> &Identity;
    /// Called between requests, about twice a second, for drivers that
    /// run motion themselves (finishing a Sky-Watcher slew, say).
    fn poll(&mut self) {}
    fn capabilities(&self) -> Capabilities;
    fn status(&mut self) -> Result<Status>;
    fn slew(&mut self, target: Equatorial) -> Result<()>;
    /// Stops slews and manual motion. Attempted even after a fault.
    fn abort(&mut self) -> Result<()>;
    fn set_tracking(&mut self, enabled: bool) -> Result<()>;
    /// Runs a guide pulse of at most [`MAX_PULSE_MS`]. Mounts with a pulse
    /// command return once it has started; mounts without one (Sky-Watcher)
    /// return when it has ended. [`Status::pulse_guiding`] tells which.
    fn pulse_guide(&mut self, direction: GuideDirection, ms: u32) -> Result<()>;
    fn sync(&mut self, _position: Equatorial) -> Result<()> {
        bail!("This mount cannot sync")
    }
    /// The guide rate as a fraction of sidereal.
    fn set_guide_rate(&mut self, _rate: f64) -> Result<()> {
        bail!("This mount cannot set its guide rate")
    }
    fn park(&mut self) -> Result<()> {
        bail!("This mount cannot park")
    }
    fn unpark(&mut self) -> Result<()> {
        bail!("This mount cannot unpark")
    }
    /// Slews to the home position the mount already knows.
    fn find_home(&mut self) -> Result<()> {
        bail!("This mount cannot find home")
    }
    /// Searches for home with the mount's home sensors, which sets its
    /// position. Poll [`Mount::status`]: it reports slewing while the
    /// search runs, and a [`PositionState::Known`] position once it has
    /// found home.
    fn search_home(&mut self) -> Result<()> {
        bail!("This mount has no home sensors to search with")
    }
    /// Takes the present position as home: for a mount that has been put
    /// at its home position by hand (counterweight down, pointing at the
    /// pole).
    fn set_home_here(&mut self) -> Result<()> {
        bail!("This mount cannot take its position as home")
    }
    /// Accepts the mount's present position as right, after its own homing
    /// (a hand controller or vendor app) or a plate solve showed it so.
    /// Only the worker's [`guard`] keeps a position state to clear.
    fn confirm_position(&mut self) -> Result<()> {
        bail!("Only the mount worker keeps a position state to confirm")
    }
    /// Whether the controller lost power, and with it its count, since it
    /// was last connected, for drivers that can tell. `None` leaves it to
    /// the [`guard`]'s check.
    fn power_cycled(&self) -> Option<bool> {
        None
    }
    /// What the driver keeps from one session to the next (a sync offset,
    /// a parked state the mount does not report), saved by the worker.
    fn memory(&self) -> serde_json::Value {
        serde_json::Value::Null
    }
    /// Takes back what [`Mount::memory`] returned in an earlier session,
    /// once, right after connecting.
    fn restore(&mut self, _memory: &serde_json::Value) {}
    fn set_site(&mut self, _site: Site) -> Result<()> {
        bail!("This mount does not take a site")
    }
    /// Sets the mount's clock: Unix seconds (UTC) and the local offset
    /// from UTC in hours.
    fn set_time(&mut self, _unix_seconds: i64, _utc_offset_hours: f64) -> Result<()> {
        bail!("This mount does not take the time")
    }
}

/// Civil date and time from Unix seconds and an offset from UTC in hours:
/// (year, month, day, hour, minute, second).
pub fn civil(unix_seconds: i64, utc_offset_hours: f64) -> (i64, u32, u32, u32, u32, u32) {
    let t = unix_seconds + (utc_offset_hours * 3600.0).round() as i64;
    let days = t.div_euclid(86_400);
    let secs = t.rem_euclid(86_400) as u32;
    // Howard Hinnant's days-to-civil
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day, secs / 3600, secs / 60 % 60, secs % 60)
}

/// Local apparent sidereal time in hours, near enough for pointing (the
/// GMST polynomial; nutation is ignored), from Unix seconds and an east
/// longitude in degrees.
pub fn local_sidereal_time(unix_seconds: f64, longitude: f64) -> f64 {
    let days = unix_seconds / 86_400.0 - 10_957.5; // since J2000.0
    (18.697_374_558 + 24.065_709_824_419_08 * days + longitude / 15.0).rem_euclid(24.0)
}

/// Checks a pulse before it is sent.
pub fn check_pulse(ms: u32) -> Result<()> {
    ensure!(
        (1..=MAX_PULSE_MS).contains(&ms),
        "Guide pulses must be 1 to {MAX_PULSE_MS} ms"
    );
    Ok(())
}

/// Checks a guide rate, as a fraction of sidereal.
pub fn check_guide_rate(rate: f64) -> Result<()> {
    ensure!(
        rate.is_finite() && (0.1..=1.0).contains(&rate),
        "Guide rate must be 0.1 to 1.0 times sidereal"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn values_are_checked() {
        assert!(Equatorial::new(23.99, -90.0).is_ok());
        for (ra, dec) in [(24.0, 0.0), (-0.1, 0.0), (1.0, 90.1), (f64::NAN, 0.0)] {
            assert!(Equatorial::new(ra, dec).is_err(), "{ra} {dec}");
        }
        assert!(Site::new(51.5, -0.1).is_ok());
        assert!(Site::new(91.0, 0.0).is_err());
        assert!(check_pulse(0).is_err() && check_pulse(10_000).is_err());
        assert!(check_pulse(1).is_ok() && check_pulse(9_999).is_ok());
        assert!(check_guide_rate(0.5).is_ok() && check_guide_rate(1.5).is_err());
        assert_eq!(GuideDirection::parse("W").unwrap(), GuideDirection::West);
        assert_eq!(GuideDirection::South.letter(), 's');
        assert!(GuideDirection::parse("up").is_err());
        assert_eq!(civil(0, 0.0), (1970, 1, 1, 0, 0, 0));
        // GMST at J2000.0 is 18.697 h; at 2025-01-01 0h UT it is 6.7266 h (6h43m36s)
        assert!((local_sidereal_time(946_728_000.0, 0.0) - 18.697_374_558).abs() < 1e-9);
        assert!((local_sidereal_time(1_735_689_600.0, 0.0) - 6.7266).abs() < 0.001);
        assert!((local_sidereal_time(1_735_689_600.0, -75.0) - 1.7266).abs() < 0.001);
        assert_eq!(civil(1_766_102_400, 0.0), (2025, 12, 19, 0, 0, 0));
        assert_eq!(civil(1_766_102_400, -8.0), (2025, 12, 18, 16, 0, 0));
        assert_eq!(civil(951_782_400, 0.0), (2000, 2, 29, 0, 0, 0));
    }
}
