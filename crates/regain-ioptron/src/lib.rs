//! iOptron equatorial mounts that speak the RS-232 command language V3
//! (CEM26, CEM40, GEM28, GEM45, CEM70, CEM120 and their EC versions, the
//! HEM and HAE series in EQ mode), by USB serial or Wi-Fi bridge.
//!
//! Written from the protocol as INDI's `ioptronv3` driver uses it, read
//! for behaviour only. Positions are centi-arcseconds; RA is sent in
//! degrees of arc.
//!
//! Home is the mount's zero position: `:MH#` slews to it, `:SZP#` takes
//! the present position as zero, and `:MSH#` searches for it with the
//! zero position sensors of the models that have them, which
//! re-establishes the position after the mount lost it. Which models have
//! them follows iOptron's manuals ([`has_home_sensors`]).
//!
//! `:MSH#` answers `1`, by the protocol document at once; one field report
//! has it answering only when the search ends, some 20 s later. So the
//! reply is read with the usual timeout, and if none comes it is expected
//! ahead of a later status reply, where it is taken off. A search counts
//! as finished only once the mount has been seen moving and has stopped at
//! its zero position: a mount that lost power reports itself at zero
//! wherever it stands.
//!
//! `:Q#` answers `1` too. A stop is sent at once whatever else is
//! outstanding, its reply is read with the usual timeout, and one that
//! comes later is taken off the next status reply in the same way. A
//! mount that says nothing to a stop is not a fault by itself: the status
//! read after it tells whether the mount is still there.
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

/// Whether a model has zero position sensors to search with. iOptron's
/// manuals give "Search Zero Position" for the CEM40, GEM45, CEM60,
/// CEM70, CEM120, HEM27, HEM44 and HAE series; the CEM26 and GEM28 have
/// only Goto and Set Zero Position, set by hand against their axis locks.
/// INDI's `ioptronv3` offers the search on every CEM, the CEM26 included.
pub fn has_home_sensors(model: &str) -> bool {
    ["CEM40", "GEM45", "CEM60", "CEM70", "CEM120", "HEM", "HAE"]
        .iter()
        .any(|m| model.starts_with(m))
}

/// The longest a home search may take before it is stopped.
const SEARCH_TIMEOUT: Duration = Duration::from_secs(180);
/// A search the mount accepted must have started moving by then.
const SEARCH_START: Duration = Duration::from_secs(15);
/// How much later than the timeout a stop's reply may still come.
const STOP_LATE: Duration = Duration::from_secs(10);
/// How long a failed search's reason is reported in the status.
const FAILURE_SHOWN: Duration = Duration::from_secs(30);

/// A home search under way.
#[derive(Debug, Clone, Copy)]
struct Search {
    started: Instant,
    from: Equatorial,
    moved: bool,
}

/// One-byte replies that have not come: each may precede a later reply,
/// until this time.
#[derive(Debug, Clone, Copy)]
struct Strays {
    count: usize,
    until: Instant,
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
    guide_rate: Option<f64>,
    search: Option<Search>,
    /// A home search found home in this session.
    homed: bool,
    /// Why the last home search failed, and when.
    failed: Option<(String, Instant)>,
    /// Replies to `:MSH#` and `:Q#` that have not come.
    strays: Option<Strays>,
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
            guide_rate: None,
            search: None,
            homed: false,
            failed: None,
            strays: None,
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

    /// How many one-byte replies may still precede a later one.
    fn strays(&mut self) -> usize {
        self.strays = self
            .strays
            .filter(|s| s.count > 0 && Instant::now() <= s.until);
        self.strays.map_or(0, |s| s.count)
    }

    /// Expects one more late reply, for so long.
    fn expect_stray(&mut self, wait: Duration) {
        let count = self.strays() + 1;
        let until = Instant::now() + wait;
        let until = self.strays.map_or(until, |s| s.until.max(until));
        self.strays = Some(Strays { count, until });
    }

    /// Late replies have come and been read.
    fn took_strays(&mut self, taken: usize) {
        if let Some(s) = &mut self.strays {
            s.count = s.count.saturating_sub(taken);
        }
    }

