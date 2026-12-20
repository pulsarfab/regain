//! A simulated equatorial mount, in real time, for vendor simulators to
//! speak their wire protocols over. Every method takes the time, so tests
//! can step it.
//!
//! The model: the sky turns at the sidereal rate; with tracking off the
//! pointing's right ascension follows it. A slew moves both axes at a fixed
//! rate and starts tracking when it arrives. Guide pulses move the axes at
//! the guide rate for their length: north raises declination, west lowers
//! right ascension. The pier side is set when a slew or sync ends, from
//! the hour angle; park and home point at the pole at hour angle zero.
use crate::{Equatorial, GuideDirection, PierSide, Site};
use anyhow::{Result, ensure};
use std::time::{Duration, Instant};

/// Sidereal hours per solar second.
pub const SIDEREAL_HOURS_PER_SECOND: f64 = 1.002_737_909 / 3600.0;
/// The sidereal rate in arc-seconds per second.
pub const SIDEREAL_ARCSEC_PER_SECOND: f64 = 15.041_067;

#[derive(Debug, Clone)]
pub struct SimMount {
    pub position: Equatorial,
    pub tracking: bool,
    pub parked: bool,
    pub at_home: bool,
    /// Fraction of sidereal.
    pub guide_rate: f64,
    /// Degrees per second on each axis.
    pub slew_rate: f64,
    pub site: Site,
    pub pier_side: PierSide,
    target: Option<(Equatorial, Goal)>,
    pulses: Vec<(GuideDirection, Instant)>,
    lst_at_start: f64,
    start: Instant,
    last: Instant,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Goal {
    Track,
    Park,
    Home,
}

impl SimMount {
    /// A mount at home, tracking off, with the local sidereal time at
    /// `lst_hours` at `now`.
    pub fn new(site: Site, lst_hours: f64, now: Instant) -> Self {
        let mut m = Self {
            position: Equatorial {
                ra_hours: 0.0,
                dec_degrees: 0.0,
            },
            tracking: false,
            parked: false,
            at_home: true,
            guide_rate: 0.5,
            slew_rate: 4.0,
            site,
            pier_side: PierSide::East,
            target: None,
            pulses: Vec::new(),
            lst_at_start: lst_hours.rem_euclid(24.0),
            start: now,
            last: now,
        };
        m.position = m.home_position(now);
        m
    }

    /// Local sidereal time in hours.
    pub fn lst(&self, now: Instant) -> f64 {
        let s = now.saturating_duration_since(self.start).as_secs_f64();
        (self.lst_at_start + s * SIDEREAL_HOURS_PER_SECOND).rem_euclid(24.0)
    }

    /// Hour angle of a right ascension, in [-12, 12).
    pub fn hour_angle(&self, ra_hours: f64, now: Instant) -> f64 {
        (self.lst(now) - ra_hours + 12.0).rem_euclid(24.0) - 12.0
    }

    fn home_position(&self, now: Instant) -> Equatorial {
        Equatorial {
            ra_hours: self.lst(now),
            dec_degrees: if self.site.latitude >= 0.0 {
                90.0
            } else {
                -90.0
            },
        }
    }

    pub fn slewing(&self) -> bool {
        self.target.is_some()
    }

    pub fn pulse_guiding(&self, now: Instant) -> bool {
        self.pulses.iter().any(|(_, end)| *end > now)
    }

