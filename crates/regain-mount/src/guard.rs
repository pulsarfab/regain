//! Whether a mount's position can be trusted, kept across driver restarts
//! and power cuts, and motion refused when it cannot be.
//!
//! The worker wraps every driver in a [`Guarded`] mount. Given a state
//! file (`--state PATH`), it saves as the mount is used: the position
//! state, whether the mount was at home, whether it was on its way home,
//! and the driver's own [`Mount::memory`]. When a worker starts again,
//! after a crash, a disconnect or on the next night, it compares:
//!
//! - A driver that can tell whether the controller lost power since it
//!   was last connected ([`Mount::power_cycled`], Sky-Watcher's) says so.
//!   If it did, the position is assumed when the mount was last seen at
//!   home, and unknown otherwise.
//! - For other mounts: a mount that now reports itself at home, though it
//!   was last seen elsewhere and not on its way home, has powered on away
//!   from home and taken that place as home. Its position is unknown.
//! - Otherwise the mount kept its count, and the saved state stands.
//!
//! The position also becomes unknown while the mount runs:
//!
//! - when the driver sees the axes moved without the motors, by hand with
//!   the clutches open (Sky-Watcher mounts with auxiliary encoders), and
//! - when a sync, from a plate solve say, is more than
//!   [`SYNC_LIMIT_DEGREES`] from where the mount says it points. Either
//!   the count or the solve is wrong, and the guard cannot tell which; the
//!   sync is refused.
//!
//! While the position is unknown, slews, syncs, parking, going home and
//! starting tracking are refused. Aborting, stopping tracking and guide
//! pulses are allowed. A home search ([`Mount::search_home`]) that the
//! driver reports finished makes the position known; setting home by hand
//! ([`Mount::set_home_here`]), or confirming the position after the
//! mount's own homing or a plate solve ([`Mount::confirm_position`]),
//! makes it assumed again. Mounts with absolute encoders
//! ([`Capabilities::absolute_encoders`]) are always known.
//!
//! What the check cannot see: a mount without auxiliary encoders moved by
//! hand while it stayed powered, until a sync shows it; or one
//! power-cycled while at home after a home search (it stays known). State
//! is saved at every status read, which the Alpaca server makes several
//! times a second while a client is connected.
use crate::{
    Capabilities, Equatorial, GuideDirection, Identity, Mount, PositionState, Site, Status,
};
use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};

/// The refusal while the position is unknown.
pub const UNKNOWN_POSITION: &str = "The mount's position is unknown: it lost its count away from home. Search for home, or put the mount at its home position by hand and set home";

/// The furthest a sync may move the reported position. Homes set by eye
/// and polar alignment leave a few degrees; more means the mount was
/// moved without its count, or the plate solve is wrong.
pub const SYNC_LIMIT_DEGREES: f64 = 10.0;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Saved {
    position_state: PositionState,
    at_home: bool,
    homing: bool,
    driver: Value,
}

/// A mount whose position state is kept, and motion refused while it is
/// unknown.
pub struct Guarded {
    mount: Box<dyn Mount>,
    path: Option<PathBuf>,
    state: PositionState,
    absolute: bool,
    /// A home search under way, until the driver stops reporting it.
    searching: bool,
    going_home: bool,
    at_home: bool,
    written: Option<Saved>,
}

fn load(path: &Path) -> Option<Saved> {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Err(e) => {
            eprintln!(
                "Mount state {} unreadable ({e}); position unknown",
                path.display()
            );
            return Some(Saved {
                position_state: PositionState::Unknown,
                ..Saved::default()
            });
        }
    };
    match serde_json::from_slice(&bytes) {
        Ok(s) => Some(s),
        Err(e) => {
            // the state is written whole and renamed into place, so this
            // is damage, not a half-written file: trust nothing
            eprintln!(
                "Mount state {} damaged ({e}); position unknown",
                path.display()
            );
            Some(Saved {
                position_state: PositionState::Unknown,
                ..Saved::default()
            })
        }
    }
}

