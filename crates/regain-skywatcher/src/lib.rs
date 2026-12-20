//! Sky-Watcher equatorial mounts (EQ6-R, HEQ5, EQ8, AZ-EQ6 in EQ mode and
//! the rest of the family) through their motor controller protocol, by
//! EQMOD cable, the mount's USB port or a serial bridge.
//!
//! The motor controller knows only encoder steps, so this driver does what
//! a hand controller or EQMOD does: it turns steps into hour angle and
//! declination with the computer's clock and the site, runs slews and
//! starts tracking, and times guide pulses itself by changing axis rates.
//! Behaviour was read from Green Swamp Server and INDI's `skywatcherAPI`
//! for reference only; no code is taken from either.
//!
//! The axes start where the mount was powered on: the home position, with
//! the counterweight down and the telescope at the pole. Sync is an offset
//! held by this driver, and park returns to the power-on position; both
//! are lost when the driver disconnects. Pulse guiding blocks for the
//! pulse.
use anyhow::{Context, Result, bail, ensure};
use regain_mount::{
    Capabilities, Equatorial, GuideDirection, Identity, Mount, PierSide, PositionState, Site,
    Status, check_guide_rate, check_pulse, local_sidereal_time, sim::SIDEREAL_ARCSEC_PER_SECOND,
};
use serde_json::{Value, json};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub mod protocol;
pub mod simulation;
pub mod wire;
pub mod worker;

use protocol::{DEC, Motor, RA, ZERO, hex24, parse_status, parse24};

/// The EQMOD cable rate; mounts with a built-in USB port use 115200.
pub const BAUD: u32 = 9600;
const SIDEREAL_DEG_PER_SECOND: f64 = SIDEREAL_ARCSEC_PER_SECOND / 3600.0;
/// Corrective gotos after a slew, for the sky's turn while the axes moved
/// or stood waiting for tracking to start.
const MAX_CORRECTIONS: u8 = 8;
/// How close a slew must end, in degrees on either axis.
const SLEW_TOLERANCE: f64 = 1.0 / 3600.0;
/// The longest a corrective goto is waited for before tracking starts;
/// a longer one is left to the polls.
const CORRECTION_WAIT: Duration = Duration::from_secs(3);

/// Mechanical axis angles in degrees: zero is the power-on home position.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Axes {
    pub ra: f64,
    pub dec: f64,
}

/// Axis angles to sky. In the north the RA axis turns forward to track and
/// a positive Dec axis angle is the normal side (ASCOM's pier East, the
/// telescope looking west); the south mirrors both.
pub fn to_sky(axes: Axes, lst: f64, north: bool) -> (Equatorial, PierSide) {
    let s = if north { 1.0 } else { -1.0 };
    let normal = axes.dec >= 0.0;
    let dec = s * (90.0 - axes.dec.abs()).clamp(-90.0, 90.0);
    let ha = s * axes.ra / 15.0 + if normal { 6.0 } else { -6.0 };
    let side = if normal {
        PierSide::East
    } else {
        PierSide::West
    };
    (
        Equatorial {
            ra_hours: (lst - ha).rem_euclid(24.0),
            dec_degrees: dec,
        },
        side,
    )
}

/// Sky to axis angles, on the side that keeps the counterweight below the
/// RA axis: the normal side for positive hour angles.
pub fn to_axes(target: Equatorial, lst: f64, north: bool) -> Axes {
    let s = if north { 1.0 } else { -1.0 };
    let ha = (lst - target.ra_hours + 12.0).rem_euclid(24.0) - 12.0;
    let d = 90.0 - s * target.dec_degrees;
    if ha >= 0.0 {
        Axes {
            ra: s * (ha - 6.0) * 15.0,
            dec: d,
        }
    } else {
        Axes {
            ra: s * (ha + 6.0) * 15.0,
            dec: -d,
        }
    }
}

fn unix_now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Goal {
    Track(Equatorial),
    Park,
    Home,
}

#[derive(Debug, Clone, Copy)]
struct Slewing {
    goal: Goal,
    /// Corrective gotos made toward the goal.
    corrections: u8,
    /// The axes have arrived and RA is tracking; the pointing is checked
    /// at the next poll.
    checking: bool,
}

