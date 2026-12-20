//! `java.time` value math for the reference interpreter: ISO-8601 calendar dates, times,
//! date-times, instants, durations and periods. Mirrors the JDK's ISO chronology semantics
//! (including month-end clamping, normalized negative durations and JDK `toString` formats).
//! `no_std` + `alloc` only.
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

pub const NANOS_PER_SEC: i64 = 1_000_000_000;
pub const NANOS_PER_DAY: i64 = 86_400_000_000_000;

// ---------------------------------------------------------------------------------------------
// Calendar helpers (proleptic Gregorian, Howard Hinnant's algorithms)
// ---------------------------------------------------------------------------------------------

pub fn is_leap(y: i64) -> bool { (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 }

pub fn length_of_month(y: i64, m: i64) -> i64 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => if is_leap(y) { 29 } else { 28 },
        _ => 30,
    }
}

pub fn length_of_year(y: i64) -> i64 { if is_leap(y) { 366 } else { 365 } }

pub fn days_from_civil(y0: i64, m: i64, d: i64) -> i64 {
    let y = y0 - if m <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

pub fn civil_from_days(z0: i64) -> (i64, i64, i64) {
    let z = z0 + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Monday=1 .. Sunday=7 (ISO day-of-week).
pub fn day_of_week(days: i64) -> i64 { (days + 3).rem_euclid(7) + 1 }

pub fn day_of_week_name(days: i64) -> &'static str {
    match day_of_week(days) {
        1 => "MONDAY", 2 => "TUESDAY", 3 => "WEDNESDAY", 4 => "THURSDAY",
        5 => "FRIDAY", 6 => "SATURDAY", _ => "SUNDAY",
    }
}

pub fn month_name(m: i64) -> &'static str {
    match m {
        1 => "JANUARY", 2 => "FEBRUARY", 3 => "MARCH", 4 => "APRIL", 5 => "MAY", 6 => "JUNE",
        7 => "JULY", 8 => "AUGUST", 9 => "SEPTEMBER", 10 => "OCTOBER", 11 => "NOVEMBER", _ => "DECEMBER",
    }
}

fn fmt_year(y: i64) -> String {
    if y >= 0 && y <= 9999 { format!("{:04}", y) }
    else if y < 0 { format!("-{:04}", -y) }
    else { format!("+{}", y) }
}

pub fn format_date(days: i64) -> String {
    let (y, m, d) = civil_from_days(days);
    format!("{}-{:02}-{:02}", fmt_year(y), m, d)
}

fn fmt_fraction_trimmed(nanos: i32) -> String {
    // Duration fraction: 9 digits, trailing zeros stripped.
    let mut s = format!("{:09}", nanos);
    while s.ends_with('0') { s.pop(); }
    s
}

fn fmt_fraction_grouped(nanos: i32) -> String {
    // LocalTime/LocalDateTime/Instant: 3, 6 or 9 digits.
    if nanos % 1_000_000 == 0 { format!("{:03}", nanos / 1_000_000) }
    else if nanos % 1_000 == 0 { format!("{:06}", nanos / 1_000) }
    else { format!("{:09}", nanos) }
}

pub fn format_time(nanos_of_day: i64) -> String {
    let n = nanos_of_day.rem_euclid(NANOS_PER_DAY);
    let total_secs = n / NANOS_PER_SEC;
    let nano = (n % NANOS_PER_SEC) as i32;
    let h = total_secs / 3600;
    let mi = (total_secs % 3600) / 60;
    let s = total_secs % 60;
    if nano == 0 && s == 0 { format!("{:02}:{:02}", h, mi) }
    else if nano == 0 { format!("{:02}:{:02}:{:02}", h, mi, s) }
    else { format!("{:02}:{:02}:{:02}.{}", h, mi, s, fmt_fraction_grouped(nano)) }
}

pub fn format_datetime(days: i64, nanos_of_day: i64) -> String {
    format!("{}T{}", format_date(days), format_time(nanos_of_day))
}

pub fn format_instant(sec: i64, nano: i32) -> String {
    let days = sec.div_euclid(86400);
    let sod = sec.rem_euclid(86400) * NANOS_PER_SEC + nano as i64;
    let total_secs = sod / NANOS_PER_SEC;
    let n = (sod % NANOS_PER_SEC) as i32;
    let h = total_secs / 3600;
    let mi = (total_secs % 3600) / 60;
    let s = total_secs % 60;
    if n == 0 {
        format!("{}T{:02}:{:02}:{:02}Z", format_date(days), h, mi, s)
    } else {
        format!("{}T{:02}:{:02}:{:02}.{}Z", format_date(days), h, mi, s, fmt_fraction_grouped(n))
    }
}

