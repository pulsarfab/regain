//! The JSON-line mount worker that `regain-device VENDOR mount` runs.
//!
//! Requests are one JSON object per line on stdin, as regain's accessory
//! workers take them; replies are `{"ok":true,"result":...}` or
//! `{"ok":false,"error":"..."}`. Commands:
//!
//! - `identity`, `capabilities`, `status`
//! - `slew {ra_hours, dec_degrees}`, `sync {ra_hours, dec_degrees}`, `abort`
//! - `tracking {enabled}`
//! - `pulse {direction: north|south|east|west, ms}`
//! - `guide_rate {rate}` (fraction of sidereal)
//! - `park`, `unpark`, `home` (slew to the home the mount knows)
//! - `home_search` (search for home with home sensors), `set_home` (take
//!   the present position as home, for a mount put there by hand),
//!   `confirm_position` (accept the position after the mount's own homing
//!   or a plate solve)
//! - `site {latitude, longitude}`, `time {unix_seconds, utc_offset_hours}`
//!
//! Every driver runs inside a [`Guarded`] mount, which keeps the position
//! state in the `--state` file and refuses motion while the position is
//! unknown (see [`crate::guard`]).
//!
//! When the parent closes stdin the worker stops any slew before exiting;
//! it leaves tracking as it was.
use crate::guard::Guarded;
use crate::{Equatorial, GuideDirection, Mount, Site};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::time::Duration;

fn number(v: &Value, key: &str) -> Result<f64> {
    v.get(key)
        .and_then(Value::as_f64)
        .with_context(|| format!("Expected number {key}"))
}

fn only(v: &Value, keys: &[&str]) -> Result<()> {
    let object = v.as_object().context("Expected a JSON object")?;
    for k in object.keys() {
        ensure!(
            k == "command" || keys.contains(&k.as_str()),
            "Unknown field {k}"
        );
    }
    Ok(())
}

/// Answers one request.
pub fn request(mount: &mut dyn Mount, v: Value) -> Result<Value> {
    let command = v["command"].as_str().unwrap_or("");
    match command {
        "identity" => return Ok(serde_json::to_value(mount.identity())?),
        "capabilities" => return Ok(serde_json::to_value(mount.capabilities())?),
        "status" => return Ok(serde_json::to_value(mount.status()?)?),
        "slew" | "sync" => {
            only(&v, &["ra_hours", "dec_degrees"])?;
            let target = Equatorial::new(number(&v, "ra_hours")?, number(&v, "dec_degrees")?)?;
            if command == "slew" {
                mount.slew(target)?
            } else {
                mount.sync(target)?
            }
        }
        "abort" => mount.abort()?,
        "tracking" => {
            only(&v, &["enabled"])?;
            mount.set_tracking(v["enabled"].as_bool().context("Expected boolean enabled")?)?
        }
        "pulse" => {
            only(&v, &["direction", "ms"])?;
            let direction =
                GuideDirection::parse(v["direction"].as_str().context("Expected direction")?)?;
            let ms = u32::try_from(v["ms"].as_u64().context("Expected unsigned ms")?)?;
            mount.pulse_guide(direction, ms)?
        }
        "guide_rate" => {
            only(&v, &["rate"])?;
            mount.set_guide_rate(number(&v, "rate")?)?
        }
        "park" => mount.park()?,
        "unpark" => mount.unpark()?,
        "home" => mount.find_home()?,
        "home_search" => mount.search_home()?,
        "set_home" => mount.set_home_here()?,
        "confirm_position" => mount.confirm_position()?,
        "site" => {
            only(&v, &["latitude", "longitude"])?;
            mount.set_site(Site::new(
                number(&v, "latitude")?,
                number(&v, "longitude")?,
            )?)?
        }
        "time" => {
            only(&v, &["unix_seconds", "utc_offset_hours"])?;
            let unix = v["unix_seconds"]
                .as_i64()
                .context("Expected integer unix_seconds")?;
            let offset = number(&v, "utc_offset_hours")?;
            ensure!(
                (-14.0..=14.0).contains(&offset),
                "UTC offset must be within 14 hours"
            );
            mount.set_time(unix, offset)?
        }
        _ => bail!("Unknown mount command {command:?}"),
    }
    Ok(Value::Null)
}

/// Where a vendor's mount is reached.
#[derive(Debug, Clone, PartialEq)]
pub enum Address {
    Serial(String),
    Tcp(String),
    Simulation,
}