pub struct SkyWatcher<M: Motor> {
    motor: M,
    fault: Option<String>,
    identity: Identity,
    cpr: [u32; 2],
    timer: u32,
    site: Site,
    guide_rate: f64,
    /// Sync offset: RA hours and Dec degrees added to the axes' sky.
    offset: (f64, f64),
    slew: Option<Slewing>,
    tracking: bool,
    parked: bool,
    pulse_until: Option<Instant>,
    /// The controller had not been initialized when this session opened:
    /// it powered on since the last session, and counts from where it
    /// stood then.
    power_cycled: bool,
}

impl<M: Motor> SkyWatcher<M> {
    /// Identifies the controller, reads its gearing and initializes both
    /// axes (which moves nothing).
    ///
    /// A controller already initialized has kept its count since an earlier
    /// session: its tracking is taken up, and a goto the earlier driver left
    /// running is stopped, since this session knows nothing of its target.
    /// One not yet initialized has powered on since, and counts from where
    /// it stood then as home ([`Mount::power_cycled`]).
    pub fn new(motor: M, site: Site) -> Result<Self> {
        let mut m = Self {
            motor,
            fault: None,
            identity: Identity {
                model: String::new(),
                firmware: String::new(),
            },
            cpr: [0; 2],
            timer: 0,
            site,
            guide_rate: 0.5,
            offset: (0.0, 0.0),
            slew: None,
            tracking: false,
            parked: false,
            pulse_until: None,
            power_cycled: true,
        };
        let version = m.cmd('e', RA, "")?;
        ensure!(
            version.len() == 6,
            "Not a Sky-Watcher motor controller: {version:?}"
        );
        let b = |i: usize| u8::from_str_radix(&version[i..i + 2], 16).unwrap_or(0xff);
        let code = b(4);
        ensure!(
            code < 0x80,
            "Sky-Watcher alt-azimuth mounts (code {code:#04x}) are not supported"
        );
        m.identity = Identity {
            model: format!(
                "Sky-Watcher {}",
                protocol::model_name(code).unwrap_or("equatorial mount")
            ),
            firmware: format!("{:X}.{:02X}", b(0), b(2)),
        };
        for (i, axis) in [RA, DEC].into_iter().enumerate() {
            let cpr = parse24(&m.cmd('a', axis, "")?)?;
            ensure!(cpr > 100_000, "Invalid steps per revolution {cpr}");
            m.cpr[i] = cpr;
        }
        m.timer = parse24(&m.cmd('b', RA, "")?)?;
        ensure!(m.timer > 0, "Invalid timer frequency");
        let before = [
            parse_status(&m.cmd('f', RA, "")?)?,
            parse_status(&m.cmd('f', DEC, "")?)?,
        ];
        m.power_cycled = !before.iter().all(|s| s.initialized);
        m.cmd('F', RA, "")?;
        m.cmd('F', DEC, "")?;
        if !m.power_cycled {
            for (axis, s) in [RA, DEC].into_iter().zip(before) {
                if s.running && !s.tracking_mode {
                    m.stop_axis(axis, false)?;
                }
            }
            let ra = before[0];
            m.tracking = ra.running && ra.tracking_mode;
        }
        Ok(m)
    }

    /// The motor underneath, given back, for simulators in tests.
    pub fn into_motor(self) -> M {
        self.motor
    }

    pub fn fault(&self) -> Option<&str> {
        self.fault.as_deref()
    }

    /// The motor underneath, for simulators in tests.
    pub fn motor_mut(&mut self) -> &mut M {
        &mut self.motor
    }

    fn cmd(&mut self, command: char, axis: u8, data: &str) -> Result<String> {
        if let Some(f) = &self.fault {
            bail!("Session fault; reconnect after inspecting the mount: {f}");
        }
        self.motor.talk(command, axis, data).inspect_err(|e| {
            self.fault = Some(format!("{e:#}"));
        })
    }

    fn index(axis: u8) -> usize {
        usize::from(axis - 1)
    }

    fn angle(&mut self, axis: u8) -> Result<f64> {
        let steps = parse24(&self.cmd('j', axis, "")?)?;
        Ok((f64::from(steps) - f64::from(ZERO)) * 360.0 / f64::from(self.cpr[Self::index(axis)]))
    }

