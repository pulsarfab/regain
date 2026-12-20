//! Alpaca Telescope backed by a `regain-device VENDOR mount serve` worker.
//!
//! Each mount slot keeps its device number and UUID. The worker owns the
//! serial port or TCP connection; this side translates ITelescopeV3 into the
//! worker's JSON commands and never retries a motion command. Sync slews wait
//! with the device lock released, so AbortSlew always gets through.
use crate::device::{Params, error, unsupported};
use anyhow::{Result, ensure};
use regain_core::accessory::AccessoryWorker as Worker;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    io::Write,
    path::PathBuf,
    process::Stdio,
    sync::Mutex as SyncMutex,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::{process::Command, sync::Mutex};
use uuid::Uuid;

/// Sidereal rate in arcseconds of RA per SI second.
const SIDEREAL_ARCSEC_PER_SECOND: f64 = 15.041067;
/// Longest wait for a synchronous slew, park or home.
const MOTION_TIMEOUT: Duration = Duration::from_secs(300);
/// Status is read from the worker at most this often.
const STATUS_AGE: Duration = Duration::from_millis(250);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Vendor {
    #[serde(rename = "zwo")]
    Zwo,
    #[serde(rename = "ioptron")]
    Ioptron,
    #[serde(rename = "skywatcher")]
    Skywatcher,
    #[serde(rename = "10micron")]
    TenMicron,
}
impl Vendor {
    pub fn worker(self) -> &'static str {
        match self {
            Self::Zwo => "zwo",
            Self::Ioptron => "ioptron",
            Self::Skywatcher => "skywatcher",
            Self::TenMicron => "10micron",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Zwo => "ZWO AM mount",
            Self::Ioptron => "iOptron mount",
            Self::Skywatcher => "Sky-Watcher mount",
            Self::TenMicron => "10Micron mount",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SiteProfile {
    pub latitude: f64,
    /// Degrees, east positive.
    pub longitude: f64,
    #[serde(default)]
    pub elevation: f64,
}
impl SiteProfile {
    fn valid(&self) -> bool {
        (-90.0..=90.0).contains(&self.latitude)
            && (-180.0..=180.0).contains(&self.longitude)
            && (-300.0..=10000.0).contains(&self.elevation)
    }
}

/// One persisted mount slot.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MountSlot {
    pub number: usize,
    pub vendor: Vendor,
    pub unique_id: String,
    /// Serial port, such as `COM4` or `/dev/ttyUSB0`.
    #[serde(default)]
    pub port: Option<String>,
    /// `HOST:PORT` for mounts on the network.
    #[serde(default)]
    pub tcp: Option<String>,
    #[serde(default)]
    pub baud: Option<u32>,
    #[serde(default)]
    pub site: Option<SiteProfile>,
}
impl MountSlot {
    fn configured(&self, simulate: bool) -> bool {
        simulate || self.port.is_some() || self.tcp.is_some()
    }
    fn validate(&self) -> Result<()> {
        ensure!(
            Uuid::parse_str(&self.unique_id).is_ok(),
            "Invalid mount UUID"
        );
        ensure!(
            !(self.port.is_some() && self.tcp.is_some()),
            error(0x401, "Choose a serial port or a network address, not both")
        );
        for v in [&self.port, &self.tcp].into_iter().flatten() {
            ensure!(
                !v.is_empty()
                    && v.len() <= 256
                    && !v.starts_with('-')
                    && !v.chars().any(char::is_control),
                error(0x401, "Invalid mount address")
            );
        }
        ensure!(
            self.baud.is_none_or(|b| (1200..=921600).contains(&b)),
            error(0x401, "Baud rate must be 1200 to 921600")
        );
        ensure!(
            self.site.is_none_or(|s| s.valid()),
            error(0x401, "Site is out of range")
        );
        Ok(())
    }
}

/// The persisted mount slots, in `<profiles>.mounts.json`.
pub struct Mounts {
    path: Option<PathBuf>,
    values: SyncMutex<Vec<MountSlot>>,
}
impl Mounts {
    pub fn new(base: Option<PathBuf>) -> Result<Self> {
        let path = base.map(|p| p.with_extension("mounts.json"));
        let values: Vec<MountSlot> = match &path {
            Some(p) if p.exists() => serde_json::from_slice(&std::fs::read(p)?)?,
            _ => Vec::new(),
        };
        let (mut numbers, mut ids) = (HashSet::new(), HashSet::new());
        for slot in &values {
            slot.validate()?;
            ensure!(
                slot.number <= u32::MAX as usize && numbers.insert(slot.number),
                "Invalid or duplicate mount number"
            );
            ensure!(ids.insert(slot.unique_id.clone()), "Duplicate mount UUID");
        }
        Ok(Self {
            path,
            values: SyncMutex::new(values),
        })
    }
    pub fn all(&self) -> Vec<MountSlot> {
        self.values.lock().unwrap().clone()
    }
    /// Where a slot's worker keeps the mount's position state and its
    /// driver's memory between sessions: beside the slots file.
    pub fn state_path(&self, slot: &MountSlot) -> Option<PathBuf> {
        self.path
            .as_ref()
            .map(|p| p.with_extension(format!("{}.state.json", slot.unique_id)))
    }
    pub fn get(&self, number: usize) -> Option<MountSlot> {
        self.values
            .lock()
            .unwrap()
            .iter()
            .find(|s| s.number == number)
            .cloned()
    }
    pub fn add(&self, vendor: Vendor) -> Result<usize> {
        let mut values = self.values.lock().unwrap();
        let number = values
            .iter()
            .map(|s| s.number)
            .max()
            .map_or(Some(0), |n| n.checked_add(1))
            .filter(|n| *n <= u32::MAX as usize)
            .ok_or_else(|| anyhow::anyhow!("No more device numbers"))?;
        let mut next = values.clone();
        next.push(MountSlot {
            number,
            vendor,
            unique_id: Uuid::new_v4().to_string(),
            port: None,
            tcp: None,
            baud: None,
            site: None,
        });
        self.write(&next)?;
        *values = next;
        Ok(number)
    }
    /// Replace a slot's settings, keeping its number, vendor and UUID.
    pub fn update(&self, mut slot: MountSlot) -> Result<()> {
        let mut values = self.values.lock().unwrap();
        let index = values
            .iter()
            .position(|s| s.number == slot.number)
            .ok_or_else(|| error(0x401, "Unknown mount slot"))?;
        slot.vendor = values[index].vendor;
        slot.unique_id = values[index].unique_id.clone();
        slot.validate()?;
        let mut next = values.clone();
        next[index] = slot;
        self.write(&next)?;
        *values = next;
        Ok(())
    }
    fn write(&self, values: &[MountSlot]) -> Result<()> {
        if let Some(path) = &self.path {
            let dir = path.parent().unwrap();
            std::fs::create_dir_all(dir)?;
            let mut temp = tempfile::NamedTempFile::new_in(dir)?;
            temp.write_all(&serde_json::to_vec_pretty(values)?)?;
            temp.as_file().sync_all()?;
            temp.persist(path)?;
        }
        Ok(())
    }
}

fn unix_now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

/// Local apparent sidereal time in hours, from the low-precision GMST formula.
pub fn local_sidereal_time(unix: f64, longitude: f64) -> f64 {
    let days = unix / 86400.0 - 10957.5; // days since J2000.0
    (18.697374558 + 24.06570982441908 * days + longitude / 15.0).rem_euclid(24.0)
}

/// Altitude and azimuth in degrees, azimuth from north through east.
pub fn alt_az(ra_hours: f64, dec_degrees: f64, lst_hours: f64, latitude: f64) -> (f64, f64) {
    let ha = ((lst_hours - ra_hours) * 15.0).to_radians();
    let (dec, lat) = (dec_degrees.to_radians(), latitude.to_radians());
    let sin_alt = dec.sin() * lat.sin() + dec.cos() * lat.cos() * ha.cos();
    let alt = sin_alt.clamp(-1.0, 1.0).asin();
    let y = -dec.cos() * ha.sin();
    let x = dec.sin() * lat.cos() - dec.cos() * lat.sin() * ha.cos();
    (alt.to_degrees(), y.atan2(x).to_degrees().rem_euclid(360.0))
}

#[derive(Clone, Default)]
struct Cached {
    status: Value,
    read: Option<Instant>,
}

struct Session {
    worker: Worker,
    capabilities: Value,
    identity: Value,
}

struct State {
    session: Option<Session>,
    clients: HashSet<u32>,
    cached: Cached,
    target: (Option<f64>, Option<f64>),
    settle_seconds: i64,
    settle_until: Option<Instant>,
    was_slewing: bool,
}

pub struct Telescope {
    number: usize,
    executable: PathBuf,
    simulate: bool,
    state: Mutex<State>,
}

/// Refused motion while the worker reports the position unknown; the
/// worker's guard words it the same way.
const UNKNOWN_POSITION: &str = "The mount's position is unknown: it lost its count away from home. Search for home, or put the mount at its home position by hand and set home (action Regain.Mount.SetHome), or confirm it after the mount's own homing or a plate solve (action Regain.Mount.ConfirmPosition)";

/// What a request left to do once the device lock is released.
enum After {
    Nothing,
    /// Wait for the motion a synchronous slew, park or home started.
    Wait(&'static str),
}

fn caps(s: &Session, key: &str) -> bool {
    s.capabilities[key] == true
}

impl Telescope {
    pub fn new(number: usize, directory: PathBuf, simulate: bool) -> Self {
        Self {
            number,
            executable: directory.join(if cfg!(windows) {
                "regain-device.exe"
            } else {
                "regain-device"
            }),
            simulate,
            state: Mutex::new(State {
                session: None,
                clients: HashSet::new(),
                cached: Cached::default(),
                target: (None, None),
                settle_seconds: 0,
                settle_until: None,
                was_slewing: false,
            }),
        }
    }
    fn name(slot: &MountSlot) -> String {
        format!("PulsarFab regain {}", slot.vendor.label())
    }
    pub async fn setup(&self, slot: &MountSlot) -> Value {
        let s = self.state.lock().await;
        json!({
            "name": Self::name(slot),
            "slot": slot.number,
            "profile": slot,
            "connected": !s.clients.is_empty(),
            "identity": s.session.as_ref().map(|v| v.identity.clone()),
            "simulation": self.simulate,
        })
    }
    pub fn configured(&self, slot: &MountSlot) -> Option<Value> {
        slot.configured(self.simulate).then(|| {
            json!({"DeviceName":Self::name(slot),"DeviceType":"Telescope",
                "DeviceNumber":slot.number,"UniqueID":slot.unique_id})
        })
    }
    pub async fn connected(&self) -> bool {
        !self.state.lock().await.clients.is_empty()
    }
    fn command(&self, slot: &MountSlot, state: Option<PathBuf>) -> Result<Command> {
        let mut c = Command::new(&self.executable);
        c.args([slot.vendor.worker(), "mount", "serve"]);
        // a simulated mount starts at home every time: its state would mislead
        if !self.simulate
            && let Some(state) = state
        {
            c.arg("--state").arg(state);
        }
        if self.simulate {
            c.arg("--simulate");
        } else if let Some(port) = &slot.port {
            c.arg("--port").arg(port);
            if let Some(baud) = slot.baud {
                c.arg("--baud").arg(baud.to_string());
            }
        } else if let Some(tcp) = &slot.tcp {
            c.arg("--tcp").arg(tcp);
        } else {
            return Err(error(
                0x40B,
                "Set the mount's serial port or network address on the setup page first",
            ));
        }
        if let Some(site) = &slot.site {
            c.arg("--site")
                .arg(format!("{},{}", site.latitude, site.longitude));
        } else if slot.vendor == Vendor::Skywatcher {
            return Err(error(
                0x40B,
                "Set the site on the setup page first: Sky-Watcher pointing depends on it",
            ));
        }
        c.kill_on_drop(true)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());
        #[cfg(windows)]
        c.creation_flags(0x08000000);
        Ok(c)
    }
    async fn connect(
        &self,
        s: &mut State,
        slot: &MountSlot,
        state: Option<PathBuf>,
        client: u32,
        on: bool,
    ) -> Result<()> {
        if !on {
            s.clients.remove(&client);
            if s.clients.is_empty()
                && let Some(session) = s.session.take()
            {
                // Closing stdin makes the worker stop any slew; tracking is left alone.
                session.worker.close().await;
                s.cached = Cached::default();
            }
            return Ok(());
        }
        if s.session.is_some() {
            s.clients.insert(client);
            return Ok(());
        }
        let child = self.command(slot, state)?.spawn()?;
        let mut worker = Worker::new(child)?;
        let opened: Result<(Value, Value)> = async {
            let identity = worker.request(json!({"command":"identity"})).await?;
            let capabilities = worker.request(json!({"command":"capabilities"})).await?;
            worker.request(json!({"command":"status"})).await?;
            Ok((identity, capabilities))
        }
        .await;
        match opened {
            Ok((identity, capabilities)) => {
                s.session = Some(Session {
                    worker,
                    capabilities,
                    identity,
                });
                s.cached = Cached::default();
                s.clients.insert(client);
                Ok(())
            }
            Err(e) => {
                worker.close().await;
                Err(e)
            }
        }
    }
    async fn send(s: &mut State, request: Value) -> Result<Value> {
        let session = s
            .session
            .as_mut()
            .ok_or_else(|| error(0x407, "Mount is disconnected"))?;
        let result = session
            .worker
            .request_with_timeout(request, Duration::from_secs(15))
            .await;
        s.cached.read = None;
        result.map_err(|e| error(0x500, format!("{e:#}")))
    }
    async fn status(&self, s: &mut State) -> Result<Value> {
        if s.cached.read.is_none_or(|t| t.elapsed() >= STATUS_AGE) {
            let status = Self::send(s, json!({"command":"status"})).await?;
            let slewing = status["slewing"] == true;
            if s.was_slewing && !slewing && s.settle_seconds > 0 {
                s.settle_until =
                    Some(Instant::now() + Duration::from_secs(s.settle_seconds as u64));
            }
            s.was_slewing = slewing;
            s.cached = Cached {
                status,
                read: Some(Instant::now()),
            };
        }
        let status = s.cached.status.clone();
        if let Some(fault) = status["fault"].as_str() {
            return Err(error(0x500, format!("Mount fault: {fault}")));
        }
        Ok(status)
    }
    fn slewing(s: &State, status: &Value) -> bool {
        status["slewing"] == true || s.settle_until.is_some_and(|t| Instant::now() < t)
    }
    fn site(slot: &MountSlot) -> Result<SiteProfile> {
        slot.site
            .ok_or_else(|| error(0x402, "The site has not been set"))
    }
    /// Answers one Alpaca request; a synchronous motion returns once it finishes.
    pub async fn request(
        &self,
        mounts: &Mounts,
        number: usize,
        member: &str,
        put: bool,
        p: &Params,
    ) -> Result<Value> {
        let (value, after) = self.request_locked(mounts, number, member, put, p).await?;
        if let After::Wait(what) = after {
            self.wait(what).await?;
        }
        Ok(value)
    }
    async fn wait(&self, what: &str) -> Result<()> {
        let started = Instant::now();
        loop {
            tokio::time::sleep(Duration::from_millis(250)).await;
            let mut s = self.state.lock().await;
            if s.session.is_none() {
                return Err(error(0x407, "Mount disconnected while moving"));
            }
            let status = self.status(&mut s).await?;
            let done = match what {
                "park" => status["parked"] == true && status["slewing"] == false,
                "home" => status["at_home"] == true && status["slewing"] == false,
                _ => !Self::slewing(&s, &status),
            };
            if done {
                return Ok(());
            }
            if started.elapsed() > MOTION_TIMEOUT {
                let _ = Self::send(&mut s, json!({"command":"abort"})).await;
                return Err(error(
                    0x500,
                    format!("The mount did not finish the {what} in time; motion aborted"),
                ));
            }
        }
    }
    async fn request_locked(
        &self,
        mounts: &Mounts,
        number: usize,
        member: &str,
        put: bool,
        p: &Params,
    ) -> Result<(Value, After)> {
        let slot = mounts
            .get(number)
            .ok_or_else(|| error(0x401, "Unknown mount slot"))?;
        debug_assert_eq!(slot.number, self.number);
        let mut s = self.state.lock().await;
        if let Some(session) = s.session.as_mut()
            && session.worker.child.try_wait()?.is_some()
        {
            s.session = None;
            s.clients.clear();
            s.cached = Cached::default();
        }
        let client = p.optional_id("ClientID")?;
        let done = |v: Value| Ok((v, After::Nothing));
        if member == "connected" {
            if put {
                let state = mounts.state_path(&slot);
                self.connect(&mut s, &slot, state, client, p.boolean("Connected")?)
                    .await?;
                return done(Value::Null);
            }
            return done(json!(s.clients.contains(&client)));
        }
        if !put {
            match member {
                "name" => return done(json!(Self::name(&slot))),
                "description" => {
                    let model = s
                        .session
                        .as_ref()
                        .and_then(|v| v.identity["model"].as_str())
                        .unwrap_or(slot.vendor.label())
                        .to_string();
                    return done(json!(model));
                }
                "driverinfo" => {
                    return done(json!(
                        "PulsarFab regain native Rust mount driver (preview: simulator-tested)"
                    ));
                }
                "driverversion" => return done(json!(env!("CARGO_PKG_VERSION"))),
                "interfaceversion" => return done(json!(3)),
                "supportedactions" => {
                    return done(json!([
                        "Regain.Mount.Status",
                        "Regain.Mount.SetHome",
                        "Regain.Mount.ConfirmPosition"
                    ]));
                }
                // Static properties that ASCOM allows before connection.
                "alignmentmode" => return done(json!(2)), // German polar
                "equatorialsystem" => return done(json!(1)), // JNow, as LX200 mounts report
                "canslewaltaz"
                | "canslewaltazasync"
                | "cansyncaltaz"
                | "cansetpierside"
                | "cansetdeclinationrate"
                | "cansetrightascensionrate"
                | "cansetpark" => {
                    return done(json!(false));
                }
                "canslew" | "canslewasync" | "cansettracking" => return done(json!(true)),
                "trackingrates" => return done(json!([0])),
                "aperturearea" | "aperturediameter" | "focallength" => {
                    return Err(unsupported(member));
                }
                "sitelatitude" => return done(json!(Self::site(&slot)?.latitude)),
                "sitelongitude" => return done(json!(Self::site(&slot)?.longitude)),
                "siteelevation" => return done(json!(Self::site(&slot)?.elevation)),
                "slewsettletime" => return done(json!(s.settle_seconds)),
                "doesrefraction" => return done(json!(false)),
                "utcdate" => {
                    return done(json!(
                        chrono::Utc::now()
                            .format("%Y-%m-%dT%H:%M:%S%.3fZ")
                            .to_string()
                    ));
                }
                "canmoveaxis" => {
                    let axis = p.integer("Axis")?;
                    ensure!(
                        (0..=2).contains(&axis),
                        error(0x401, "Axis must be 0, 1 or 2")
                    );
                    return done(json!(false));
                }
                "axisrates" => {
                    let axis = p.integer("Axis")?;
                    ensure!(
                        (0..=2).contains(&axis),
                        error(0x401, "Axis must be 0, 1 or 2")
                    );
                    return done(json!([]));
                }
                _ => (),
            }
        } else {
            // Settings that do not need the mount.
            match member {
                "slewsettletime" => {
                    let v = p.integer("SlewSettleTime")?;
                    ensure!(
                        (0..=600).contains(&v),
                        error(0x401, "Slew settle time must be 0 to 600 seconds")
                    );
                    s.settle_seconds = v;
                    return done(Value::Null);
                }
                "doesrefraction" => {
                    ensure!(
                        !p.boolean("DoesRefraction")?,
                        error(0x400, "Refraction correction is not supported")
                    );
                    return done(Value::Null);
                }
                "targetrightascension" => {
                    let v = p.number("TargetRightAscension")?;
                    ensure!(
                        (0.0..24.0).contains(&v),
                        error(0x401, "Target RA must be 0 to 24 hours")
                    );
                    s.target.0 = Some(v);
                    return done(Value::Null);
                }
                "targetdeclination" => {
                    let v = p.number("TargetDeclination")?;
                    ensure!(
                        (-90.0..=90.0).contains(&v),
                        error(0x401, "Target declination must be -90 to 90 degrees")
                    );
                    s.target.1 = Some(v);
                    return done(Value::Null);
                }
                "trackingrate" => {
                    ensure!(
                        p.integer("TrackingRate")? == 0,
                        error(0x401, "Only the sidereal tracking rate is supported")
                    );
                    return done(Value::Null);
                }
                "rightascensionrate" | "declinationrate" => {
                    let key = if member == "rightascensionrate" {
                        "RightAscensionRate"
                    } else {
                        "DeclinationRate"
                    };
                    ensure!(p.number(key)? == 0.0, unsupported(member));
                    return done(Value::Null);
                }
                "moveaxis" | "setpark" | "sideofpier" | "slewtoaltaz" | "slewtoaltazasync"
                | "synctoaltaz" => return Err(unsupported(member)),
                _ => (),
            }
        }
        if !put {
            match member {
                "targetrightascension" => {
                    return done(json!(
                        s.target
                            .0
                            .ok_or_else(|| error(0x402, "Target RA has not been set"))?
                    ));
                }
                "targetdeclination" => {
                    return done(json!(s.target.1.ok_or_else(|| error(
                        0x402,
                        "Target declination has not been set"
                    ))?));
                }
                _ => (),
            }
        }
        ensure!(
            s.clients.contains(&client),
            error(0x407, "This telescope client is not connected")
        );
        if !put {
            let session = s.session.as_ref().unwrap();
            let flag = |k| Ok((json!(caps(session, k)), After::Nothing));
            match member {
                "canfindhome" => {
                    let find = caps(session, "home") || caps(session, "home_search");
                    return done(json!(find));
                }
                "canpark" => return flag("park"),
                "canunpark" => return flag("unpark"),
                "cansync" => return flag("sync"),
                "canpulseguide" => return flag("pulse_guide"),
                "cansetguiderates" => return flag("set_guide_rate"),
                _ => (),
            }
            let status = self.status(&mut s).await?;
            let position = &status["position"];
            let ra = position["ra_hours"].as_f64().unwrap_or(0.0);
            let dec = position["dec_degrees"].as_f64().unwrap_or(0.0);
            let guide_rate = || -> Result<Value> {
                let rate = status["guide_rate"]
                    .as_f64()
                    .ok_or_else(|| error(0x400, "This mount does not report its guide rate"))?;
                Ok(json!(rate * SIDEREAL_ARCSEC_PER_SECOND / 3600.0))
            };
            return done(match member {
                "rightascension" => json!(ra),
                "declination" => json!(dec),
                "tracking" => status["tracking"].clone(),
                "slewing" => json!(Self::slewing(&s, &status)),
                "atpark" => status["parked"].clone(),
                "athome" => status["at_home"].clone(),
                "ispulseguiding" => status["pulse_guiding"].clone(),
                "sideofpier" => json!(match status["pier_side"].as_str() {
                    Some("east") => 0,
                    Some("west") => 1,
                    _ => -1,
                }),
                "trackingrate" => json!(0),
                "rightascensionrate" | "declinationrate" => json!(0.0),
                "guideraterightascension" | "guideratedeclination" => guide_rate()?,
                "siderealtime" => {
                    json!(local_sidereal_time(
                        unix_now(),
                        Self::site(&slot)?.longitude
                    ))
                }
                "altitude" | "azimuth" => {
                    let site = Self::site(&slot)?;
                    let (alt, az) = alt_az(
                        ra,
                        dec,
                        local_sidereal_time(unix_now(), site.longitude),
                        site.latitude,
                    );
                    json!(if member == "altitude" { alt } else { az })
                }
                "destinationsideofpier" => return Err(unsupported(member)),
                _ => return Err(unsupported(member)),
            });
        }
        // Commands to the mount.
        let status = self.status(&mut s).await?;
        let is_parked = status["parked"] == true;
        let motion = matches!(
            member,
            "slewtocoordinates"
                | "slewtocoordinatesasync"
                | "slewtotarget"
                | "slewtotargetasync"
                | "synctocoordinates"
                | "synctotarget"
                | "pulseguide"
                | "findhome"
        );
        ensure!(
            !(motion && is_parked),
            error(0x408, "The mount is parked; unpark it first")
        );
        let (capabilities, identity) = {
            let session = s.session.as_ref().unwrap();
            (session.capabilities.clone(), session.identity.clone())
        };
        let can = |k: &str| capabilities[k] == true;
        let need = |k: &str| -> Result<()> {
            ensure!(can(k), unsupported(member));
            Ok(())
        };
        // The worker refuses these too; refused here they carry ASCOM's
        // invalid-operation error rather than a driver error.
        if status["position_state"] == "unknown" {
            let moves = matches!(
                member,
                "slewtocoordinates"
                    | "slewtocoordinatesasync"
                    | "slewtotarget"
                    | "slewtotargetasync"
                    | "synctocoordinates"
                    | "synctotarget"
                    | "park"
            ) || (member == "findhome" && !can("home_search"))
                || (member == "tracking" && p.boolean("Tracking")?);
            ensure!(!moves, error(0x40B, UNKNOWN_POSITION));
        }
        let (request, after) = match member {
            "abortslew" => (json!({"command":"abort"}), After::Nothing),
            "tracking" => (
                json!({"command":"tracking","enabled":p.boolean("Tracking")?}),
                After::Nothing,
            ),
            "slewtocoordinates" | "slewtocoordinatesasync" | "synctocoordinates" => {
                let ra = p.number("RightAscension")?;
                let dec = p.number("Declination")?;
                ensure!(
                    (0.0..24.0).contains(&ra) && (-90.0..=90.0).contains(&dec),
                    error(0x401, "Coordinates are out of range")
                );
                s.target = (Some(ra), Some(dec));
                Self::motion_request(&capabilities, &status, member, ra, dec)?
            }
            "slewtotarget" | "slewtotargetasync" | "synctotarget" => {
                let (Some(ra), Some(dec)) = s.target else {
                    return Err(error(0x402, "Set the target RA and declination first"));
                };
                Self::motion_request(&capabilities, &status, member, ra, dec)?
            }
            "pulseguide" => {
                need("pulse_guide")?;
                let direction = match p.integer("Direction")? {
                    0 => "north",
                    1 => "south",
                    2 => "east",
                    3 => "west",
                    _ => return Err(error(0x401, "Direction must be 0 to 3")),
                };
                let ms = p.integer("Duration")?;
                ensure!(
                    (0..=9999).contains(&ms),
                    error(0x401, "Pulse duration must be 0 to 9999 ms")
                );
                if ms == 0 {
                    return done(Value::Null);
                }
                (
                    json!({"command":"pulse","direction":direction,"ms":ms}),
                    After::Nothing,
                )
            }
            "guideraterightascension" | "guideratedeclination" => {
                need("set_guide_rate")?;
                let key = if member == "guideraterightascension" {
                    "GuideRateRightAscension"
                } else {
                    "GuideRateDeclination"
                };
                let rate = p.number(key)? * 3600.0 / SIDEREAL_ARCSEC_PER_SECOND;
                ensure!(
                    (0.1 - 1e-6..=1.0 + 1e-6).contains(&rate),
                    error(0x401, "Guide rate must be 0.1 to 1.0 times sidereal")
                );
                (
                    json!({"command":"guide_rate","rate":rate.clamp(0.1, 1.0)}),
                    After::Nothing,
                )
            }
            "park" => {
                need("park")?;
                if is_parked {
                    return done(Value::Null);
                }
                (json!({"command":"park"}), After::Wait("park"))
            }
            "unpark" => {
                need("unpark")?;
                if !is_parked {
                    return done(Value::Null);
                }
                (json!({"command":"unpark"}), After::Nothing)
            }
            // ASCOM's FindHome locates home: with home sensors, a search,
            // which re-establishes the position; otherwise a slew to the
            // home the mount already knows
            "findhome" => {
                if can("home_search") {
                    (json!({"command":"home_search"}), After::Wait("home"))
                } else {
                    need("home")?;
                    (json!({"command":"home"}), After::Wait("home"))
                }
            }
            "sitelatitude" | "sitelongitude" | "siteelevation" => {
                let mut next = slot.clone();
                let mut site = slot.site.unwrap_or(SiteProfile {
                    latitude: 0.0,
                    longitude: 0.0,
                    elevation: 0.0,
                });
                match member {
                    "sitelatitude" => site.latitude = p.number("SiteLatitude")?,
                    "sitelongitude" => site.longitude = p.number("SiteLongitude")?,
                    _ => site.elevation = p.number("SiteElevation")?,
                }
                ensure!(site.valid(), error(0x401, "Site is out of range"));
                next.site = Some(site);
                mounts.update(next)?;
                if member == "siteelevation" || !can("set_site") {
                    return done(Value::Null);
                }
                (
                    json!({"command":"site","latitude":site.latitude,"longitude":site.longitude}),
                    After::Nothing,
                )
            }
            "utcdate" => {
                let text = p.string("UTCDate")?;
                let time = chrono::DateTime::parse_from_rfc3339(text)
                    .map_err(|_| error(0x401, "UTCDate must be an ISO 8601 UTC time"))?;
                if !can("set_time") {
                    return Err(unsupported(member));
                }
                let offset = chrono::Local::now().offset().local_minus_utc() as f64 / 3600.0;
                (
                    json!({"command":"time","unix_seconds":time.timestamp(),"utc_offset_hours":offset}),
                    After::Nothing,
                )
            }
            "action" => {
                let name = p.string("Action")?;
                if name.eq_ignore_ascii_case("Regain.Mount.SetHome") {
                    ensure!(
                        can("set_home"),
                        error(0x40C, "This mount cannot take its position as home")
                    );
                    Self::send(&mut s, json!({"command":"set_home"})).await?;
                    return done(json!(""));
                }
                if name.eq_ignore_ascii_case("Regain.Mount.ConfirmPosition") {
                    Self::send(&mut s, json!({"command":"confirm_position"})).await?;
                    return done(json!(""));
                }
                ensure!(
                    name.eq_ignore_ascii_case("Regain.Mount.Status"),
                    error(0x40C, "Unsupported telescope action")
                );
                let mut status = status;
                status["identity"] = identity;
                status["capabilities"] = capabilities;
                return done(json!(status.to_string()));
            }
            _ => return Err(unsupported(member)),
        };
        if matches!(after, After::Wait(_)) || member.starts_with("slew") {
            s.settle_until = None;
        }
        Self::send(&mut s, request).await?;
        if member.starts_with("slew") {
            s.was_slewing = true;
        }
        Ok((Value::Null, after))
    }
    fn motion_request(
        capabilities: &Value,
        status: &Value,
        member: &str,
        ra: f64,
        dec: f64,
    ) -> Result<(Value, After)> {
        if member.starts_with("sync") {
            ensure!(capabilities["sync"] == true, unsupported(member));
            return Ok((
                json!({"command":"sync","ra_hours":ra,"dec_degrees":dec}),
                After::Nothing,
            ));
        }
        ensure!(
            status["tracking"] == true,
            error(0x40B, "Turn tracking on before slewing to coordinates")
        );
        Ok((
            json!({"command":"slew","ra_hours":ra,"dec_degrees":dec}),
            if member.ends_with("async") {
                After::Nothing
            } else {
                After::Wait("slew")
            },
        ))
    }
    pub async fn shutdown(&self) {
        let mut s = self.state.lock().await;
        s.clients.clear();
        if let Some(session) = s.session.take() {
            session.worker.close().await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn slots_persist_and_validate() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("cameras.json");
        let mounts = Mounts::new(Some(base.clone())).unwrap();
        assert_eq!(mounts.add(Vendor::Zwo).unwrap(), 0);
        assert_eq!(mounts.add(Vendor::Skywatcher).unwrap(), 1);
        let mut slot = mounts.get(1).unwrap();
        slot.port = Some("COM5".into());
        slot.site = Some(SiteProfile {
            latitude: 37.0,
            longitude: -122.0,
            elevation: 10.0,
        });
        slot.vendor = Vendor::Zwo; // ignored: the vendor stays with the slot
        mounts.update(slot.clone()).unwrap();
        let reopened = Mounts::new(Some(base)).unwrap();
        let got = reopened.get(1).unwrap();
        assert_eq!(got.vendor, Vendor::Skywatcher);
        assert_eq!(got.port.as_deref(), Some("COM5"));
        assert_eq!(got.unique_id, mounts.get(1).unwrap().unique_id);
        let state = reopened.state_path(&got).unwrap();
        assert_eq!(state.parent(), Some(dir.path()));
        assert_eq!(
            state.file_name().unwrap().to_str().unwrap(),
            format!("cameras.mounts.{}.state.json", got.unique_id)
        );
        assert_eq!(Mounts::new(None).unwrap().state_path(&got), None);
        let mut bad = got.clone();
        bad.tcp = Some("10.0.0.2:3490".into());
        assert!(reopened.update(bad).is_err());
        let mut bad = got.clone();
        bad.port = Some("--simulate".into());
        assert!(reopened.update(bad).is_err());
        let mut bad = got;
        bad.site.as_mut().unwrap().latitude = 91.0;
        assert!(reopened.update(bad).is_err());
    }
    #[test]
    fn sidereal_time_and_horizon() {
        // 2025-01-01 00:00 UT at Greenwich.
        let lst = local_sidereal_time(1735689600.0, 0.0);
        assert!((lst - 6.7266).abs() < 0.001, "{lst}");
        // An object on the meridian at the zenith.
        let (alt, _) = alt_az(5.0, 40.0, 5.0, 40.0);
        assert!((alt - 90.0).abs() < 1e-6);
        // On the meridian south of the zenith: azimuth 180.
        let (alt, az) = alt_az(5.0, 0.0, 5.0, 40.0);
        assert!((alt - 50.0).abs() < 1e-6 && (az - 180.0).abs() < 1e-6);
        // Six hours east of the meridian on the equator: rising due east.
        let (alt, az) = alt_az(11.0, 0.0, 5.0, 40.0);
        assert!(alt.abs() < 1e-6 && (az - 90.0).abs() < 1e-6, "{alt} {az}");
    }
}