    /// Sends a status query whose reply starts with a sign, taking off
    /// late replies that came ahead of it.
    fn query(&mut self, command: &str, length: usize) -> Result<String> {
        let mut r = self.session.send(command, Reply::Hash)?;
        let extra = r.len().saturating_sub(length);
        if extra > 0
            && extra <= self.strays()
            && r.bytes().take(extra).all(|b| matches!(b, b'0' | b'1'))
        {
            self.took_strays(extra);
            // only a search is ever refused; a stop answers 1
            if r[..extra].contains('0') && self.search.is_some() {
                self.fail("The mount refused the home search");
            }
            r.drain(..extra);
        }
        Ok(r)
    }

    /// Stops all motion, and reads the mount's `1` so that it cannot be
    /// taken for the start of the next reply.
    fn stop(&mut self) -> Result<()> {
        if self.session.fault().is_some() {
            // the replies are out of step already, and only stops are sent
            return self.session.stop(":Q#");
        }
        let earlier = self.strays();
        self.expect_stray(STOP_LATE);
        let Some(r) = self.session.send_late(":Q#")? else {
            return Ok(());
        };
        self.took_strays(1);
        // with a search's reply still to come, this byte is that one
        if r == "1" || (r == "0" && earlier > 0) {
            return Ok(());
        }
        Err(self.session.latch(format!("Unexpected reply {r:?} to :Q#")))
    }

    fn system(&mut self) -> Result<System> {
        let r = self.query(":GLS#", 23)?;
        parse_system(&r).map_err(|e| self.session.latch(format!("{e:#}")))
    }

    fn fail(&mut self, why: &str) {
        self.search = None;
        self.failed = Some((why.to_owned(), Instant::now()));
    }

    /// Refuses motion while parked or searching for home, and clears the
    /// last search's failure, which the caller has moved on from.
    fn movable(&mut self) -> Result<()> {
        ensure!(
            self.search.is_none(),
            "A home search is under way; abort it first"
        );
        self.failed = None;
        ensure!(
            self.system()? != System::Parked,
            "The mount is parked; unpark it first"
        );
        Ok(())
    }