    fn axes(&mut self) -> Result<Axes> {
        Ok(Axes {
            ra: self.angle(RA)?,
            dec: self.angle(DEC)?,
        })
    }

    fn running(&mut self, axis: u8) -> Result<bool> {
        Ok(parse_status(&self.cmd('f', axis, "")?)?.running)
    }

    fn lst(&self) -> f64 {
        local_sidereal_time(unix_now(), self.site.longitude)
    }

    fn north(&self) -> bool {
        self.site.latitude >= 0.0
    }

    fn sky(&mut self) -> Result<(Equatorial, PierSide, Axes)> {
        let axes = self.axes()?;
        let (raw, side) = to_sky(axes, self.lst(), self.north());
        let ra = (raw.ra_hours + self.offset.0).rem_euclid(24.0);
        let dec = (raw.dec_degrees + self.offset.1).clamp(-90.0, 90.0);
        Ok((Equatorial::new(ra, dec)?, side, axes))
    }

    /// Stops an axis and waits for it, as mode changes need.
    fn stop_axis(&mut self, axis: u8, instant: bool) -> Result<()> {
        self.cmd(if instant { 'L' } else { 'K' }, axis, "")?;
        let end = Instant::now() + Duration::from_secs(5);
        while self.running(axis)? {
            ensure!(Instant::now() < end, "Axis {axis} did not stop");
            std::thread::sleep(Duration::from_millis(20));
        }
        Ok(())
    }

    fn goto_axis(&mut self, axis: u8, degrees: f64) -> Result<()> {
        self.stop_axis(axis, false)?;
        let cpr = f64::from(self.cpr[Self::index(axis)]);
        let now = parse24(&self.cmd('j', axis, "")?)?;
        let target = (f64::from(ZERO) + degrees * cpr / 360.0).round();
        ensure!(
            (0.0..16_777_216.0).contains(&target),
            "Axis target out of range"
        );
        let delta = target as i64 - i64::from(now);
        if delta == 0 {
            return Ok(());
        }
        let magnitude = delta.unsigned_abs() as u32;
        self.cmd('G', axis, if delta > 0 { "00" } else { "01" })?;
        self.cmd('H', axis, &hex24(magnitude))?;
        self.cmd('M', axis, &hex24(magnitude.min(3500)))?;
        self.cmd('J', axis, "")?;
        Ok(())
    }

    /// Runs an axis in tracking mode at `deg_per_sec` (negative for
    /// reverse). A zero rate stops it.
    fn run_axis(&mut self, axis: u8, deg_per_sec: f64) -> Result<()> {
        if deg_per_sec == 0.0 {
            return self.stop_axis(axis, false);
        }
        let steps_per_sec = f64::from(self.cpr[Self::index(axis)]) * deg_per_sec.abs() / 360.0;
        let period = (f64::from(self.timer) / steps_per_sec)
            .round()
            .clamp(1.0, 16_777_215.0);
        let status = parse_status(&self.cmd('f', axis, "")?)?;
        let reverse = deg_per_sec < 0.0;
        if status.running && status.tracking_mode && status.reverse == reverse {
            // a running tracking axis takes a new rate without stopping
            self.cmd('I', axis, &hex24(period as u32))?;
            return Ok(());
        }
        self.stop_axis(axis, false)?;
        self.cmd('G', axis, if reverse { "11" } else { "10" })?;
        self.cmd('I', axis, &hex24(period as u32))?;
        self.cmd('J', axis, "")?;
        Ok(())
    }

    fn tracking_rate(&self) -> f64 {
        if self.north() {
            SIDEREAL_DEG_PER_SECOND
        } else {
            -SIDEREAL_DEG_PER_SECOND
        }
    }

    fn start_slew(&mut self, goal: Goal) -> Result<()> {
        let axes = match goal {
            Goal::Track(raw) => to_axes(raw, self.lst(), self.north()),
            Goal::Park | Goal::Home => Axes { ra: 0.0, dec: 0.0 },
        };
        self.tracking = false;
        self.goto_axis(RA, axes.ra)?;
        self.goto_axis(DEC, axes.dec)?;
        self.slew = Some(Slewing {
            goal,
            corrections: 0,
            checking: false,
        });
        Ok(())
    }