impl Guarded {
    /// Opens a mount with the state saved at `path`, if any.
    pub fn open(mut mount: Box<dyn Mount>, path: Option<PathBuf>) -> Result<Self> {
        let saved = path.as_deref().and_then(load);
        if let Some(s) = &saved {
            mount.restore(&s.driver);
        }
        let status = mount.status()?;
        let absolute = mount.capabilities().absolute_encoders;
        let state = match &saved {
            _ if absolute => PositionState::Known,
            // the driver saw the axes moved without their count
            _ if status.position_state == PositionState::Unknown => PositionState::Unknown,
            None => PositionState::Assumed,
            Some(s) => match mount.power_cycled() {
                // a mount already unknown that reads "home" only counts from
                // where its last power cut left it: a further cut proves nothing
                Some(true) if s.at_home && s.position_state != PositionState::Unknown => {
                    PositionState::Assumed
                }
                Some(true) => PositionState::Unknown,
                Some(false) => s.position_state,
                None if status.at_home && !s.at_home && !s.homing => PositionState::Unknown,
                None => s.position_state,
            },
        };
        let mut g = Self {
            mount,
            path,
            state,
            absolute,
            searching: false,
            going_home: false,
            at_home: status.at_home,
            written: None,
        };
        g.persist();
        Ok(g)
    }

    /// The position state as the guard keeps it.
    pub fn position_state(&self) -> PositionState {
        self.state
    }

    fn refuse_when_unknown(&self) -> Result<()> {
        if self.state == PositionState::Unknown {
            bail!(UNKNOWN_POSITION);
        }
        Ok(())
    }

    /// Writes the state when it has changed. A failed write is reported
    /// and does not stop the mount.
    fn persist(&mut self) {
        let Some(path) = &self.path else {
            return;
        };
        let next = Saved {
            position_state: self.state,
            at_home: self.at_home,
            homing: self.searching || self.going_home,
            driver: self.mount.memory(),
        };
        if self.written.as_ref() == Some(&next) {
            return;
        }
        let written = serde_json::to_vec_pretty(&next)
            .map_err(anyhow::Error::from)
            .and_then(|bytes| {
                let temporary = path.with_extension("tmp");
                std::fs::write(&temporary, bytes)?;
                std::fs::rename(&temporary, path)?;
                Ok(())
            });
        match written {
            Ok(()) => self.written = Some(next),
            Err(e) => eprintln!("Could not save mount state {}: {e:#}", path.display()),
        }
    }

    fn then_persist<T>(&mut self, r: Result<T>) -> Result<T> {
        if r.is_ok() {
            self.persist();
        }
        r
    }

    /// Records at once that the mount is leaving home, so that a power
    /// cut before the next status read is still seen.
    fn leaving_home<T>(&mut self, r: Result<T>) -> Result<T> {
        if r.is_ok() {
            self.at_home = false;
            self.persist();
        }
        r
    }
}

impl Mount for Guarded {
    fn identity(&self) -> &Identity {
        self.mount.identity()
    }

    fn poll(&mut self) {
        self.mount.poll();
    }

    fn capabilities(&self) -> Capabilities {
        self.mount.capabilities()
    }

    fn status(&mut self) -> Result<Status> {
        let mut s = self.mount.status()?;
        if self.absolute {
            self.state = PositionState::Known;
        } else if s.position_state == PositionState::Unknown {
            self.state = PositionState::Unknown;
            self.searching = false;
        } else if self.searching && !s.slewing {
            // the driver says whether its search found home; one that
            // stopped otherwise was aborted or failed, and proves nothing
            self.searching = false;
            if s.position_state == PositionState::Known {
                self.state = PositionState::Known;
            }
        }
        if self.going_home && !s.slewing {
            self.going_home = false;
        }
        self.at_home = s.at_home;
        s.position_state = self.state;
        self.persist();
        Ok(s)
    }

    fn slew(&mut self, target: Equatorial) -> Result<()> {
        self.refuse_when_unknown()?;
        let r = self.mount.slew(target);
        self.leaving_home(r)
    }

    fn abort(&mut self) -> Result<()> {
        self.searching = false;
        self.going_home = false;
        let r = self.mount.abort();
        self.persist();
        r
    }

    fn set_tracking(&mut self, enabled: bool) -> Result<()> {
        if !enabled {
            return self.mount.set_tracking(false);
        }
        self.refuse_when_unknown()?;
        let r = self.mount.set_tracking(true);
        self.leaving_home(r)
    }