    /// Moves the model on to `now`.
    pub fn update(&mut self, now: Instant) {
        let dt = now.saturating_duration_since(self.last).as_secs_f64();
        if dt <= 0.0 {
            return;
        }
        let from = self.last;
        self.last = now;
        if !self.tracking || self.parked || self.target.is_some() {
            // the sky turns under a still mount; a slew chases its target
            self.position.ra_hours =
                (self.position.ra_hours + dt * SIDEREAL_HOURS_PER_SECOND).rem_euclid(24.0);
        }
        if let Some((target, goal)) = self.target {
            let target = match goal {
                Goal::Track => target,
                Goal::Park | Goal::Home => self.home_position(now),
            };
            let step = self.slew_rate * dt;
            let dra =
                ((target.ra_hours - self.position.ra_hours + 12.0).rem_euclid(24.0) - 12.0) * 15.0;
            let ddec = target.dec_degrees - self.position.dec_degrees;
            if dra.abs() <= step && ddec.abs() <= step {
                self.position = target;
                self.target = None;
                match goal {
                    Goal::Track => {
                        self.tracking = true;
                        self.pier_side = self.side_for(target.ra_hours, now);
                    }
                    Goal::Park => {
                        self.parked = true;
                        self.tracking = false;
                        self.at_home = true;
                    }
                    Goal::Home => {
                        self.at_home = true;
                        self.tracking = false;
                    }
                }
            } else {
                self.position.ra_hours =
                    (self.position.ra_hours + dra.clamp(-step, step) / 15.0).rem_euclid(24.0);
                self.position.dec_degrees += ddec.clamp(-step, step);
            }
        }
        let rate = self.guide_rate * SIDEREAL_ARCSEC_PER_SECOND;
        for (direction, end) in &self.pulses {
            // pulses start after `from`: pulse() brings the model up to date first
            let active = end
                .saturating_duration_since(from)
                .min(now - from)
                .as_secs_f64();
            if active <= 0.0 {
                continue;
            }
            let arcsec = rate * active;
            match direction {
                GuideDirection::North => self.position.dec_degrees += arcsec / 3600.0,
                GuideDirection::South => self.position.dec_degrees -= arcsec / 3600.0,
                GuideDirection::East => {
                    self.position.ra_hours =
                        (self.position.ra_hours + arcsec / 54_000.0).rem_euclid(24.0)
                }
                GuideDirection::West => {
                    self.position.ra_hours =
                        (self.position.ra_hours - arcsec / 54_000.0).rem_euclid(24.0)
                }
            }
        }
        self.position.dec_degrees = self.position.dec_degrees.clamp(-90.0, 90.0);
        self.pulses.retain(|(_, end)| *end > now);
    }

    fn side_for(&self, ra_hours: f64, now: Instant) -> PierSide {
        if self.hour_angle(ra_hours, now) >= 0.0 {
            PierSide::East
        } else {
            PierSide::West
        }
    }

    pub fn slew(&mut self, target: Equatorial, now: Instant) -> Result<()> {
        self.update(now);
        ensure!(!self.parked, "The mount is parked");
        self.at_home = false;
        self.target = Some((target, Goal::Track));
        Ok(())
    }

    pub fn sync(&mut self, position: Equatorial, now: Instant) -> Result<()> {
        self.update(now);
        ensure!(!self.parked, "The mount is parked");
        ensure!(self.target.is_none(), "The mount is slewing");
        self.position = position;
        self.pier_side = self.side_for(position.ra_hours, now);
        Ok(())
    }

    pub fn abort(&mut self, now: Instant) {
        self.update(now);
        self.target = None;
        self.pulses.clear();
    }

    pub fn set_tracking(&mut self, enabled: bool, now: Instant) -> Result<()> {
        self.update(now);
        ensure!(!enabled || !self.parked, "The mount is parked");
        self.tracking = enabled;
        if enabled {
            self.at_home = false;
        }
        Ok(())
    }

    pub fn pulse(&mut self, direction: GuideDirection, ms: u32, now: Instant) -> Result<()> {
        self.update(now);
        ensure!(!self.parked, "The mount is parked");
        ensure!(self.target.is_none(), "The mount is slewing");
        self.pulses
            .push((direction, now + Duration::from_millis(u64::from(ms))));
        Ok(())
    }

    pub fn park(&mut self, now: Instant) -> Result<()> {
        self.update(now);
        if !self.parked {
            self.target = Some((self.position, Goal::Park));
            self.tracking = false;
        }
        Ok(())
    }

    pub fn unpark(&mut self, now: Instant) {
        self.update(now);
        self.parked = false;
    }

    /// Takes the present position as home, as a mount put at home by hand
    /// and told so: from now on it points at the pole.
    pub fn set_home_here(&mut self, now: Instant) {
        self.update(now);
        self.target = None;
        self.tracking = false;
        self.at_home = true;
        self.pier_side = PierSide::East;
        self.position = self.home_position(now);
    }

    /// Loses power and comes back: stopped, unparked, and taking wherever
    /// it stands as home, as a mount without absolute encoders does.
    pub fn power_cycle(&mut self, now: Instant) {
        self.pulses.clear();
        self.parked = false;
        self.set_home_here(now);
    }