/// Parsed `regain-device VENDOR mount` arguments.
#[derive(Debug, Clone, PartialEq)]
pub struct Args {
    pub action: String,
    pub address: Address,
    pub baud: Option<u32>,
    /// `--site LAT,LON`, for mounts that do not keep a site themselves.
    pub site: Option<Site>,
    /// `--state PATH`: where the position state and the driver's memory
    /// are kept between sessions.
    pub state: Option<PathBuf>,
}

/// Parses `status|serve [--port PATH] [--tcp HOST:PORT] [--baud N]
/// [--site LAT,LON] [--state PATH] [--simulate]`.
pub fn parse_args(args: &[String], usage: &str) -> Result<Args> {
    let action = args.first().map(String::as_str).unwrap_or("help");
    if !["status", "serve"].contains(&action) {
        bail!("Usage: {usage}");
    }
    let mut address = None;
    let mut baud = None;
    let mut site = None;
    let mut state = None;
    let mut i = 1;
    let set = |a: Address, address: &mut Option<Address>| -> Result<()> {
        ensure!(
            address.is_none(),
            "Choose one of --port, --tcp or --simulate"
        );
        *address = Some(a);
        Ok(())
    };
    while i < args.len() {
        match args[i].as_str() {
            "--simulate" => set(Address::Simulation, &mut address)?,
            "--port" => {
                i += 1;
                set(
                    Address::Serial(args.get(i).context("Missing port")?.clone()),
                    &mut address,
                )?
            }
            "--tcp" => {
                i += 1;
                set(
                    Address::Tcp(args.get(i).context("Missing address")?.clone()),
                    &mut address,
                )?
            }
            "--site" => {
                i += 1;
                let v = args.get(i).context("Missing site")?;
                let (lat, lon) = v.split_once(',').context("Site must be LAT,LON")?;
                site = Some(Site::new(lat.trim().parse()?, lon.trim().parse()?)?);
            }
            "--state" => {
                i += 1;
                state = Some(PathBuf::from(args.get(i).context("Missing state file")?));
            }
            "--baud" => {
                i += 1;
                baud = Some(args.get(i).context("Missing baud rate")?.parse()?);
            }
            v => bail!("Unknown argument {v}; usage: {usage}"),
        }
        i += 1;
    }
    Ok(Args {
        action: action.into(),
        address: address.context("Choose the mount with --port, --tcp or --simulate")?,
        baud,
        site,
        state,
    })
}

/// Runs `status` or `serve` for an opened mount, guarded with the state
/// kept at `state`.
pub fn run(action: &str, mount: Box<dyn Mount>, state: Option<PathBuf>) -> Result<()> {
    let mut mount: Box<dyn Mount> = Box::new(Guarded::open(mount, state)?);
    if action == "status" {
        println!(
            "{}",
            json!({"identity": mount.identity(), "status": mount.status()?})
        );
        return Ok(());
    }
    regain_worker::serve(
        &mut mount,
        Duration::from_millis(500),
        |m, v| request(m.as_mut(), v),
        |m| m.poll(),
    );
    if let Ok(s) = mount.status()
        && s.slewing
    {
        let _ = mount.abort();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn args(s: &str) -> Vec<String> {
        s.split_whitespace().map(String::from).collect()
    }
    #[test]
    fn arguments() {
        let a = parse_args(&args("serve --port COM4 --baud 9600"), "u").unwrap();
        assert_eq!(a.address, Address::Serial("COM4".into()));
        assert_eq!(a.baud, Some(9600));
        let a = parse_args(&args("status --tcp 10.0.0.5:3490"), "u").unwrap();
        assert_eq!(a.address, Address::Tcp("10.0.0.5:3490".into()));
        assert_eq!(
            parse_args(&args("serve --simulate"), "u").unwrap().address,
            Address::Simulation
        );
        let a = parse_args(&args("serve --simulate --site 40.5,-75"), "u").unwrap();
        assert_eq!(a.site, Some(Site::new(40.5, -75.0).unwrap()));
        assert_eq!(a.state, None);
        let a = parse_args(&args("serve --port COM4 --state m.json"), "u").unwrap();
        assert_eq!(a.state, Some(PathBuf::from("m.json")));
        assert!(parse_args(&args("serve --simulate --site 95,0"), "u").is_err());
        for bad in [
            "",
            "serve",
            "list",
            "serve --simulate --port COM1",
            "serve --port",
            "serve --simulate --state",
            "serve --x",
        ] {
            assert!(parse_args(&args(bad), "u").is_err(), "{bad:?}");
        }
    }
}