    fn pulse_guide(&mut self, direction: GuideDirection, ms: u32) -> Result<()> {
        self.mount.pulse_guide(direction, ms)
    }

    fn sync(&mut self, position: Equatorial) -> Result<()> {
        self.refuse_when_unknown()?;
        if !self.absolute {
            // read through the guard, so that a lost count the driver
            // reports now is kept, and refused
            let reported = self.status()?.position;
            self.refuse_when_unknown()?;
            let off = reported.separation(position);
            if off > SYNC_LIMIT_DEGREES {
                self.state = PositionState::Unknown;
                self.persist();
                bail!(
                    "The sync is {off:.1} degrees from where the mount says it points, more than \
                     the {SYNC_LIMIT_DEGREES} a sync may correct: the mount was moved without its \
                     count, or the plate solve is wrong. The position is now unknown: search for \
                     home, set home, or confirm the position"
                );
            }
        }
        let r = self.mount.sync(position);
        self.then_persist(r)
    }

    fn set_guide_rate(&mut self, rate: f64) -> Result<()> {
        self.mount.set_guide_rate(rate)
    }

    fn park(&mut self) -> Result<()> {
        self.refuse_when_unknown()?;
        // a park that ends at home still passes through the sky: a power
        // cut on the way leaves the count wrong
        let r = self.mount.park();
        self.leaving_home(r)
    }

    fn unpark(&mut self) -> Result<()> {
        let r = self.mount.unpark();
        self.then_persist(r)
    }

    fn find_home(&mut self) -> Result<()> {
        self.refuse_when_unknown()?;
        self.mount.find_home()?;
        self.going_home = true;
        self.persist();
        Ok(())
    }

    fn search_home(&mut self) -> Result<()> {
        self.mount.search_home()?;
        self.searching = true;
        self.persist();
        Ok(())
    }

    fn set_home_here(&mut self) -> Result<()> {
        self.mount.set_home_here()?;
        self.searching = false;
        self.state = PositionState::Assumed;
        self.at_home = true;
        self.persist();
        Ok(())
    }

    fn confirm_position(&mut self) -> Result<()> {
        if self.state == PositionState::Unknown {
            self.state = PositionState::Assumed;
        }
        self.persist();
        Ok(())
    }

    fn set_site(&mut self, site: Site) -> Result<()> {
        self.mount.set_site(site)
    }

    fn set_time(&mut self, unix_seconds: i64, utc_offset_hours: f64) -> Result<()> {
        self.mount.set_time(unix_seconds, utc_offset_hours)
    }

    fn power_cycled(&self) -> Option<bool> {
        self.mount.power_cycled()
    }

    fn memory(&self) -> Value {
        self.mount.memory()
    }

