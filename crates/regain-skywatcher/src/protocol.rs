//! The Sky-Watcher motor controller protocol: `:` command, axis (`1` for
//! RA, `2` for Dec), data, carriage return. Replies are `=` data CR, or `!`
//! and an error code. 24-bit values are six hex digits, least significant
//! byte first.
use anyhow::{Result, bail, ensure};

pub const RA: u8 = 1;
pub const DEC: u8 = 2;
/// Encoder counts are offset so that zero is mid-range.
pub const ZERO: u32 = 0x80_0000;

/// One command and its reply data; `!` replies are errors.
pub trait Motor: Send {
    fn talk(&mut self, command: char, axis: u8, data: &str) -> Result<String>;
}
impl<T: Motor + ?Sized> Motor for Box<T> {
    fn talk(&mut self, command: char, axis: u8, data: &str) -> Result<String> {
        (**self).talk(command, axis, data)
    }
}

pub fn hex24(v: u32) -> String {
    format!(
        "{:02X}{:02X}{:02X}",
        v & 0xff,
        (v >> 8) & 0xff,
        (v >> 16) & 0xff
    )
}

pub fn parse24(s: &str) -> Result<u32> {
    ensure!(
        s.len() == 6 && s.bytes().all(|b| b.is_ascii_hexdigit()),
        "Invalid 24-bit value {s:?}"
    );
    let b = |i: usize| u32::from_str_radix(&s[i..i + 2], 16);
    Ok(b(0)? | b(2)? << 8 | b(4)? << 16)
}

/// `q` with this data asks for the axis's features (`=ABCDEF`, nibbles).
pub const INQUIRE_FEATURES: u32 = 0x01;
/// `q` with this data reads the home indexer.
pub const READ_INDEX: u32 = 0x00;
/// `W` with this data resets the home indexer.
pub const RESET_INDEX: u32 = 0x08;

/// What a controller's feature inquiry reports: the EQ8, AZ-EQ6 and
/// AZ-EQ5 have home index sensors and auxiliary (dual) encoders. Older
/// controllers refuse the inquiry.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Features {
    pub home_sensors: bool,
    pub aux_encoders: bool,
}
pub fn parse_features(data: &str) -> Result<Features> {
    ensure!(
        data.len() == 6 && data.bytes().all(|b| b.is_ascii_hexdigit()),
        "Invalid feature reply {data:?}"
    );
    // the second nibble: 8 AZ/EQ, 4 home sensors, 2 PPEC, 1 dual encoders
    let b = u8::from_str_radix(&data[1..2], 16)?;
    Ok(Features {
        home_sensors: b & 4 != 0,
        aux_encoders: b & 1 != 0,
    })
}

/// The home indexer after a reset: which side of the sensor the axis is
/// on, or the count at which the sensor tripped since.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Index {
    /// Below home: the sensor lies toward higher counts.
    Below,
    /// Above home: the sensor lies toward lower counts.
    Above,
    Tripped(u32),
}
pub fn parse_index(data: &str) -> Result<Index> {
    Ok(match parse24(data)? {
        0 => Index::Below,
        0xFF_FFFF => Index::Above,
        count => Index::Tripped(count),
    })
}

/// The meaning of an `!` error code.
pub fn error_text(code: &str) -> &'static str {
    match code {
        "0" => "unknown command",
        "1" => "command length error",
        "2" => "motor not stopped",
        "3" => "invalid character",
        "4" => "not initialized",
        "5" => "driver sleeping",
        "7" => "PEC training is running",
        "8" => "no valid PEC data",
        _ => "unknown error",
    }
}

/// Checks a command before it is written.
pub fn check(command: char, axis: u8, data: &str) -> Result<()> {
    ensure!(
        command.is_ascii_alphabetic() && (1..=3).contains(&axis),
        "Invalid motor command {command}{axis}"
    );
    ensure!(
        data.len() <= 6 && data.bytes().all(|b| b.is_ascii_hexdigit()),
        "Invalid motor command data {data:?}"
    );
    Ok(())
}

/// Splits a reply line (without its CR) into data or an error.
pub fn reply(line: &str) -> Result<String> {
    match line.as_bytes().first() {
        Some(b'=') => {
            let data = &line[1..];
            ensure!(
                data.len() <= 6 && data.bytes().all(|b| b.is_ascii_hexdigit()),
                "Invalid motor reply {line:?}"
            );
            Ok(data.to_owned())
        }
        Some(b'!') => bail!(
            "The motor controller refused the command: {} (!{})",
            error_text(&line[1..]),
            &line[1..]
        ),
        _ => bail!("Invalid motor reply {line:?}"),
    }
}

/// `f`: three status nibbles.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AxisStatus {
    /// Tracking (slew) mode rather than goto mode.
    pub tracking_mode: bool,
    pub reverse: bool,
    pub running: bool,
    pub blocked: bool,
    pub initialized: bool,
}
pub fn parse_status(data: &str) -> Result<AxisStatus> {
    ensure!(
        data.len() == 3 && data.bytes().all(|b| b.is_ascii_hexdigit()),
        "Invalid axis status {data:?}"
    );
    let n = |i: usize| u8::from_str_radix(&data[i..i + 1], 16).unwrap_or(0);
    Ok(AxisStatus {
        tracking_mode: n(0) & 1 != 0,
        reverse: n(0) & 2 != 0,
        running: n(1) & 1 != 0,
        blocked: n(1) & 2 != 0,
        initialized: n(2) & 1 != 0,
    })
}

/// The mount families by `e` code, as INDI's `skywatcherAPI` lists them.
pub fn model_name(code: u8) -> Option<&'static str> {
    Some(match code {
        0x00 => "EQ6",
        0x01 => "HEQ5",
        0x02 => "EQ5",
        0x03 => "EQ3",
        0x04 => "EQ8",
        0x05 => "AZ-EQ6",
        0x06 => "AZ-EQ5",
        0x0a => "Star Adventurer",
        0x20 => "EQ8-R Pro",
        0x22 => "AZ-EQ6 Pro",
        0x23 => "EQ6-R Pro",
        0x31 => "EQ5 Pro",
        0x44 => "Wave 100i",
        0x45 => "Wave 150i",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn encodings() {
        assert_eq!(hex24(0x123456), "563412");
        assert_eq!(parse24("563412").unwrap(), 0x123456);
        assert_eq!(parse24(&hex24(ZERO)).unwrap(), ZERO);
        assert!(parse24("12345").is_err() && parse24("12345G").is_err());
        assert_eq!(reply("=0A1B2C").unwrap(), "0A1B2C");
        assert_eq!(reply("=").unwrap(), "");
        assert!(format!("{}", reply("!2").unwrap_err()).contains("motor not stopped"));
        assert!(reply("x").is_err() && reply("").is_err());
        let s = parse_status("311").unwrap();
        assert!(s.tracking_mode && s.reverse && s.running && s.initialized && !s.blocked);
        assert!(!parse_status("001").unwrap().running);
        assert!(parse_status("01").is_err());
        assert!(check('j', 1, "").is_ok() && check('j', 4, "").is_err());
        assert!(check('I', 1, "1234567").is_err() && check(':', 1, "").is_err());
        assert_eq!(model_name(0x23), Some("EQ6-R Pro"));
    }
}