    /// Follows a home search: done once the mount has moved and stopped at
    /// zero, failed if it never moves, stops elsewhere or takes too long.
    fn advance_search(&mut self, system: System, position: Equatorial) -> Result<()> {
        let Some(mut search) = self.search else {
            return Ok(());
        };
        if system == System::Slewing || search.from.separation(position) > 0.05 {
            search.moved = true;
        }
        self.search = Some(search);
        let elapsed = search.started.elapsed();
        if search.moved && system == System::Home {
            self.search = None;
            self.homed = true;
        } else if search.moved && system != System::Slewing {
            self.fail("The home search stopped short of the zero position");
        } else if !search.moved && elapsed > SEARCH_START {
            self.fail("The mount did not move for the home search");
        } else if elapsed > SEARCH_TIMEOUT {
            self.stop()?;
            self.fail("The home search took too long and was stopped");
        }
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
            absolute_encoders: false,
            sync: true,
            pulse_guide: true,
            set_guide_rate: true,
            set_site: true,
            set_time: true,
        }
    }

    fn status(&mut self) -> Result<Status> {
        let system = self.system()?;
        let r = self.query(":GEP#", 20)?;
        let (position, pier_side) =
            parse_position(&r).map_err(|e| self.session.latch(format!("{e:#}")))?;
        // the guide rate reply is digits, which a late byte would join:
        // it is not asked for while one may come
        if self.strays() == 0 {
            let rate = self.session.send(":AG#", Reply::Hash)?;
            self.guide_rate = (rate.len() == 4)
                .then(|| digits(&rate[..2]).ok())
                .flatten()
                .map(|r| r as f64 / 100.0);
        }
        self.advance_search(system, position)?;
        if self
            .failed
            .as_ref()
            .is_some_and(|(_, at)| at.elapsed() > FAILURE_SHOWN)
        {
            self.failed = None;
        }
        let fault = self.session.fault().map(str::to_owned).or_else(|| {
            self.failed
                .as_ref()
                .map(|(why, _)| format!("Home search failed: {why}"))
        });
        Ok(Status {
            position,
            position_state: if self.homed {
                PositionState::Known
            } else {
                PositionState::Assumed
            },
            pier_side,
            tracking: matches!(
                system,
                System::Tracking | System::Guiding | System::TrackingPec
            ),
            slewing: self.search.is_some()
                || matches!(system, System::Slewing | System::MeridianFlipping),
            parked: system == System::Parked,
            at_home: system == System::Home && self.search.is_none(),
            pulse_guiding: self.pulse_until.is_some_and(|t| Instant::now() < t),
            guide_rate: self.guide_rate,
            fault,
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
        self.search = None;
        self.failed = None;
        self.stop()
    }

    fn set_tracking(&mut self, enabled: bool) -> Result<()> {
        if enabled {
            self.movable()?;
        } else {
            ensure!(
                self.search.is_none(),
                "A home search is under way; abort it first"
            );
        }
        self.session
            .ack(if enabled { ":ST1#" } else { ":ST0#" }, "1")
    }

    fn pulse_guide(&mut self, direction: GuideDirection, ms: u32) -> Result<()> {
        check_pulse(ms)?;
        ensure!(
            self.search.is_none(),
            "A home search is under way; abort it first"
        );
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
        ensure!(
            self.search.is_none(),
            "A home search is under way; abort it first"
        );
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
        let (from, _) = parse_position(&self.query(":GEP#", 20)?)
            .map_err(|e| self.session.latch(format!("{e:#}")))?;
        match self.session.send_late(":MSH#")?.as_deref() {
            Some("1") => (),
            Some("0") => bail!("The mount refused the home search"),
            Some(r) => {
                return Err(self
                    .session
                    .latch(format!("Unexpected reply {r:?} to :MSH#")));
            }
            None => self.expect_stray(SEARCH_TIMEOUT),
        }
        self.homed = false;
        self.search = Some(Search {
            started: Instant::now(),
            from,
            moved: false,
        });
        Ok(())
    }

    fn set_home_here(&mut self) -> Result<()> {
        self.movable()?;
        self.session.ack(":SZP#", "1")?;
        self.homed = false;
        Ok(())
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
        for m in ["GEM28", "GEM28-EC", "CEM26", "CEM26-EC"] {
            assert!(!has_home_sensors(m), "{m}");
        }
        let m = IoptronMount::new(simulation::new()).unwrap();
        let c = m.capabilities();
        assert!(c.home_search && c.set_home && c.home && !c.absolute_encoders);

        let mut sim = simulation::new();
        sim.code = "0026".into();
        let mut m = IoptronMount::new(sim).unwrap();
        assert!(!m.capabilities().home_search);
        let e = m.search_home().unwrap_err().to_string();
        assert!(e.contains("CEM26 has no home sensors"), "{e}");
        assert!(!m.exchange_mut().log.iter().any(|c| c == ":MSH#"));
    }

    #[test]
    fn a_search_reply_that_comes_at_the_end_is_taken_off_the_status() {
        let mut sim = simulation::new();
        sim.late_search_reply = true;
        let mut m = IoptronMount::new(sim).unwrap();
        m.search_home().unwrap();
        let s = m.status().unwrap();
        assert!(s.slewing && !s.at_home, "{s:?}");
        assert!(m.slew(Equatorial::new(8.0, 30.0).unwrap()).is_err());
        let s = wait_for(&mut m, |s| !s.slewing);
        assert!(s.at_home, "{s:?}");
        assert_eq!(s.position_state, PositionState::Known);
        assert_eq!(s.fault, None);
        // the replies after it are whole
        let s = m.status().unwrap();
        assert_eq!(s.guide_rate, Some(0.5));
        assert!(m.fault().is_none());
    }

    /// A mount at the end of a wire, which answers in order and `:Q#` only
    /// after `stop_delay`.
    struct Wire {
        stop_delay: Duration,
        /// Replies on their way, with the time each arrives.
        coming: std::collections::VecDeque<(Instant, u8)>,
        written: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    }
    impl std::io::Write for Wire {
        fn write(&mut self, command: &[u8]) -> std::io::Result<usize> {
            let command = std::str::from_utf8(command).unwrap();
            self.written.lock().unwrap().push(command.into());
            let (reply, delay) = match command {
                ":MountInfo#" => ("0040", Duration::ZERO),
                ":FW1#" => ("210105210105#", Duration::ZERO),
                ":GLS#" => ("-2700000046800000110511#", Duration::ZERO),
                ":GEP#" => ("+1620000001620000011#", Duration::ZERO),
                ":AG#" => ("5050#", Duration::ZERO),
                ":ST0#" => ("1", Duration::ZERO),
                ":Q#" => ("1", self.stop_delay),
                c => panic!("{c}"),
            };
            let mut at = Instant::now() + delay;
            if let Some((last, _)) = self.coming.back() {
                at = at.max(*last);
            }
            self.coming.extend(reply.bytes().map(|b| (at, b)));
            Ok(command.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    impl std::io::Read for Wire {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            match self.coming.front() {
                Some((at, b)) if *at <= Instant::now() => {
                    buf[0] = *b;
                    self.coming.pop_front();
                    Ok(1)
                }
                _ => {
                    std::thread::sleep(Duration::from_millis(1));
                    Err(std::io::ErrorKind::TimedOut.into())
                }
            }
        }
    }
    impl regain_mount::link::Link for Wire {
        fn clear_input(&mut self) -> Result<()> {
            let now = Instant::now();
            self.coming.retain(|(at, _)| *at > now);
            Ok(())
        }
    }
    type Written = std::sync::Arc<std::sync::Mutex<Vec<String>>>;
    fn wired(stop_delay: Duration) -> (IoptronMount<regain_mount::lx200::Lx200>, Written) {
        let written = Written::default();
        let wire = Wire {
            stop_delay,
            coming: Default::default(),
            written: written.clone(),
        };
        let lx = regain_mount::lx200::Lx200::new(
            Box::new(wire),
            Duration::from_millis(500),
            Duration::ZERO,
        );
        (IoptronMount::new(lx).unwrap(), written)
    }

    #[test]
    fn a_stop_takes_its_reply_off_the_wire() {
        let (mut m, written) = wired(Duration::from_millis(50));
        for _ in 0..3 {
            m.abort().unwrap();
            let s = m.status().unwrap();
            assert_eq!(s.fault, None);
            assert_eq!(s.guide_rate, Some(0.5));
        }
        let stops = |w: &Written| w.lock().unwrap().iter().filter(|c| *c == ":Q#").count();
        assert_eq!(stops(&written), 3, "a stop is sent once");
    }

    #[test]
    fn a_stop_reply_later_than_the_timeout_spoils_nothing() {
        let (mut m, _) = wired(Duration::from_millis(700));
        m.abort().unwrap();
        let s = m.status().unwrap();
        assert_eq!(s.fault, None);
        m.set_tracking(false).unwrap();
        assert_eq!(m.status().unwrap().fault, None);
        assert!(m.fault().is_none());
    }

    #[test]
    fn late_replies_to_a_search_and_to_its_stop_are_both_taken_off() {
        let mut sim = simulation::new();
        sim.late_search_reply = true;
        sim.late_stop_reply = true;
        let mut m = IoptronMount::new(sim).unwrap();
        m.search_home().unwrap();
        assert!(m.status().unwrap().slewing);
        m.abort().unwrap();
        let s = m.status().unwrap();
        assert!(!s.slewing, "{s:?}");
        assert_eq!(s.fault, None);
        assert_eq!(s.position_state, PositionState::Assumed);
        let s = m.status().unwrap();
        assert_eq!(s.guide_rate, Some(0.5));
        assert!(m.fault().is_none());
    }

    #[test]
    fn a_stop_is_sent_after_a_fault() {
        let (mut m, written) = wired(Duration::ZERO);
        m.session.latch("lost");
        m.abort().unwrap();
        assert_eq!(written.lock().unwrap().last().unwrap(), ":Q#");
        assert_eq!(m.fault(), Some("lost"));
        assert!(m.status().is_err());
    }

    #[test]
    fn an_aborted_search_proves_nothing() {
        let mut m = IoptronMount::new(simulation::new()).unwrap();
        m.search_home().unwrap();
        assert!(m.status().unwrap().slewing);
        m.abort().unwrap();
        let s = m.status().unwrap();
        assert!(!s.slewing);
        assert_eq!(s.position_state, PositionState::Assumed);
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