    fn refuse_when_parked(&self) -> Result<()> {
        ensure!(!self.parked, "The mount is parked; unpark it first");
        Ok(())
    }

    fn refuse_when_slewing(&self) -> Result<()> {
        ensure!(self.slew.is_none(), "The mount is slewing");
        Ok(())
    }

    /// Advances a slew. When the axes arrive, RA starts tracking and the
    /// pointing is checked at the next poll: the sky turned while the axes
    /// moved and while they stood waiting for that poll, but once RA
    /// tracks the error no longer grows, so it can be measured however late
    /// the poll comes. A slew off by more than the tolerance is corrected
    /// with a short goto, waited for here so that tracking starts the
    /// moment it ends, and checked again.
    fn advance(&mut self) -> Result<()> {
        let Some(slewing) = self.slew else {
            return Ok(());
        };
        if self.running(DEC)? || (!slewing.checking && self.running(RA)?) {
            return Ok(());
        }
        match slewing.goal {
            Goal::Track(raw) => {
                if !slewing.checking {
                    self.run_axis(RA, self.tracking_rate())?;
                    self.slew = Some(Slewing {
                        checking: true,
                        ..slewing
                    });
                    return Ok(());
                }
                let want = to_axes(raw, self.lst(), self.north());
                let have = self.axes()?;
                let off = (want.ra - have.ra).abs().max((want.dec - have.dec).abs());
                if slewing.corrections < MAX_CORRECTIONS && off > SLEW_TOLERANCE {
                    self.goto_axis(RA, want.ra)?;
                    self.goto_axis(DEC, want.dec)?;
                    let corrections = slewing.corrections + 1;
                    let end = Instant::now() + CORRECTION_WAIT;
                    while self.running(RA)? || self.running(DEC)? {
                        if Instant::now() >= end {
                            self.slew = Some(Slewing {
                                goal: slewing.goal,
                                corrections,
                                checking: false,
                            });
                            return Ok(());
                        }
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    self.run_axis(RA, self.tracking_rate())?;
                    self.slew = Some(Slewing {
                        goal: slewing.goal,
                        corrections,
                        checking: true,
                    });
                    return Ok(());
                }
                self.slew = None;
                self.tracking = true;
            }
            Goal::Park => {
                self.slew = None;
                self.parked = true;
            }
            Goal::Home => self.slew = None,
        }
        Ok(())
    }
}

impl<M: Motor> Mount for SkyWatcher<M> {
    fn identity(&self) -> &Identity {
        &self.identity
    }

    fn poll(&mut self) {
        if self.fault.is_none() {
            let _ = self.advance();
        }
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            park: true,
            unpark: true,
            home: true,
            // the EQ8, AZ-EQ6 and AZ-EQ5 have home index sensors, not yet used
            home_search: false,
            set_home: true,
            sync: true,
            pulse_guide: true,
            set_guide_rate: true,
            set_site: true,
            set_time: false,
        }
    }

    fn status(&mut self) -> Result<Status> {
        self.advance()?;
        let (position, side, axes) = self.sky()?;
        let at_home = self.slew.is_none() && axes.ra.abs() < 0.01 && axes.dec.abs() < 0.01;
        Ok(Status {
            position,
            position_state: PositionState::Assumed,
            pier_side: Some(side),
            tracking: self.tracking,
            slewing: self.slew.is_some(),
            parked: self.parked,
            at_home,
            pulse_guiding: self.pulse_until.is_some_and(|t| Instant::now() < t),
            guide_rate: Some(self.guide_rate),
            fault: self.fault.clone(),
        })
    }

    fn slew(&mut self, target: Equatorial) -> Result<()> {
        self.refuse_when_parked()?;
        let raw = Equatorial::new(
            (target.ra_hours - self.offset.0).rem_euclid(24.0),
            (target.dec_degrees - self.offset.1).clamp(-90.0, 90.0),
        )?;
        self.start_slew(Goal::Track(raw))
    }

    fn abort(&mut self) -> Result<()> {
        self.slew = None;
        self.tracking = false;
        // stops go out even after a fault
        let ra = self.motor.talk('L', RA, "");
        let dec = self.motor.talk('L', DEC, "");
        ra.and(dec).map(|_| ())
    }

