//! `#`-terminated LX200 framing, shared by the ZWO, iOptron and 10Micron
//! protocols. Commands start with `:` and end with `#`. Replies come in
//! three shapes: none, one byte, or text ending in `#`.
use crate::link::Link;
use anyhow::{Context, Result, bail, ensure};
use regain_transport::serial::{read_byte, read_until};
use std::time::{Duration, Instant};

/// The longest reply accepted, `#` included.
pub const MAX_REPLY: usize = 128;

/// The shape of a command's reply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reply {
    None,
    /// One byte with no terminator, such as `1` or `0`.
    Byte,
    /// Text up to `#`, which is not returned.
    Hash,
    /// Exactly this many bytes with no terminator (iOptron's model code).
    Count(usize),
}

/// One command and its reply. Vendor simulators implement this directly,
/// at the level of text.
pub trait Exchange: Send {
    fn exchange(&mut self, command: &str, reply: Reply) -> Result<String>;
    /// Reads a further `#`-terminated text, for commands whose reply
    /// depends on the first byte (`:MS#` answers `0`, or `1` and a reason).
    fn read_hash(&mut self) -> Result<String>;
    /// Sends a command whose one-byte reply may come at once or only when
    /// what it started has finished: `None` when none came in time. The
    /// caller must then expect the byte ahead of a later reply.
    fn exchange_late(&mut self, command: &str) -> Result<Option<String>> {
        self.exchange(command, Reply::Byte).map(Some)
    }
}
impl<T: Exchange + ?Sized> Exchange for Box<T> {
    fn exchange(&mut self, command: &str, reply: Reply) -> Result<String> {
        (**self).exchange(command, reply)
    }
    fn exchange_late(&mut self, command: &str) -> Result<Option<String>> {
        (**self).exchange_late(command)
    }
    fn read_hash(&mut self) -> Result<String> {
        (**self).read_hash()
    }
}

/// Checks that a command is well formed before it is written. A leading
/// `#`, which 10Micron firmware takes as "discard any partial command",
/// is allowed.
pub fn check_command(command: &str) -> Result<()> {
    let command = command.strip_prefix('#').unwrap_or(command);
    ensure!(
        command.len() >= 3
            && command.len() <= 64
            && command.starts_with(':')
            && command.ends_with('#')
            && command[1..command.len() - 1]
                .bytes()
                .all(|b| (b.is_ascii_graphic() || b == b' ') && b != b'#'),
        "Invalid LX200 command {command:?}"
    );
    Ok(())
}

/// LX200 framing over a byte link.
pub struct Lx200 {
    link: Box<dyn Link>,
    timeout: Duration,
    /// The quiet time some firmware needs between commands.
    pace: Duration,
    last: Option<Instant>,
}
impl Lx200 {
    pub fn new(link: Box<dyn Link>, timeout: Duration, pace: Duration) -> Self {
        Self {
            link,
            timeout,
            pace,
            last: None,
        }
    }
    fn text(bytes: Vec<u8>) -> Result<String> {
        let mut bytes = bytes;
        bytes.pop();
        ensure!(
            bytes
                .iter()
                .all(|b| b.is_ascii_graphic() || *b == b' ' || *b == 0xdf),
            "Non-ASCII mount reply"
        );
        // 0xDF is the degree sign some firmware sends
        Ok(bytes
            .into_iter()
            .map(|b| if b == 0xdf { '\u{df}' } else { b as char })
            .collect())
    }
}
impl Exchange for Lx200 {
    fn exchange(&mut self, command: &str, reply: Reply) -> Result<String> {
        check_command(command)?;
        if let Some(last) = self.last {
            let since = last.elapsed();
            if since < self.pace {
                std::thread::sleep(self.pace - since);
            }
        }
        if reply != Reply::None {
            self.link.clear_input()?;
        }
        self.link
            .write_all(command.as_bytes())
            .and_then(|_| self.link.flush())
            .with_context(|| format!("Write {command}; outcome may be uncertain"))?;
        self.last = Some(Instant::now());
        let deadline = Instant::now() + self.timeout;
        match reply {
            Reply::None => Ok(String::new()),
            Reply::Byte => {
                let b = read_byte(&mut self.link, deadline)
                    .with_context(|| format!("No reply to {command}"))?;
                ensure!(b.is_ascii_graphic(), "Invalid reply byte to {command}");
                Ok((b as char).to_string())
            }
            Reply::Hash => Self::text(
                read_until(&mut self.link, b'#', MAX_REPLY, deadline)
                    .with_context(|| format!("No reply to {command}"))?,
            ),
            Reply::Count(n) => {
                ensure!(n > 0 && n < MAX_REPLY, "Invalid reply length {n}");
                let mut bytes = Vec::with_capacity(n + 1);
                for _ in 0..n {
                    bytes.push(
                        read_byte(&mut self.link, deadline)
                            .with_context(|| format!("No reply to {command}"))?,
                    );
                }
                bytes.push(b'#');
                Self::text(bytes)
            }
        }
    }
    fn read_hash(&mut self) -> Result<String> {
        let deadline = Instant::now() + self.timeout;
        Self::text(read_until(&mut self.link, b'#', MAX_REPLY, deadline)?)
    }
    fn exchange_late(&mut self, command: &str) -> Result<Option<String>> {
        self.exchange(command, Reply::None)?;
        let deadline = Instant::now() + self.timeout;
        match read_byte(&mut self.link, deadline) {
            Ok(b) => {
                ensure!(b.is_ascii_graphic(), "Invalid reply byte to {command}");
                Ok(Some((b as char).to_string()))
            }
            // silence until the deadline: the reply is still to come
            Err(_) if Instant::now() >= deadline => Ok(None),
            Err(e) => Err(e).with_context(|| format!("No reply to {command}")),
        }
    }
}