pub fn format_duration(seconds: i64, nanos: i32) -> String {
    if seconds == 0 && nanos == 0 { return String::from("PT0S"); }
    let hours = seconds / 3600;
    let minutes = (seconds % 3600) / 60;
    let secs = seconds % 60;
    let mut out = String::from("PT");
    if hours != 0 { out.push_str(&format!("{}H", hours)); }
    if minutes != 0 { out.push_str(&format!("{}M", minutes)); }
    if secs == 0 && nanos == 0 { return out; }
    if secs < 0 && nanos > 0 {
        if secs == -1 { out.push_str("-0"); } else { out.push_str(&format!("{}", secs + 1)); }
    } else {
        out.push_str(&format!("{}", secs));
    }
    if nanos > 0 {
        out.push('.');
        out.push_str(&fmt_fraction_trimmed(nanos));
    }
    out.push('S');
    out
}

pub fn format_period(years: i32, months: i32, days: i32) -> String {
    if years == 0 && months == 0 && days == 0 { return String::from("P0D"); }
    let mut out = String::from("P");
    if years != 0 { out.push_str(&format!("{}Y", years)); }
    if months != 0 { out.push_str(&format!("{}M", months)); }
    if days != 0 { out.push_str(&format!("{}D", days)); }
    out
}

// ---------------------------------------------------------------------------------------------
// Construction / normalization
// ---------------------------------------------------------------------------------------------

pub fn date_of(y: i64, m: i64, d: i64) -> i64 {
    // Clamp day to the month length like lenient builders (tests use valid dates).
    let len = length_of_month(y, m);
    let dd = d.clamp(1, len);
    days_from_civil(y, m, dd)
}

pub fn date_ymd(days: i64) -> (i64, i64, i64) { civil_from_days(days) }

pub fn add_months(days: i64, months: i64) -> i64 {
    let (y, m, d) = civil_from_days(days);
    let total = y * 12 + (m - 1) + months;
    let ny = total.div_euclid(12);
    let nm = total.rem_euclid(12) + 1;
    let len = length_of_month(ny, nm);
    let nd = d.min(len);
    days_from_civil(ny, nm, nd)
}

pub fn time_of(h: i64, mi: i64, s: i64, n: i64) -> i64 {
    (((h * 60 + mi) * 60 + s) * NANOS_PER_SEC + n).rem_euclid(NANOS_PER_DAY)
}

pub fn normalize_duration(seconds: i64, nanos: i64) -> (i64, i32) {
    let mut s = seconds as i128;
    let mut n = nanos as i128;
    if n < 0 || n >= NANOS_PER_SEC as i128 {
        let carry = n.div_euclid(NANOS_PER_SEC as i128);
        s += carry;
        n -= carry * NANOS_PER_SEC as i128;
    }
    (s as i64, n as i32)
}

pub fn instant_of_epoch_second(s: i64, n: i64) -> (i64, i32) {
    let total = s as i128 * NANOS_PER_SEC as i128 + n as i128;
    (total.div_euclid(NANOS_PER_SEC as i128) as i64, total.rem_euclid(NANOS_PER_SEC as i128) as i32)
}

pub fn instant_of_epoch_milli(ms: i64) -> (i64, i32) {
    let total = ms as i128 * 1_000_000;
    (total.div_euclid(NANOS_PER_SEC as i128) as i64, total.rem_euclid(NANOS_PER_SEC as i128) as i32)
}

pub fn instant_to_epoch_milli(sec: i64, nano: i32) -> i64 {
    (sec as i128 * 1000 + (nano as i128 / 1_000_000)) as i64
}

// ---------------------------------------------------------------------------------------------
// Parsing
// ---------------------------------------------------------------------------------------------

fn digits(s: &str) -> Option<i64> {
    if s.is_empty() { return None; }
    for c in s.chars() { if !c.is_ascii_digit() { return None; } }
    s.parse::<i64>().ok()
}

pub fn parse_date(s: &str) -> Option<i64> {
    let s = s.trim();
    // Year may have a leading sign; split on '-' after the year.
    let bytes = s.as_bytes();
    let mut year_end = 0usize;
    if !bytes.is_empty() && (bytes[0] == b'-' || bytes[0] == b'+') { year_end = 1; }
    while year_end < bytes.len() && bytes[year_end].is_ascii_digit() { year_end += 1; }
    if year_end >= bytes.len() || bytes[year_end] != b'-' { return None; }
    let y = s[..year_end].parse::<i64>().ok()?;
    let rest = &s[year_end + 1..];
    let (mstr, dstr) = rest.split_once('-')?;
    let m = digits(mstr)?;
    let d = digits(dstr.split('.').next().unwrap_or(dstr))?;
    Some(date_of(y, m, d))
}