    fn set_tracking(&mut self, enabled: bool) -> Result<()> {
        self.refuse_when_slewing()?;
        if enabled {
            self.refuse_when_parked()?;
            self.run_axis(RA, self.tracking_rate())?;
        } else {
            self.stop_axis(RA, false)?;
        }
        self.tracking = enabled;
        Ok(())
    }

    fn pulse_guide(&mut self, direction: GuideDirection, ms: u32) -> Result<()> {
        check_pulse(ms)?;
        self.refuse_when_parked()?;
        self.refuse_when_slewing()?;
        let g = self.guide_rate * SIDEREAL_DEG_PER_SECOND;
        let s = if self.north() { 1.0 } else { -1.0 };
        let length = Duration::from_millis(u64::from(ms));
        self.pulse_until = Some(Instant::now() + length);
        match direction {
            GuideDirection::West | GuideDirection::East => {
                // west lowers RA: the hour angle, and so the axis, runs ahead
                let push = if direction == GuideDirection::West {
                    g
                } else {
                    -g
                };
                let base = if self.tracking {
                    self.tracking_rate()
                } else {
                    0.0
                };
                self.run_axis(RA, base + s * push)?;
                std::thread::sleep(length);
                self.run_axis(RA, base)?;
            }
            GuideDirection::North | GuideDirection::South => {
                let normal = self.angle(DEC)? >= 0.0;
                // north raises Dec: the axis angle falls on the normal side
                let mut rate = if normal { -g } else { g } * s;
                if direction == GuideDirection::South {
                    rate = -rate;
                }
                self.run_axis(DEC, rate)?;
                std::thread::sleep(length);
                self.stop_axis(DEC, false)?;
            }
        }
        Ok(())
    }

    fn sync(&mut self, position: Equatorial) -> Result<()> {
        self.refuse_when_parked()?;
        self.refuse_when_slewing()?;
        let axes = self.axes()?;
        let (raw, _) = to_sky(axes, self.lst(), self.north());
        let dra = (position.ra_hours - raw.ra_hours + 12.0).rem_euclid(24.0) - 12.0;
        let ddec = position.dec_degrees - raw.dec_degrees;
        ensure!(
            dra.abs() < 1.0 && ddec.abs() < 15.0,
            "Sync is more than 15 degrees from where the mount points; check the site and clock"
        );
        self.offset = (dra, ddec);
        Ok(())
    }

    fn set_guide_rate(&mut self, rate: f64) -> Result<()> {
        check_guide_rate(rate)?;
        self.guide_rate = rate;
        Ok(())
    }

    fn park(&mut self) -> Result<()> {
        self.start_slew(Goal::Park)
    }

    fn unpark(&mut self) -> Result<()> {
        self.parked = false;
        Ok(())
    }

    fn find_home(&mut self) -> Result<()> {
        self.refuse_when_parked()?;
        self.start_slew(Goal::Home)
    }

    fn set_site(&mut self, site: Site) -> Result<()> {
        self.refuse_when_slewing()?;
        self.site = site;
        Ok(())
    }

    /// Sets both axes' counts to the power-on value, which is home, and
    /// clears the sync offset, which was measured from the old count.
    fn set_home_here(&mut self) -> Result<()> {
        self.refuse_when_slewing()?;
        self.stop_axis(RA, false)?;
        self.stop_axis(DEC, false)?;
        self.tracking = false;
        self.cmd('E', RA, &hex24(ZERO))?;
        self.cmd('E', DEC, &hex24(ZERO))?;
        self.offset = (0.0, 0.0);
        Ok(())
    }

    fn power_cycled(&self) -> Option<bool> {
        Some(self.power_cycled)
    }

    fn memory(&self) -> Value {
        json!({"offset": [self.offset.0, self.offset.1], "parked": self.parked})
    }

    /// The parked state always comes back: park is home, where a
    /// power-on count starts. The sync offset comes back only when the
    /// controller kept its count.
    fn restore(&mut self, memory: &Value) {
        self.parked = memory["parked"] == true;
        let ra = memory["offset"][0].as_f64().filter(|v| v.abs() < 1.0);
        let dec = memory["offset"][1].as_f64().filter(|v| v.abs() < 15.0);
        if !self.power_cycled
            && let (Some(ra), Some(dec)) = (ra, dec)
        {
            self.offset = (ra, dec);
        }
    }
}