/// A session over an [`Exchange`] that latches the first failure, as
/// regain's accessory drivers do: after a failed or unexpected exchange
/// nothing more is sent but stops, until the caller reconnects.
pub struct Session<E: Exchange> {
    exchange: E,
    fault: Option<String>,
}
impl<E: Exchange> Session<E> {
    pub fn new(exchange: E) -> Self {
        Self {
            exchange,
            fault: None,
        }
    }
    /// The exchange underneath, for simulators in tests.
    pub fn inner_mut(&mut self) -> &mut E {
        &mut self.exchange
    }
    pub fn fault(&self) -> Option<&str> {
        self.fault.as_deref()
    }
    /// Latches a fault found by the caller, such as an unexpected reply.
    pub fn latch(&mut self, why: impl Into<String>) -> anyhow::Error {
        let why = why.into();
        self.fault.get_or_insert_with(|| why.clone());
        anyhow::anyhow!("{why}; command was not retried")
    }
    pub fn send(&mut self, command: &str, reply: Reply) -> Result<String> {
        if let Some(f) = &self.fault {
            bail!("Session fault; reconnect after inspecting the mount: {f}");
        }
        match self.exchange.exchange(command, reply) {
            Ok(r) => Ok(r),
            Err(e) => {
                let e = format!("{e:#}");
                self.fault = Some(e.clone());
                bail!("{e}")
            }
        }
    }
    /// Sends a command that must answer `expected` (one byte).
    pub fn ack(&mut self, command: &str, expected: &str) -> Result<()> {
        let r = self.send(command, Reply::Byte)?;
        if r != expected {
            return Err(self.latch(format!("Unexpected reply {r:?} to {command}")));
        }
        Ok(())
    }
    /// Sends a command whose one-byte reply may come late
    /// ([`Exchange::exchange_late`]); silence is not a fault.
    pub fn send_late(&mut self, command: &str) -> Result<Option<String>> {
        if let Some(f) = &self.fault {
            bail!("Session fault; reconnect after inspecting the mount: {f}");
        }
        self.exchange.exchange_late(command).inspect_err(|e| {
            self.fault = Some(format!("{e:#}"));
        })
    }
    pub fn read_hash(&mut self) -> Result<String> {
        if let Some(f) = &self.fault {
            bail!("Session fault; reconnect after inspecting the mount: {f}");
        }
        self.exchange.read_hash().inspect_err(|e| {
            self.fault = Some(format!("{e:#}"));
        })
    }
    /// Sends a stop even after a fault; a failure here is reported but
    /// does not replace the first fault.
    pub fn stop(&mut self, command: &str) -> Result<()> {
        let r = self.exchange.exchange(command, Reply::None).map(|_| ());
        if let Err(e) = &r {
            self.fault.get_or_insert_with(|| format!("{e:#}"));
        }
        r
    }
}

/// Commands most LX200-family mounts share. Each takes the session so
/// that a failure latches its fault.
pub mod commands {
    use super::{Exchange, Reply, Session};
    use crate::{Equatorial, GuideDirection, Site, angle};
    use anyhow::{Result, bail};

    /// Reads `:GR#` and `:GD#`.
    pub fn position<E: Exchange>(s: &mut Session<E>, prefix: &str) -> Result<Equatorial> {
        let ra = s.send(&format!("{prefix}:GR#"), Reply::Hash)?;
        let dec = s.send(&format!("{prefix}:GD#"), Reply::Hash)?;
        let parsed = angle::parse(&ra)
            .and_then(|ra| Equatorial::new(ra.rem_euclid(24.0), angle::parse(&dec)?));
        parsed.map_err(|e| s.latch(format!("Invalid position {ra:?} {dec:?}: {e:#}")))
    }

    /// Sets the target with `:Sr` and `:Sd`, each acknowledged with `1`.
    /// `decimals` is the number of decimals of seconds the mount takes.
    pub fn set_target<E: Exchange>(
        s: &mut Session<E>,
        prefix: &str,
        target: Equatorial,
        ra_decimals: u32,
        dec_decimals: u32,
    ) -> Result<()> {
        s.ack(
            &format!(
                "{prefix}:Sr{}#",
                angle::format_hours(target.ra_hours, ra_decimals)
            ),
            "1",
        )?;
        s.ack(
            &format!(
                "{prefix}:Sd{}#",
                angle::format_degrees(target.dec_degrees, dec_decimals)
            ),
            "1",
        )
    }

