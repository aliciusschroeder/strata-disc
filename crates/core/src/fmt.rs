//! Human-friendly formatting.

pub fn size(bytes: u64) -> String {
    const U: [&str; 6] = ["B", "KB", "MB", "GB", "TB", "PB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut v = bytes as f64;
    let mut i = 0;
    while v >= 1024.0 && i < U.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if v >= 100.0 {
        format!("{:.0} {}", v, U[i])
    } else if v >= 10.0 {
        format!("{:.1} {}", v, U[i])
    } else {
        format!("{:.2} {}", v, U[i])
    }
}

/// Signed size difference ("+1.2 GB", "−340 MB").
pub fn delta(d: i64) -> String {
    if d >= 0 {
        format!("+{}", size(d as u64))
    } else {
        format!("\u{2212}{}", size(d.unsigned_abs()))
    }
}

pub fn count(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// "1 file", "12,345 files".
pub fn count_of(n: u64, one: &str, many: &str) -> String {
    format!("{} {}", count(n), if n == 1 { one } else { many })
}

pub fn now_minutes() -> u32 {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    (secs / 60) as u32
}

pub fn now_secs() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// "3 months ago" style age for a minutes-since-epoch timestamp.
pub fn age(mtime_minutes: u32, now_minutes: u32) -> String {
    if mtime_minutes == 0 {
        return "—".into();
    }
    if mtime_minutes > now_minutes {
        return "just now".into();
    }
    let m = (now_minutes - mtime_minutes) as u64;
    let plural = |n: u64, w: &str| if n == 1 { format!("1 {w} ago") } else { format!("{n} {w}s ago") };
    if m < 2 {
        "just now".into()
    } else if m < 60 {
        plural(m, "minute")
    } else if m < 60 * 24 {
        plural(m / 60, "hour")
    } else if m < 60 * 24 * 14 {
        plural(m / (60 * 24), "day")
    } else if m < 60 * 24 * 60 {
        plural(m / (60 * 24 * 7), "week")
    } else if m < 60 * 24 * 365 {
        plural(m / (60 * 24 * 30), "month")
    } else {
        let y = m as f64 / (60.0 * 24.0 * 365.25);
        if y < 2.0 {
            "1 year ago".into()
        } else {
            format!("{:.0} years ago", y.floor())
        }
    }
}

/// Short age ("3mo", "2y", "5d").
pub fn age_short(mtime_minutes: u32, now_minutes: u32) -> String {
    if mtime_minutes == 0 || mtime_minutes > now_minutes {
        return "—".into();
    }
    let m = (now_minutes - mtime_minutes) as u64;
    if m < 2 {
        "now".into()
    } else if m < 60 {
        format!("{m}m")
    } else if m < 60 * 24 {
        format!("{}h", m / 60)
    } else if m < 60 * 24 * 60 {
        format!("{}d", m / (60 * 24))
    } else if m < 60 * 24 * 365 * 2 {
        format!("{}mo", m / (60 * 24 * 30))
    } else {
        format!("{}y", m / (60 * 24 * 365))
    }
}

/// Calendar date (UTC) for minutes since epoch, "2026-10-15".
pub fn date(mtime_minutes: u32) -> String {
    if mtime_minutes == 0 {
        return "—".into();
    }
    let days = (mtime_minutes as i64) / (60 * 24);
    let (y, m, d) = civil_from_days(days);
    format!("{y:04}-{m:02}-{d:02}")
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

pub fn duration_ms(ms: u64) -> String {
    if ms < 1000 {
        format!("{ms} ms")
    } else if ms < 60_000 {
        format!("{:.2} s", ms as f64 / 1000.0)
    } else {
        format!("{}m {:02}s", ms / 60_000, (ms % 60_000) / 1000)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn sizes() {
        assert_eq!(super::size(0), "0 B");
        assert_eq!(super::size(1536), "1.50 KB");
        assert_eq!(super::size(10 * 1024 * 1024 * 1024), "10.0 GB");
        assert_eq!(super::count(1234567), "1,234,567");
        assert_eq!(super::date(29_000_000), "2025-02-19");
    }
}