    fn restore(&mut self, memory: &Value) {
        self.mount.restore(memory)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::PierSide;
    use serde_json::json;
    use std::sync::{Arc, Mutex};

    /// A mount whose replies the test sets.
    #[derive(Debug, Default)]
    struct Fake {
        at_home: bool,
        slewing: bool,
        cycled: Option<bool>,
        absolute: bool,
        /// What the driver reports, when it knows better than assumed.
        reports: Option<PositionState>,
        memory: Value,
        restored: Value,
        slews: u32,
        searched: bool,
        set_home: bool,
    }

    struct Handle(Arc<Mutex<Fake>>, Identity);

    impl Mount for Handle {
        fn identity(&self) -> &Identity {
            &self.1
        }
        fn capabilities(&self) -> Capabilities {
            Capabilities {
                absolute_encoders: self.0.lock().unwrap().absolute,
                ..Capabilities::default()
            }
        }
        fn status(&mut self) -> Result<Status> {
            let mut f = self.0.lock().unwrap();
            // a lost count is reported once, as the drivers do
            let reported = match f.reports {
                Some(PositionState::Unknown) => f.reports.take(),
                r => r,
            };
            Ok(Status {
                position: Equatorial::new(1.0, 2.0)?,
                position_state: if f.absolute {
                    PositionState::Known
                } else {
                    reported.unwrap_or(PositionState::Assumed)
                },
                pier_side: Some(PierSide::East),
                tracking: false,
                slewing: f.slewing,
                parked: false,
                at_home: f.at_home,
                pulse_guiding: false,
                guide_rate: None,
                fault: None,
            })
        }
        fn slew(&mut self, _: Equatorial) -> Result<()> {
            let mut f = self.0.lock().unwrap();
            f.slews += 1;
            f.at_home = false;
            Ok(())
        }
        fn abort(&mut self) -> Result<()> {
            Ok(())
        }
        fn set_tracking(&mut self, _: bool) -> Result<()> {
            Ok(())
        }
        fn pulse_guide(&mut self, _: GuideDirection, _: u32) -> Result<()> {
            Ok(())
        }
        fn sync(&mut self, _: Equatorial) -> Result<()> {
            Ok(())
        }
        fn park(&mut self) -> Result<()> {
            Ok(())
        }
        fn find_home(&mut self) -> Result<()> {
            self.0.lock().unwrap().slewing = true;
            Ok(())
        }
        fn search_home(&mut self) -> Result<()> {
            let mut f = self.0.lock().unwrap();
            f.searched = true;
            f.slewing = true;
            Ok(())
        }
        fn set_home_here(&mut self) -> Result<()> {
            self.0.lock().unwrap().set_home = true;
            Ok(())
        }
        fn power_cycled(&self) -> Option<bool> {
            self.0.lock().unwrap().cycled
        }
        fn memory(&self) -> Value {
            self.0.lock().unwrap().memory.clone()
        }
        fn restore(&mut self, memory: &Value) {
            self.0.lock().unwrap().restored = memory.clone();
        }
    }

    fn fake(f: Fake) -> (Arc<Mutex<Fake>>, Box<dyn Mount>) {
        let shared = Arc::new(Mutex::new(f));
        let identity = Identity {
            model: "Fake".into(),
            firmware: "1".into(),
        };
        (shared.clone(), Box::new(Handle(shared, identity)))
    }

    fn target() -> Equatorial {
        Equatorial::new(5.0, 20.0).unwrap()
    }

    /// Close to where the fake mount points, for syncs.
    fn near() -> Equatorial {
        Equatorial::new(1.1, 3.0).unwrap()
    }

    fn refused(r: Result<()>) {
        let e = r.expect_err("motion was allowed").to_string();
        assert!(e.contains("position is unknown"), "{e}");
    }

    /// Opens, slews away from home, and reads the status, as a session
    /// that ends away from home does.
    fn session_away(path: &Path) {
        let (_, m) = fake(Fake {
            at_home: true,
            ..Fake::default()
        });
        let mut g = Guarded::open(m, Some(path.into())).unwrap();
        g.slew(target()).unwrap();
        g.status().unwrap();
    }

    #[test]
    fn without_a_state_file_the_position_is_assumed() {
        let (f, m) = fake(Fake {
            at_home: true,
            ..Fake::default()
        });
        let mut g = Guarded::open(m, None).unwrap();
        assert_eq!(g.status().unwrap().position_state, PositionState::Assumed);
        g.slew(target()).unwrap();
        assert_eq!(f.lock().unwrap().slews, 1);
    }

    #[test]
    fn powering_on_away_from_home_makes_the_position_unknown_until_home_is_set() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mount.state.json");
        session_away(&path);

        // the mount powered on where it stood and now calls that home
        let (f, m) = fake(Fake {
            at_home: true,
            ..Fake::default()
        });
        let mut g = Guarded::open(m, Some(path.clone())).unwrap();
        assert_eq!(g.status().unwrap().position_state, PositionState::Unknown);
        refused(g.slew(target()));
        refused(g.sync(target()));
        refused(g.park());
        refused(g.find_home());
        refused(g.set_tracking(true));
        g.set_tracking(false).unwrap();
        g.pulse_guide(GuideDirection::North, 100).unwrap();
        g.abort().unwrap();
        assert_eq!(f.lock().unwrap().slews, 0);

        // a crash now keeps it unknown
        drop(g);
        let (_, m) = fake(Fake {
            at_home: true,
            ..Fake::default()
        });
        let mut g = Guarded::open(m, Some(path.clone())).unwrap();
        assert_eq!(g.status().unwrap().position_state, PositionState::Unknown);

        // put at home by hand and told so
        g.set_home_here().unwrap();
        assert_eq!(g.status().unwrap().position_state, PositionState::Assumed);
        g.slew(target()).unwrap();
        drop(g);
        let (_, m) = fake(Fake::default());
        let mut g = Guarded::open(m, Some(path)).unwrap();
        assert_eq!(g.status().unwrap().position_state, PositionState::Assumed);
    }

