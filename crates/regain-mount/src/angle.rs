//! Sexagesimal angles as LX200-style mounts write them.
use anyhow::{Context, Result, ensure};

/// Parses `[+-]D[sep]M[sep]S[.f]`, `[+-]D[sep]M[.f]` or `[+-]D[.f]`. The
/// separators can be `:`, `*`, `'`, `"`, `°` or the 0xDF byte some
/// firmware sends for the degree sign. A trailing `#` is ignored.
pub fn parse(text: &str) -> Result<f64> {
    let t = text.trim().trim_end_matches('#');
    let (sign, body) = match t.as_bytes().first() {
        Some(b'-') => (-1.0, &t[1..]),
        Some(b'+') => (1.0, &t[1..]),
        _ => (1.0, t),
    };
    let fields: Vec<&str> = body
        .split([':', '*', '\'', '"', '°', '\u{df}'])
        .filter(|f| !f.is_empty())
        .collect();
    ensure!(
        (1..=3).contains(&fields.len()),
        "Invalid sexagesimal value {text:?}"
    );
    let mut value = 0.0;
    let mut scale = 1.0;
    for (i, f) in fields.iter().enumerate() {
        ensure!(
            f.bytes().all(|b| b.is_ascii_digit() || b == b'.')
                && (i + 1 == fields.len() || !f.contains('.')),
            "Invalid sexagesimal value {text:?}"
        );
        let n: f64 = f
            .parse()
            .with_context(|| format!("Invalid sexagesimal value {text:?}"))?;
        ensure!(
            i == 0 || n < 60.0,
            "Minutes and seconds must be below 60 in {text:?}"
        );
        value += n / scale;
        scale *= 60.0;
    }
    Ok(sign * value)
}

/// Splits a non-negative value into whole units, minutes and seconds
/// rounded to `decimals` places, carrying so that nothing reads 60.
fn split(value: f64, decimals: u32) -> (u32, u32, f64) {
    let factor = 10f64.powi(decimals as i32);
    let total = (value * 3600.0 * factor).round() / factor;
    let units = (total / 3600.0).floor();
    let rest = total - units * 3600.0;
    let minutes = (rest / 60.0).floor();
    let seconds = rest - minutes * 60.0;
    (units as u32, minutes as u32, seconds.max(0.0))
}

fn seconds(s: f64, decimals: u32) -> String {
    if decimals == 0 {
        format!("{:02}", s.round() as u32)
    } else {
        format!(
            "{:0width$.prec$}",
            s,
            width = 3 + decimals as usize,
            prec = decimals as usize
        )
    }
}

/// `HH:MM:SS` (with `decimals` places of seconds), RA wrapped into
/// [0, 24) hours.
pub fn format_hours(hours: f64, decimals: u32) -> String {
    let (h, m, s) = split(hours.rem_euclid(24.0), decimals);
    format!("{:02}:{m:02}:{}", h % 24, seconds(s, decimals))
}

/// `sDD*MM:SS`, with `decimals` places of seconds.
pub fn format_degrees(degrees: f64, decimals: u32) -> String {
    let sign = if degrees < 0.0 { '-' } else { '+' };
    let (d, m, s) = split(degrees.abs(), decimals);
    format!("{sign}{d:02}*{m:02}:{}", seconds(s, decimals))
}

/// `sDDD*MM:SS` for longitudes, with three digits of degrees.
pub fn format_longitude(degrees: f64) -> String {
    let sign = if degrees < 0.0 { '-' } else { '+' };
    let (d, m, s) = split(degrees.abs(), 0);
    format!("{sign}{d:03}*{m:02}:{}", seconds(s, 0))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-6
    }
    #[test]
    fn parses_the_forms_mounts_send() {
        assert!(close(parse("12:30:00#").unwrap(), 12.5));
        assert!(close(
            parse("05:06:07.50").unwrap(),
            5.0 + 6.0 / 60.0 + 7.5 / 3600.0
        ));
        assert!(close(parse("-45*30:36").unwrap(), -45.51));
        assert!(close(parse("+45\u{df}30'36").unwrap(), 45.51));
        assert!(close(parse("+45°30").unwrap(), 45.5));
        assert!(close(parse("12:30.5").unwrap(), 12.0 + 30.5 / 60.0));
        assert!(close(parse("-00*30:00").unwrap(), -0.5));
        for bad in ["", "#", "12:60:00", "1:2:3:4", "ab:cd", "12.5:30", "+-1"] {
            assert!(parse(bad).is_err(), "{bad:?}");
        }
    }
    #[test]
    fn formats_round_and_carry() {
        assert_eq!(format_hours(12.5, 0), "12:30:00");
        assert_eq!(format_hours(23.999_999, 0), "00:00:00");
        assert_eq!(format_hours(-1.0, 0), "23:00:00");
        assert_eq!(format_hours(5.0 + 7.25 / 3600.0, 2), "05:00:07.25");
        assert_eq!(format_degrees(-45.51, 0), "-45*30:36");
        assert_eq!(format_degrees(45.999_999, 0), "+46*00:00");
        assert_eq!(format_degrees(-0.25, 1), "-00*15:00.0");
        assert_eq!(format_longitude(-122.5), "-122*30:00");
        for v in [0.0, 1.234_567, 23.5, 12.000_1] {
            assert!((parse(&format_hours(v, 2)).unwrap() - v).abs() < 0.01 / 3600.0 + 1e-9);
        }
    }
}
