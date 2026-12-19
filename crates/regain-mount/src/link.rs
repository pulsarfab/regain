//! Byte links to a mount: a serial port or a TCP socket, both with short
//! read timeouts so that framing code can enforce its own deadlines.
use anyhow::{Context, Result};
use regain_transport::serial::{FlowControl, Settings};
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

/// How long one read may block before the framing code checks its
/// deadline.
pub const READ_SLICE: Duration = Duration::from_millis(50);

/// A bidirectional byte stream to a mount.
pub trait Link: Read + Write + Send {
    /// Discards unread input, before a command whose reply must not be
    /// confused with an earlier one.
    fn clear_input(&mut self) -> Result<()>;
}

struct SerialLink(Box<dyn regain_transport::serial::SerialPort>);
impl Read for SerialLink {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.0.read(buf)
    }
}
impl Write for SerialLink {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.write(buf)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.0.flush()
    }
}
impl Link for SerialLink {
    fn clear_input(&mut self) -> Result<()> {
        Ok(self.0.clear(regain_transport::serial::ClearBuffer::Input)?)
    }
}

/// Opens a serial port 8N1 without flow control. DTR and RTS are left as
/// the vendor protocol needs them.
pub fn serial(port: &str, baud: u32, dtr: bool) -> Result<Box<dyn Link>> {
    let port = Settings {
        baud,
        flow: FlowControl::None,
        timeout: READ_SLICE,
        dtr,
        rts: None,
        settle: Duration::from_millis(200),
        clear_input: true,
    }
    .open(port)?;
    Ok(Box::new(SerialLink(port)))
}

struct TcpLink(TcpStream);
impl Read for TcpLink {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.0.read(buf)
    }
}
impl Write for TcpLink {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.write(buf)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.0.flush()
    }
}
impl Link for TcpLink {
    fn clear_input(&mut self) -> Result<()> {
        self.0.set_nonblocking(true)?;
        let mut buf = [0u8; 256];
        let drained = loop {
            match self.0.read(&mut buf) {
                Ok(0) => break Err(anyhow::anyhow!("The mount closed the connection")),
                Ok(_) => continue,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break Ok(()),
                Err(e) => break Err(e.into()),
            }
        };
        self.0.set_nonblocking(false)?;
        drained
    }
}

/// Connects to a mount's network port, such as 10Micron's 3490.
pub fn tcp(address: &str) -> Result<Box<dyn Link>> {
    let addr = address
        .to_socket_addrs()
        .with_context(|| format!("Resolve {address}"))?
        .next()
        .with_context(|| format!("No address for {address}"))?;
    let stream = TcpStream::connect_timeout(&addr, Duration::from_secs(5))
        .with_context(|| format!("Connect to {address}"))?;
    stream.set_read_timeout(Some(READ_SLICE))?;
    stream.set_write_timeout(Some(Duration::from_secs(2)))?;
    stream.set_nodelay(true)?;
    Ok(Box::new(TcpLink(stream)))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tcp_links_read_write_and_clear() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let server = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            s.write_all(b"stale").unwrap();
            let mut buf = [0u8; 4];
            s.read_exact(&mut buf).unwrap();
            assert_eq!(&buf, b":GR#");
            s.write_all(b"12:00:00#").unwrap();
        });
        let mut link = tcp(&addr).unwrap();
        std::thread::sleep(Duration::from_millis(100));
        link.clear_input().unwrap();
        link.write_all(b":GR#").unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        let reply = regain_transport::serial::read_until(&mut link, b'#', 64, deadline).unwrap();
        assert_eq!(reply, b"12:00:00#");
        server.join().unwrap();
        assert!(tcp("127.0.0.1:1").is_err());
    }
}