    pub fn home(&mut self, now: Instant) -> Result<()> {
        self.update(now);
        ensure!(!self.parked, "The mount is parked");
        self.target = Some((self.position, Goal::Home));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mount() -> (SimMount, Instant) {
        let t = Instant::now();
        (SimMount::new(Site::new(40.0, -75.0).unwrap(), 6.0, t), t)
    }
    fn s(t: Instant, secs: f64) -> Instant {
        t + Duration::from_secs_f64(secs)
    }

    #[test]
    fn starts_at_home_and_the_sky_turns_while_not_tracking() {
        let (mut m, t) = mount();
        assert!(m.at_home && !m.tracking);
        assert_eq!(m.position.dec_degrees, 90.0);
        assert!((m.position.ra_hours - 6.0).abs() < 1e-9);
        m.update(s(t, 3600.0));
        assert!((m.lst(s(t, 3600.0)) - 7.002_738).abs() < 1e-4);
        assert!((m.position.ra_hours - 7.002_738).abs() < 1e-4);
    }

    #[test]
    fn slews_arrive_track_and_take_a_pier_side() {
        let (mut m, t) = mount();
        let west_of_meridian = Equatorial::new(4.0, 20.0).unwrap();
        m.slew(west_of_meridian, t).unwrap();
        assert!(m.slewing() && !m.at_home);
        m.update(s(t, 10.0));
        assert!(m.slewing());
        m.update(s(t, 40.0));
        assert!(!m.slewing() && m.tracking);
        assert!((m.position.ra_hours - 4.0).abs() < 1e-9);
        assert_eq!(m.pier_side, PierSide::East);
        // tracking holds the position
        m.update(s(t, 600.0));
        assert!((m.position.ra_hours - 4.0).abs() < 1e-9);
        m.slew(Equatorial::new(9.0, 10.0).unwrap(), s(t, 600.0))
            .unwrap();
        m.update(s(t, 700.0));
        assert_eq!(m.pier_side, PierSide::West);
    }

    #[test]
    fn pulses_move_at_the_guide_rate() {
        let (mut m, t) = mount();
        m.sync(Equatorial::new(5.0, 10.0).unwrap(), t).unwrap();
        m.set_tracking(true, t).unwrap();
        m.pulse(GuideDirection::North, 2000, t).unwrap();
        assert!(m.pulse_guiding(s(t, 1.0)));
        m.update(s(t, 5.0));
        assert!(!m.pulse_guiding(s(t, 5.0)));
        // 0.5 x 15.04"/s for 2 s = 15.04"
        let moved = (m.position.dec_degrees - 10.0) * 3600.0;
        assert!((moved - 15.04).abs() < 0.01, "{moved}");
        m.pulse(GuideDirection::West, 1000, s(t, 5.0)).unwrap();
        m.update(s(t, 7.0));
        let moved = (5.0 - m.position.ra_hours) * 54_000.0;
        assert!((moved - 7.52).abs() < 0.01, "{moved}");
    }

    #[test]
    fn park_home_and_refusals() {
        let (mut m, t) = mount();
        m.slew(Equatorial::new(3.0, 0.0).unwrap(), t).unwrap();
        m.update(s(t, 60.0));
        m.park(s(t, 60.0)).unwrap();
        assert!(m.slewing() && !m.tracking);
        m.update(s(t, 120.0));
        assert!(m.parked && m.at_home && !m.slewing());
        assert!(
            m.slew(Equatorial::new(1.0, 1.0).unwrap(), s(t, 120.0))
                .is_err()
        );
        assert!(m.set_tracking(true, s(t, 120.0)).is_err());
        assert!(m.pulse(GuideDirection::East, 100, s(t, 120.0)).is_err());
        m.unpark(s(t, 121.0));
        m.slew(Equatorial::new(1.0, 1.0).unwrap(), s(t, 121.0))
            .unwrap();
        m.abort(s(t, 122.0));
        assert!(!m.slewing());
        m.home(s(t, 122.0)).unwrap();
        m.update(s(t, 200.0));
        assert!(m.at_home && !m.parked && !m.tracking);
    }
}
