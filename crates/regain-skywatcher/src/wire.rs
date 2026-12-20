//! Carriage-return framing over a serial or TCP link.
use crate::protocol::{Motor, check, reply};
use anyhow::{Context, Result};
use regain_mount::link::Link;
use regain_transport::serial::read_until;
use std::time::{Duration, Instant};

pub const TIMEOUT: Duration = Duration::from_secs(1);

pub struct Wire {
    link: Box<dyn Link>,
}
impl Wire {
    pub fn new(link: Box<dyn Link>) -> Self {
        Self { link }
    }
}
impl Motor for Wire {
    fn talk(&mut self, command: char, axis: u8, data: &str) -> Result<String> {
        check(command, axis, data)?;
        self.link.clear_input()?;
        let line = format!(":{command}{axis}{data}\r");
        self.link
            .write_all(line.as_bytes())
            .and_then(|_| self.link.flush())
            .with_context(|| format!("Write :{command}{axis}{data}; outcome may be uncertain"))?;
        let mut bytes = read_until(&mut self.link, b'\r', 16, Instant::now() + TIMEOUT)
            .with_context(|| format!("No reply to :{command}{axis}{data}"))?;
        bytes.pop();
        reply(std::str::from_utf8(&bytes).context("Non-ASCII motor reply")?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::io::{Read, Write};
    struct Mem(VecDeque<u8>, Vec<u8>);
    impl Read for Mem {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            match self.0.pop_front() {
                Some(b) => {
                    buf[0] = b;
                    Ok(1)
                }
                None => Err(std::io::ErrorKind::TimedOut.into()),
            }
        }
    }
    impl Write for Mem {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.1.extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    impl Link for Mem {
        fn clear_input(&mut self) -> Result<()> {
            Ok(())
        }
    }
    #[test]
    fn frames() {
        let mut w = Wire::new(Box::new(Mem(
            b"=000080\r!0\r".iter().copied().collect(),
            vec![],
        )));
        assert_eq!(w.talk('j', 1, "").unwrap(), "000080");
        assert!(w.talk('X', 1, "").is_err());
        assert!(w.talk('j', 1, "").is_err(), "no reply");
    }
}
