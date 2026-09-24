//! Numbers as they appear on screen: short, fixed-width, and never more
//! precise than the measurement behind them.

/// `512B`, `3.1K`, `210M`, `15.6G`, `1.2T`: binary units, like `free -h`.
pub fn bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "K", "M", "G", "T"];
    let mut v = n as f64;
    let mut u = 0;
    while v >= 1024.0 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 {
        format!("{n}B")
    } else if v < 10.0 {
        format!("{v:.1}{}", UNITS[u])
    } else {
        format!("{:.0}{}", v, UNITS[u])
    }
}

/// `45s`, `12m`, `5h`, `34d`, `2y`: the largest whole unit.
pub fn age(secs: u64) -> String {
    match secs {
        s if s < 60 => format!("{s}s"),
        s if s < 3600 => format!("{}m", s / 60),
        s if s < 86400 => format!("{}h", s / 3600),
        s if s < 86400 * 365 => format!("{}d", s / 86400),
        s => format!("{}y", s / (86400 * 365)),
    }
}

/// Two units for the preview: `3d 4h`, `5h 12m`, `40s`.
pub fn age_long(secs: u64) -> String {
    let (d, h, m) = (secs / 86400, secs % 86400 / 3600, secs % 3600 / 60);
    if d > 0 {
        format!("{d}d {h}h")
    } else if h > 0 {
        format!("{h}h {m}m")
    } else if m > 0 {
        format!("{m}m {}s", secs % 60)
    } else {
        format!("{secs}s")
    }
}

/// A busy fraction as a whole percentage, with anything above zero but
/// under one percent shown as `<1%` rather than rounded down to nothing.
pub fn pct(f: f64) -> String {
    let p = f * 100.0;
    if p > 0.0 && p < 1.0 {
        "<1%".into()
    } else {
        format!("{:.0}%", p)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats() {
        assert_eq!(bytes(512), "512B");
        assert_eq!(bytes(3 * 1024 * 1024 / 2), "1.5M");
        assert_eq!(bytes(210 * 1024 * 1024), "210M");
        assert_eq!(age(59), "59s");
        assert_eq!(age(7200), "2h");
        assert_eq!(age_long(90061), "1d 1h");
        assert_eq!(pct(0.004), "<1%");
        assert_eq!(pct(0.0), "0%");
        assert_eq!(pct(0.256), "26%");
    }
}