/// Opens a controller from a worker's arguments.
pub fn site_or_default(site: Option<Site>) -> Result<Site> {
    site.context("Give the site with --site LAT,LON: the motor controller does not keep one")
}

#[cfg(test)]
mod tests {
    use super::simulation::{self, Simulation};
    use super::*;

    #[test]
    fn geometry_round_trips_on_both_sides_and_hemispheres() {
        for north in [true, false] {
            for (ra, dec) in [
                (1.0, 20.0),
                (5.9, -30.0),
                (8.0, 80.0),
                (11.5, 0.0),
                (0.2, -89.0),
            ] {
                let lst = 6.0;
                let t = Equatorial::new(ra, if north { dec } else { -dec }).unwrap();
                let axes = to_axes(t, lst, north);
                assert!(axes.ra.abs() <= 90.0 + 1e-9, "counterweight up: {axes:?}");
                let (back, side) = to_sky(axes, lst, north);
                assert!(
                    (back.ra_hours - ra).abs() < 1e-9,
                    "{north} {ra} {dec} {back:?}"
                );
                assert!((back.dec_degrees - t.dec_degrees).abs() < 1e-9);
                let ha = (lst - ra + 12.0f64).rem_euclid(24.0) - 12.0;
                assert_eq!(
                    side,
                    if ha >= 0.0 {
                        PierSide::East
                    } else {
                        PierSide::West
                    }
                );
            }
        }
        let (home, _) = to_sky(Axes { ra: 0.0, dec: 0.0 }, 3.0, true);
        assert_eq!(home.dec_degrees, 90.0);
    }

    fn mount(site: Site) -> SkyWatcher<Simulation> {
        SkyWatcher::new(simulation::new(), site).unwrap()
    }