    /// Slews to the target with `:MS#`: `0` starts the slew, anything
    /// else is a refusal with a reason (below the horizon, outside
    /// limits). A refusal is not a session fault.
    pub fn slew_to_target<E: Exchange>(s: &mut Session<E>, prefix: &str) -> Result<()> {
        let r = s.send(&format!("{prefix}:MS#"), Reply::Byte)?;
        if r == "0" {
            return Ok(());
        }
        let reason = if r == "e" || r.bytes().all(|b| b.is_ascii_digit()) {
            s.read_hash().unwrap_or_default()
        } else {
            String::new()
        };
        bail!("The mount refused the slew ({r}{reason})")
    }

    /// Starts a guide pulse with `:Mgdnnnn#`, which has no reply.
    pub fn pulse<E: Exchange>(
        s: &mut Session<E>,
        prefix: &str,
        direction: GuideDirection,
        ms: u32,
    ) -> Result<()> {
        crate::check_pulse(ms)?;
        s.send(
            &format!("{prefix}:Mg{}{ms:04}#", direction.letter()),
            Reply::None,
        )
        .map(|_| ())
    }

    /// Sets the site with `:St` and `:Sg`. LX200 longitudes are positive
    /// to the west.
    pub fn site<E: Exchange>(s: &mut Session<E>, prefix: &str, site: Site) -> Result<()> {
        s.ack(
            &format!("{prefix}:Sg{}#", angle::format_longitude(-site.longitude)),
            "1",
        )?;
        s.ack(
            &format!("{prefix}:St{}#", angle::format_degrees(site.latitude, 0)),
            "1",
        )
    }

    /// Reads `:Gm#`: `E`, `W`, or anything else for unknown.
    pub fn pier_side<E: Exchange>(
        s: &mut Session<E>,
        prefix: &str,
    ) -> Result<Option<crate::PierSide>> {
        let r = s.send(&format!("{prefix}:Gm#"), Reply::Hash)?;
        Ok(match r.trim() {
            "E" | "East" => Some(crate::PierSide::East),
            "W" | "West" => Some(crate::PierSide::West),
            _ => None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::io::{Read, Write};

    struct Wire {
        input: VecDeque<u8>,
        written: Vec<u8>,
    }
    impl Read for Wire {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            match self.input.pop_front() {
                Some(b) => {
                    buf[0] = b;
                    Ok(1)
                }
                None => Err(std::io::ErrorKind::TimedOut.into()),
            }
        }
    }
    impl Write for Wire {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.written.extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    impl Link for Wire {
        fn clear_input(&mut self) -> Result<()> {
            Ok(())
        }
    }
    fn lx(input: &[u8]) -> Lx200 {
        Lx200::new(
            Box::new(Wire {
                input: input.iter().copied().collect(),
                written: Vec::new(),
            }),
            Duration::from_millis(50),
            Duration::ZERO,
        )
    }

    #[test]
    fn replies_are_framed_by_shape() {
        let mut l = lx(b"12:34:56#1-45\xdf30:00#");
        assert_eq!(l.exchange(":GR#", Reply::Hash).unwrap(), "12:34:56");
        assert_eq!(l.exchange(":Te#", Reply::Byte).unwrap(), "1");
        assert_eq!(l.exchange(":GD#", Reply::Hash).unwrap(), "-45\u{df}30:00");
        assert_eq!(l.exchange(":Q#", Reply::None).unwrap(), "");
        let mut l = lx(b"0040012");
        assert_eq!(l.exchange(":MountInfo#", Reply::Count(4)).unwrap(), "0040");
        assert!(
            l.exchange(":MountInfo#", Reply::Count(4)).is_err(),
            "short reply"
        );
        assert!(l.exchange(":GR#", Reply::Hash).is_err(), "no reply in time");
        assert!(check_command("#:Ginfo#").is_ok());
        for bad in ["GR#", ":GR", ":G#R#", ":", ":\n#", "##:GR#"] {
            assert!(check_command(bad).is_err(), "{bad:?}");
        }
        assert!(lx(&[b'x'; 200]).exchange(":GR#", Reply::Hash).is_err());
    }

    #[test]
    fn sessions_latch_the_first_fault_but_still_stop() {
        struct Fails(u32);
        impl Exchange for Fails {
            fn exchange(&mut self, c: &str, _: Reply) -> Result<String> {
                self.0 += 1;
                if c == ":bad#" {
                    bail!("timed out")
                }
                Ok("1".into())
            }
            fn read_hash(&mut self) -> Result<String> {
                Ok(String::new())
            }
        }
        let mut s = Session::new(Fails(0));
        s.ack(":Te#", "1").unwrap();
        assert!(s.ack(":Te#", "0").is_err());
        assert!(s.fault().unwrap().contains("Unexpected reply"));
        assert!(s.send(":GR#", Reply::Hash).is_err());
        s.stop(":Q#").unwrap();
        assert_eq!(s.exchange.0, 3, "refused commands are not sent");
        let mut s = Session::new(Fails(0));
        assert!(s.send(":bad#", Reply::Hash).is_err());
        assert_eq!(s.fault(), Some("timed out"));
    }
}