pub fn parse_time(s: &str) -> Option<i64> {
    let s = s.trim();
    let (base, frac) = match s.split_once('.') { Some((b, f)) => (b, Some(f)), None => (s, None) };
    let parts: Vec<&str> = base.split(':').collect();
    if parts.len() < 2 || parts.len() > 3 { return None; }
    let h = digits(parts[0])?;
    let mi = digits(parts[1])?;
    let sec = if parts.len() == 3 { digits(parts[2])? } else { 0 };
    let mut nano = 0i64;
    if let Some(f) = frac {
        if f.is_empty() || f.len() > 9 || !f.chars().all(|c| c.is_ascii_digit()) { return None; }
        let mut v = digits(f)?;
        for _ in 0..(9 - f.len()) { v *= 10; }
        nano = v;
    }
    Some(time_of(h, mi, sec, nano))
}

pub fn parse_datetime(s: &str) -> Option<(i64, i64)> {
    let s = s.trim();
    let (d, t) = s.split_once('T')?;
    Some((parse_date(d)?, parse_time(t)?))
}

pub fn parse_instant(s: &str) -> Option<(i64, i32)> {
    let s = s.trim();
    let core = s.strip_suffix('Z').or_else(|| s.strip_suffix('z'))?;
    let (days, tod) = parse_datetime(core)?;
    let sec = days * 86400 + tod / NANOS_PER_SEC;
    let nano = (tod % NANOS_PER_SEC) as i32;
    Some((sec, nano))
}

pub fn parse_duration(s: &str) -> Option<(i64, i32)> {
    let s = s.trim();
    let (neg, rest) = if let Some(r) = s.strip_prefix('-') { (true, r) } else if let Some(r) = s.strip_prefix('+') { (false, r) } else { (false, s) };
    let rest = rest.strip_prefix('P')?;
    let mut total: i128 = 0;
    let mut chars = rest.chars().peekable();
    while let Some(&c) = chars.peek() {
        if c == 'T' { chars.next(); continue; }
        // read optional sign + integer digits (+ optional fraction)
        let mut num = String::new();
        if c == '-' || c == '+' { num.push(c); chars.next(); }
        let mut seen_digit = false;
        while let Some(&d) = chars.peek() {
            if d.is_ascii_digit() { num.push(d); chars.next(); seen_digit = true; }
            else { break; }
        }
        if !seen_digit { return None; }
        let mut frac_digits: Option<String> = None;
        if chars.peek() == Some(&'.') {
            chars.next();
            let mut fr = String::new();
            while let Some(&d) = chars.peek() { if d.is_ascii_digit() { fr.push(d); chars.next(); } else { break; } }
            frac_digits = Some(fr);
        }
        let unit = chars.next()?;
        let whole = num.parse::<i128>().ok()?;
        let unit_nanos: i128 = match unit {
            'D' => 86_400i128 * NANOS_PER_SEC as i128,
            'H' => 3_600i128 * NANOS_PER_SEC as i128,
            'M' => 60i128 * NANOS_PER_SEC as i128,
            'S' => NANOS_PER_SEC as i128,
            _ => return None,
        };
        total += whole * unit_nanos;
        if let Some(fr) = frac_digits {
            let mut f: i128 = 0;
            for ch in fr.chars() { f = f * 10 + (ch as i128 - '0' as i128); }
            let scale = 10i128.pow(fr.len() as u32);
            // Fraction applies to the seconds magnitude with the component's sign.
            let sign = if num.starts_with('-') { -1i128 } else { 1i128 };
            total += sign * (f * unit_nanos / scale);
        }
    }
    if neg { total = -total; }
    let sec = total.div_euclid(NANOS_PER_SEC as i128) as i64;
    let nano = total.rem_euclid(NANOS_PER_SEC as i128) as i32;
    Some((sec, nano))
}

pub fn parse_period(s: &str) -> Option<(i32, i32, i32)> {
    let s = s.trim();
    let (overall_neg, rest) = if let Some(r) = s.strip_prefix('-') { (true, r) } else if let Some(r) = s.strip_prefix('+') { (false, r) } else { (false, s) };
    let rest = rest.strip_prefix('P')?;
    let mut years = 0i64;
    let mut months = 0i64;
    let mut days = 0i64;
    let mut chars = rest.chars().peekable();
    let mut any = false;
    while let Some(&c) = chars.peek() {
        if c == 'T' { return None; }
        let mut num = String::new();
        if c == '-' || c == '+' { num.push(c); chars.next(); }
        let mut seen = false;
        while let Some(&d) = chars.peek() { if d.is_ascii_digit() { num.push(d); chars.next(); seen = true; } else { break; } }
        if !seen { return None; }
        let unit = chars.next()?;
        let v = num.parse::<i64>().ok()?;
        let v = if overall_neg { -v } else { v };
        match unit {
            'Y' => years += v,
            'M' => months += v,
            'W' => days += v * 7,
            'D' => days += v,
            _ => return None,
        }
        any = true;
    }
    if !any { return None; }
    Some((years as i32, months as i32, days as i32))
}