    fn settle(m: &mut SkyWatcher<Simulation>) -> Status {
        let end = Instant::now() + Duration::from_secs(10);
        loop {
            let s = m.status().unwrap();
            if !s.slewing {
                return s;
            }
            assert!(Instant::now() < end, "slew did not end: {s:?}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn arcsec(a: f64, b: f64) -> f64 {
        (a - b).abs() * 3600.0
    }

    #[test]
    fn slews_track_and_hold() {
        for site in [
            Site::new(40.0, -75.0).unwrap(),
            Site::new(-33.9, 151.2).unwrap(),
        ] {
            let mut m = mount(site);
            assert_eq!(m.identity().model, "Sky-Watcher EQ6-R Pro");
            let s = m.status().unwrap();
            assert!(s.at_home && !s.tracking);
            let ra = (m.lst() + 2.0).rem_euclid(24.0);
            let dec = if site.latitude > 0.0 { 35.0 } else { -35.0 };
            m.slew(Equatorial::new(ra, dec).unwrap()).unwrap();
            let s = settle(&mut m);
            assert!(s.tracking && !s.at_home);
            assert_eq!(s.pier_side, Some(PierSide::West), "east of the meridian");
            assert!(arcsec(s.position.ra_hours * 15.0, ra * 15.0) < 2.0, "{s:?}");
            assert!(arcsec(s.position.dec_degrees, dec) < 1.0, "{s:?}");
            std::thread::sleep(Duration::from_millis(1500));
            let later = m.status().unwrap();
            assert!(
                arcsec(later.position.ra_hours * 15.0, s.position.ra_hours * 15.0) < 1.0,
                "tracking holds RA: {later:?}"
            );
            assert!(m.fault().is_none());
        }
    }

    #[test]
    fn pulses_move_by_the_guide_rate() {
        let mut m = mount(Site::new(40.0, -75.0).unwrap());
        let ra = (m.lst() - 1.0).rem_euclid(24.0);
        m.slew(Equatorial::new(ra, 10.0).unwrap()).unwrap();
        let before = settle(&mut m);
        m.pulse_guide(GuideDirection::North, 1000).unwrap();
        let after = m.status().unwrap();
        // 0.5 x 15.04"/s for 1 s
        let moved = (after.position.dec_degrees - before.position.dec_degrees) * 3600.0;
        assert!((moved - 7.5).abs() < 1.5, "north moved {moved}");
        m.pulse_guide(GuideDirection::West, 1000).unwrap();
        let west = m.status().unwrap();
        let moved = (after.position.ra_hours - west.position.ra_hours) * 54_000.0;
        assert!((moved - 7.5).abs() < 1.5, "west moved {moved}");
        assert!(west.tracking);
        m.set_guide_rate(1.0).unwrap();
        m.pulse_guide(GuideDirection::East, 200).unwrap();
        assert!(
            m.status().unwrap().tracking,
            "tracking resumes after a stopping pulse"
        );
    }

    #[test]
    fn sync_park_home_and_refusals() {
        let mut m = mount(Site::new(40.0, -75.0).unwrap());
        let ra = (m.lst() - 3.0).rem_euclid(24.0);
        m.slew(Equatorial::new(ra, 50.0).unwrap()).unwrap();
        assert!(m.set_tracking(true).is_err(), "slewing");
        assert!(m.pulse_guide(GuideDirection::North, 10).is_err(), "slewing");
        settle(&mut m);
        let now = m.status().unwrap().position;
        let synced = Equatorial::new(
            (now.ra_hours + 0.01).rem_euclid(24.0),
            now.dec_degrees - 0.2,
        )
        .unwrap();
        m.sync(synced).unwrap();
        let p = m.status().unwrap().position;
        assert!(arcsec(p.ra_hours * 15.0, synced.ra_hours * 15.0) < 2.0);
        assert!(arcsec(p.dec_degrees, synced.dec_degrees) < 1.0);
        assert!(
            m.sync(Equatorial::new(now.ra_hours, -60.0).unwrap())
                .is_err()
        );
        m.park().unwrap();
        let s = settle(&mut m);
        assert!(s.parked && s.at_home && !s.tracking);
        assert!(m.slew(synced).is_err() && m.set_tracking(true).is_err());
        m.unpark().unwrap();
        m.set_tracking(true).unwrap();
        m.find_home().unwrap();
        let s = settle(&mut m);
        assert!(s.at_home && !s.parked && !s.tracking);
        m.abort().unwrap();
        assert!(m.fault().is_none());
    }

    fn away(m: &mut SkyWatcher<impl Motor>) -> Status {
        let ra = (m.lst() + 2.0).rem_euclid(24.0);
        m.slew(Equatorial::new(ra, 35.0).unwrap()).unwrap();
        let end = Instant::now() + Duration::from_secs(10);
        loop {
            let s = m.status().unwrap();
            if !s.slewing {
                return s;
            }
            assert!(Instant::now() < end, "slew did not end: {s:?}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn a_new_session_keeps_the_count_the_offset_and_tracking() {
        let mut m = mount(Site::new(40.0, -75.0).unwrap());
        assert_eq!(m.power_cycled(), Some(true), "a fresh controller");
        let s = away(&mut m);
        let synced = Equatorial::new(
            (s.position.ra_hours + 0.01).rem_euclid(24.0),
            s.position.dec_degrees + 0.2,
        )
        .unwrap();
        m.sync(synced).unwrap();
        let memory = m.memory();

        let mut m = SkyWatcher::new(m.into_motor(), Site::new(40.0, -75.0).unwrap()).unwrap();
        assert_eq!(m.power_cycled(), Some(false));
        m.restore(&memory);
        let s = m.status().unwrap();
        assert!(s.tracking && !s.at_home, "{s:?}");
        assert!(
            arcsec(s.position.dec_degrees, synced.dec_degrees) < 1.0,
            "{s:?}"
        );
        assert!(
            arcsec(s.position.ra_hours * 15.0, synced.ra_hours * 15.0) < 2.0,
            "{s:?}"
        );
    }

    #[test]
    fn a_power_cycle_starts_the_count_again_and_drops_the_offset() {
        let mut m = mount(Site::new(40.0, -75.0).unwrap());
        let s = away(&mut m);
        m.sync(s.position).unwrap();
        m.park().unwrap();
        let memory = json!({"offset": [0.01, 0.2], "parked": false});
        let mut sim = m.into_motor();
        sim.power_cycle();
        let mut m = SkyWatcher::new(sim, Site::new(40.0, -75.0).unwrap()).unwrap();
        assert_eq!(m.power_cycled(), Some(true));
        m.restore(&memory);
        assert_eq!(m.offset, (0.0, 0.0));
        let s = m.status().unwrap();
        assert!(s.at_home && !s.tracking, "{s:?}");
        m.restore(&json!({"parked": true}));
        assert!(m.status().unwrap().parked);
    }

    #[test]
    fn a_new_session_stops_a_goto_left_running() {
        let mut m = mount(Site::new(40.0, -75.0).unwrap());
        let ra = (m.lst() + 6.0).rem_euclid(24.0);
        m.slew(Equatorial::new(ra, 60.0).unwrap()).unwrap();
        std::thread::sleep(Duration::from_millis(200));
        let mut m = SkyWatcher::new(m.into_motor(), Site::new(40.0, -75.0).unwrap()).unwrap();
        for axis in [RA, DEC] {
            let s = parse_status(&m.motor_mut().talk('f', axis, "").unwrap()).unwrap();
            assert!(!s.running, "axis {axis} still running");
        }
        let s = m.status().unwrap();
        assert!(!s.slewing && !s.tracking && !s.at_home, "{s:?}");
    }

    #[test]
    fn set_home_here_starts_the_count_at_home() {
        let mut m = mount(Site::new(40.0, -75.0).unwrap());
        let s = away(&mut m);
        m.sync(s.position).unwrap();
        m.set_home_here().unwrap();
        let s = m.status().unwrap();
        assert!(s.at_home && !s.tracking, "{s:?}");
        assert!(arcsec(s.position.dec_degrees, 90.0) < 1.0, "{s:?}");
        assert_eq!(m.offset, (0.0, 0.0));
    }

    #[test]
    fn the_worker_guard_sees_a_power_cut_away_from_home() {
        use regain_mount::guard::Guarded;
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("skywatcher.state.json");
        let site = Site::new(40.0, -75.0).unwrap();
        let sim = simulation::Shared(std::sync::Arc::new(
            std::sync::Mutex::new(simulation::new()),
        ));
        let open = || {
            let m = SkyWatcher::new(sim.clone(), site).unwrap();
            Guarded::open(Box::new(m), Some(state.clone())).unwrap()
        };
        let target = |g: &mut Guarded| {
            let lst = local_sidereal_time(unix_now(), site.longitude);
            g.slew(Equatorial::new((lst + 2.0).rem_euclid(24.0), 35.0).unwrap())
        };
        let settle = |g: &mut Guarded| {
            let end = Instant::now() + Duration::from_secs(10);
            loop {
                let s = g.status().unwrap();
                if !s.slewing {
                    return s;
                }
                assert!(Instant::now() < end, "slew did not end: {s:?}");
                std::thread::sleep(Duration::from_millis(20));
            }
        };

        // first night: starts at home, slews away, the driver crashes
        let mut g = open();
        target(&mut g).unwrap();
        assert_eq!(settle(&mut g).position_state, PositionState::Assumed);
        drop(g);
        let mut g = open();
        assert_eq!(g.status().unwrap().position_state, PositionState::Assumed);
        assert!(g.status().unwrap().tracking, "tracking was taken up");

        // the power goes while it points away from home
        drop(g);
        sim.0.lock().unwrap().power_cycle();
        let mut g = open();
        let s = g.status().unwrap();
        assert!(s.at_home, "the count restarted at home: {s:?}");
        assert_eq!(s.position_state, PositionState::Unknown);
        let e = target(&mut g).unwrap_err().to_string();
        assert!(e.contains("position is unknown"), "{e}");

        // put at home by hand and told so
        g.set_home_here().unwrap();
        assert_eq!(g.status().unwrap().position_state, PositionState::Assumed);
        target(&mut g).unwrap();
        settle(&mut g);

        // parked at home, then a power cycle, is fine
        g.park().unwrap();
        assert!(settle(&mut g).parked);
        drop(g);
        sim.0.lock().unwrap().power_cycle();
        let mut g = open();
        let s = g.status().unwrap();
        assert!(s.parked && s.at_home, "{s:?}");
        assert_eq!(s.position_state, PositionState::Assumed);
    }

    #[test]
    fn refuses_alt_azimuth_controllers() {
        let mut sim = simulation::new();
        sim.version = "011080".into();
        assert!(SkyWatcher::new(sim, Site::new(0.0, 0.0).unwrap()).is_err());
    }
}