    #[test]
    fn a_home_search_makes_the_position_known() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mount.state.json");
        session_away(&path);
        let (f, m) = fake(Fake {
            at_home: true,
            ..Fake::default()
        });
        let mut g = Guarded::open(m, Some(path.clone())).unwrap();
        assert_eq!(g.position_state(), PositionState::Unknown);
        g.search_home().unwrap();
        assert!(f.lock().unwrap().searched);
        assert_eq!(g.status().unwrap().position_state, PositionState::Unknown);
        // still searching: whatever the driver says, nothing yet
        f.lock().unwrap().reports = Some(PositionState::Known);
        assert_eq!(g.status().unwrap().position_state, PositionState::Unknown);
        {
            let mut f = f.lock().unwrap();
            f.slewing = false;
            f.at_home = true;
        }
        assert_eq!(g.status().unwrap().position_state, PositionState::Known);
        g.slew(target()).unwrap();
        g.status().unwrap();

        // a restart with the mount still powered keeps it known
        drop(g);
        let (_, m) = fake(Fake::default());
        let mut g = Guarded::open(m, Some(path)).unwrap();
        assert_eq!(g.status().unwrap().position_state, PositionState::Known);
    }

    #[test]
    fn a_search_that_stops_short_of_home_proves_nothing() {
        let (f, m) = fake(Fake::default());
        let mut g = Guarded::open(m, None).unwrap();
        g.search_home().unwrap();
        g.status().unwrap();
        f.lock().unwrap().slewing = false;
        assert_eq!(g.status().unwrap().position_state, PositionState::Assumed);
        f.lock().unwrap().at_home = true;
        assert_eq!(g.status().unwrap().position_state, PositionState::Assumed);
    }

    #[test]
    fn a_restart_with_the_count_kept_restores_the_driver() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mount.state.json");
        let (f, m) = fake(Fake {
            at_home: true,
            memory: json!({"offset": [0.25, -0.5]}),
            ..Fake::default()
        });
        let mut g = Guarded::open(m, Some(path.clone())).unwrap();
        g.slew(target()).unwrap();
        g.status().unwrap();
        f.lock().unwrap().memory = json!({"offset": [0.5, 1.0]});
        g.sync(near()).unwrap();
        drop(g);

        let (f, m) = fake(Fake::default());
        let mut g = Guarded::open(m, Some(path)).unwrap();
        assert_eq!(f.lock().unwrap().restored, json!({"offset": [0.5, 1.0]}));
        assert_eq!(g.status().unwrap().position_state, PositionState::Assumed);
        g.slew(target()).unwrap();
    }

    #[test]
    fn a_power_cut_right_after_a_slew_is_seen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mount.state.json");
        let (_, m) = fake(Fake {
            at_home: true,
            ..Fake::default()
        });
        let mut g = Guarded::open(m, Some(path.clone())).unwrap();
        g.slew(target()).unwrap();
        drop(g);
        let (_, m) = fake(Fake {
            at_home: true,
            ..Fake::default()
        });
        let g = Guarded::open(m, Some(path)).unwrap();
        assert_eq!(g.position_state(), PositionState::Unknown);
    }

    #[test]
    fn arriving_home_while_the_worker_was_gone_is_not_a_power_cut() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mount.state.json");
        let (f, m) = fake(Fake::default());
        let mut g = Guarded::open(m, Some(path.clone())).unwrap();
        g.find_home().unwrap();
        g.status().unwrap();
        drop(f);
        drop(g);
        let (_, m) = fake(Fake {
            at_home: true,
            ..Fake::default()
        });
        let g = Guarded::open(m, Some(path)).unwrap();
        assert_eq!(g.position_state(), PositionState::Assumed);
    }

    #[test]
    fn drivers_that_know_of_power_cuts_decide() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mount.state.json");
        // controller reset, last seen away from home
        session_away(&path);
        let (_, m) = fake(Fake {
            cycled: Some(true),
            ..Fake::default()
        });
        assert_eq!(
            Guarded::open(m, Some(path.clone()))
                .unwrap()
                .position_state(),
            PositionState::Unknown
        );
        std::fs::remove_file(&path).unwrap();

        // controller kept its count, even though it reports home
        session_away(&path);
        let (_, m) = fake(Fake {
            cycled: Some(false),
            at_home: true,
            ..Fake::default()
        });
        assert_eq!(
            Guarded::open(m, Some(path.clone()))
                .unwrap()
                .position_state(),
            PositionState::Assumed
        );

        // controller reset at home
        let (_, m) = fake(Fake {
            cycled: Some(true),
            at_home: true,
            ..Fake::default()
        });
        assert_eq!(
            Guarded::open(m, Some(path.clone()))
                .unwrap()
                .position_state(),
            PositionState::Assumed
        );

        // unknown, reading home because its count restarted, then a second
        // power cycle: still unknown
        std::fs::remove_file(&path).unwrap();
        session_away(&path);
        for _ in 0..2 {
            let (_, m) = fake(Fake {
                cycled: Some(true),
                at_home: true,
                ..Fake::default()
            });
            assert_eq!(
                Guarded::open(m, Some(path.clone()))
                    .unwrap()
                    .position_state(),
                PositionState::Unknown
            );
        }
    }

    #[test]
    fn a_driver_that_reports_the_count_lost_makes_it_unknown() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mount.state.json");
        let (f, m) = fake(Fake::default());
        let mut g = Guarded::open(m, Some(path.clone())).unwrap();
        g.slew(target()).unwrap();
        // moved by hand: the driver says so once
        f.lock().unwrap().reports = Some(PositionState::Unknown);
        assert_eq!(g.status().unwrap().position_state, PositionState::Unknown);
        assert_eq!(g.status().unwrap().position_state, PositionState::Unknown);
        refused(g.slew(target()));
        drop(g);
        let (_, m) = fake(Fake::default());
        let mut g = Guarded::open(m, Some(path)).unwrap();
        assert_eq!(g.status().unwrap().position_state, PositionState::Unknown);
        g.confirm_position().unwrap();
        assert_eq!(g.status().unwrap().position_state, PositionState::Assumed);
    }

    #[test]
    fn a_sync_far_from_the_reported_position_is_refused_and_loses_it() {
        let (_, m) = fake(Fake::default());
        let mut g = Guarded::open(m, None).unwrap();
        g.sync(near()).unwrap();
        assert_eq!(g.position_state(), PositionState::Assumed);
        let e = g.sync(target()).unwrap_err().to_string();
        assert!(
            e.contains("degrees from where the mount says it points"),
            "{e}"
        );
        assert_eq!(g.position_state(), PositionState::Unknown);
        refused(g.slew(target()));
        refused(g.sync(near()));
    }

    #[test]
    fn a_sync_does_not_hide_a_lost_count() {
        let (f, m) = fake(Fake::default());
        let mut g = Guarded::open(m, None).unwrap();
        f.lock().unwrap().reports = Some(PositionState::Unknown);
        refused(g.sync(near()));
        assert_eq!(g.status().unwrap().position_state, PositionState::Unknown);
    }

    #[test]
    fn absolute_encoders_are_always_known() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mount.state.json");
        std::fs::write(&path, b"{not json").unwrap();
        let (_, m) = fake(Fake {
            absolute: true,
            ..Fake::default()
        });
        let mut g = Guarded::open(m, Some(path)).unwrap();
        assert_eq!(g.status().unwrap().position_state, PositionState::Known);
        // a far sync corrects the model, not a lost count
        g.sync(target()).unwrap();
        assert_eq!(g.status().unwrap().position_state, PositionState::Known);
    }

    #[test]
    fn a_damaged_state_file_trusts_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mount.state.json");
        std::fs::write(&path, b"{not json").unwrap();
        let (_, m) = fake(Fake::default());
        let mut g = Guarded::open(m, Some(path)).unwrap();
        refused(g.slew(target()));
        // after the mount's own homing, or a plate solve, the user confirms
        g.confirm_position().unwrap();
        assert_eq!(g.position_state(), PositionState::Assumed);
        g.slew(target()).unwrap();
    }
}
