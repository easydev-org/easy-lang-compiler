//! `java.net` (`URI`/`URL`/`URLEncoder`/`URLDecoder`) and `java.sql` (`Date`/`Time`/`Timestamp`)
//! value helpers for the reference interpreter. `no_std` + `alloc` only.
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

#[derive(Clone, Debug)]
pub struct UriParts {
    pub scheme: String,
    pub authority: String,
    pub host: String,
    pub port: i64,
    pub path: String,
    pub query: Option<String>,
    pub fragment: Option<String>,
    pub raw: String,
}

fn is_unreserved(c: u8) -> bool { c.is_ascii_alphanumeric() || matches!(c, b'-' | b'.' | b'_' | b'~') }

pub fn url_encode(s: &str, form: bool) -> String {
    let mut out = String::new();
    for &b in s.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'*') {
            out.push(b as char);
        } else if b == b' ' && form {
            out.push('+');
        } else {
            out.push('%');
            out.push_str(&format!("{:02X}", b));
        }
    }
    out
}

pub fn url_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out: Vec<u8> = Vec::new();
    let mut i = 0usize;
    while i < b.len() {
        match b[i] {
            b'+' => { out.push(b' '); i += 1; }
            b'%' if i + 2 < b.len() => {
                let hi = (b[i + 1] as char).to_digit(16);
                let lo = (b[i + 2] as char).to_digit(16);
                if let (Some(h), Some(l)) = (hi, lo) { out.push((h * 16 + l) as u8); i += 3; } else { out.push(b'%'); i += 1; }
            }
            x => { out.push(x); i += 1; }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Percent-encode a path/query/fragment component the way `new URI(scheme, host, path, query, frag)`
/// does for spaces and non-ASCII (leaves URI delimiters intact).
pub fn encode_component(s: &str) -> String {
    let mut out = String::new();
    for &b in s.as_bytes() {
        if b > 0x20 && b < 0x7f { out.push(b as char); } else {
            out.push('%');
            out.push_str(&format!("{:02X}", b));
        }
    }
    out
}

fn valid_scheme(s: &str) -> bool {
    if s.is_empty() { return false; }
    let b = s.as_bytes();
    if !b[0].is_ascii_alphabetic() { return false; }
    b.iter().all(|&c| c.is_ascii_alphanumeric() || matches!(c, b'+' | b'-' | b'.'))
}

pub fn parse_uri(s: &str) -> UriParts {
    let mut rest = s;
    let mut scheme = String::new();
    if let Some(i) = rest.find(':') {
        let cand = &rest[..i];
        if !cand.contains('/') && !cand.contains('?') && !cand.contains('#') && valid_scheme(cand) {
            scheme = cand.to_string();
            rest = &rest[i + 1..];
        }
    }
    let mut authority = String::new();
    let mut host = String::new();
    let mut port: i64 = -1;
    if let Some(r) = rest.strip_prefix("//") {
        let end = r.find(|c| c == '/' || c == '?' || c == '#').unwrap_or(r.len());
        authority = r[..end].to_string();
        rest = &r[end..];
        let hp = match authority.rfind('@') { Some(i) => &authority[i + 1..], None => &authority[..] };
        if let Some(c) = hp.rfind(':') {
            if hp[c + 1..].chars().all(|ch| ch.is_ascii_digit()) && c + 1 < hp.len() {
                host = hp[..c].to_string();
                port = hp[c + 1..].parse::<i64>().unwrap_or(-1);
            } else { host = hp.to_string(); }
        } else { host = hp.to_string(); }
    }
    let mut fragment = None;
    if let Some(i) = rest.find('#') {
        fragment = Some(rest[i + 1..].to_string());
        rest = &rest[..i];
    }
    let mut query = None;
    if let Some(i) = rest.find('?') {
        query = Some(rest[i + 1..].to_string());
        rest = &rest[..i];
    }
    let path = rest.to_string();
    UriParts { scheme, authority, host, port, path, query, fragment, raw: s.to_string() }
}

pub fn uri_to_string(u: &UriParts) -> String {
    let mut out = String::new();
    if !u.scheme.is_empty() { out.push_str(&u.scheme); out.push(':'); }
    if !u.authority.is_empty() {
        out.push_str("//");
        out.push_str(&u.authority);
    } else if !u.host.is_empty() {
        out.push_str("//");
        out.push_str(&u.host);
        if u.port != -1 { out.push_str(&format!(":{}", u.port)); }
    }
    out.push_str(&u.path);
    if let Some(q) = &u.query { out.push('?'); out.push_str(q); }
    if let Some(f) = &u.fragment { out.push('#'); out.push_str(f); }
    out
}

/// RFC 3986 `remove_dot_segments`.
pub fn remove_dot_segments(path: &str) -> String {
    let mut input = path.to_string();
    let mut out = String::new();
    while !input.is_empty() {
        if input.starts_with("../") { input = input[3..].to_string(); }
        else if input.starts_with("./") { input = input[2..].to_string(); }
        else if input.starts_with("/./") { input = format!("/{}", &input[3..]); }
        else if input == "/." { input = String::from("/"); }
        else if input.starts_with("/../") {
            input = format!("/{}", &input[4..]);
            if let Some(p) = out.rfind('/') { out.truncate(p); } else { out.clear(); }
        } else if input == "/.." {
            input = String::from("/");
            if let Some(p) = out.rfind('/') { out.truncate(p); } else { out.clear(); }
        } else if input == "." || input == ".." { input.clear(); }
        else {
            let seg_end = if input.starts_with('/') { input[1..].find('/').map(|i| i + 1).unwrap_or(input.len()) } else { input.find('/').unwrap_or(input.len()) };
            out.push_str(&input[..seg_end]);
            input = input[seg_end..].to_string();
        }
    }
    out
}

pub fn uri_resolve(base: &UriParts, refr: &UriParts) -> UriParts {
    let mut t = UriParts { scheme: String::new(), authority: String::new(), host: String::new(), port: -1, path: String::new(), query: None, fragment: refr.fragment.clone(), raw: String::new() };
    if !refr.scheme.is_empty() {
        t.scheme = refr.scheme.clone();
        t.authority = refr.authority.clone();
        t.host = refr.host.clone();
        t.port = refr.port;
        t.path = remove_dot_segments(&refr.path);
        t.query = refr.query.clone();
    } else {
        t.scheme = base.scheme.clone();
        if !refr.authority.is_empty() || !refr.host.is_empty() {
            t.authority = refr.authority.clone();
            t.host = refr.host.clone();
            t.port = refr.port;
            t.path = remove_dot_segments(&refr.path);
            t.query = refr.query.clone();
        } else {
            t.authority = base.authority.clone();
            t.host = base.host.clone();
            t.port = base.port;
            if refr.path.is_empty() {
                t.path = base.path.clone();
                t.query = if refr.query.is_some() { refr.query.clone() } else { base.query.clone() };
            } else {
                if refr.path.starts_with('/') {
                    t.path = remove_dot_segments(&refr.path);
                } else {
                    let merged = if !base.authority.is_empty() || !base.host.is_empty() {
                        if base.path.is_empty() { format!("/{}", refr.path) }
                        else {
                            let dir_end = base.path.rfind('/').map(|i| i + 1).unwrap_or(0);
                            format!("{}{}", &base.path[..dir_end], refr.path)
                        }
                    } else { refr.path.clone() };
                    t.path = remove_dot_segments(&merged);
                }
                t.query = refr.query.clone();
            }
        }
    }
    t.raw = uri_to_string(&t);
    t
}

// ---------------------------------------------------------------------------------------------
// java.sql Date / Time / Timestamp helpers (UTC, matching JDK with TZ=UTC)
// ---------------------------------------------------------------------------------------------

fn floor_div(a: i64, b: i64) -> i64 { a.div_euclid(b) }

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = y - if m <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719468;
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

pub fn format_date_millis(ms: i64) -> String {
    let days = floor_div(ms, 86_400_000);
    let (y, m, d) = civil_from_days(days);
    format!("{:04}-{:02}-{:02}", y, m, d)
}

pub fn format_time_millis(ms: i64) -> String {
    let t = ms.rem_euclid(86_400_000);
    let secs = t / 1000;
    format!("{:02}:{:02}:{:02}", secs / 3600, (secs % 3600) / 60, secs % 60)
}

pub fn format_timestamp(ms: i64, nanos: i32) -> String {
    let days = floor_div(ms, 86_400_000);
    let (y, m, d) = civil_from_days(days);
    let t = ms.rem_euclid(86_400_000);
    let secs = t / 1000;
    let mut frac = format!("{:09}", nanos.max(0));
    while frac.len() > 1 && frac.ends_with('0') { frac.pop(); }
    format!("{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{}", y, m, d, secs / 3600, (secs % 3600) / 60, secs % 60, frac)
}

pub fn parse_date_ms(s: &str) -> i64 {
    let p: Vec<&str> = s.trim().split('-').collect();
    if p.len() < 3 { return 0; }
    let y: i64 = p[0].parse().unwrap_or(0);
    let m: i64 = p[1].parse().unwrap_or(1);
    let d: i64 = p[2].parse().unwrap_or(1);
    days_from_civil(y, m, d) * 86_400_000
}

pub fn parse_time_ms(s: &str) -> i64 {
    let p: Vec<&str> = s.trim().split(':').collect();
    if p.len() < 2 { return 0; }
    let h: i64 = p[0].parse().unwrap_or(0);
    let mi: i64 = p[1].parse().unwrap_or(0);
    let sec: i64 = if p.len() > 2 { p[2].parse().unwrap_or(0) } else { 0 };
    ((h * 60 + mi) * 60 + sec) * 1000
}

/// `Timestamp.valueOf("yyyy-mm-dd hh:mm:ss[.frac]")` -> (epoch millis, nanos).
pub fn parse_timestamp(s: &str) -> (i64, i32) {
    let s = s.trim();
    let (dpart, tpart) = match s.find(' ') { Some(i) => (&s[..i], &s[i + 1..]), None => (s, "00:00:00") };
    let (tbase, frac) = match tpart.find('.') { Some(i) => (&tpart[..i], Some(&tpart[i + 1..])), None => (tpart, None) };
    let mut nanos = 0i32;
    if let Some(f) = frac {
        let mut v: i64 = 0;
        for ch in f.chars().take(9) { if let Some(d) = ch.to_digit(10) { v = v * 10 + d as i64; } }
        for _ in f.len().min(9)..9 { v *= 10; }
        nanos = v as i32;
    }
    let ms = parse_date_ms(dpart) + parse_time_ms(tbase);
    (ms, nanos)
}

/// Java `Locale.toString()`/display-name mapping for the common locales.
pub fn locale_display_name(name: &str) -> String {
    let (lang, country) = match name.split_once('_') { Some((l, c)) => (l, c), None => (name, "") };
    let ll = locale_display_language(lang);
    if country.is_empty() { ll } else { format!("{} ({})", ll, locale_display_country(country)) }
}
pub fn locale_display_language(lang: &str) -> String {
    match lang {
        "en" => "English", "de" => "German", "fr" => "French", "ja" => "Japanese",
        "zh" => "Chinese", "it" => "Italian", "ko" => "Korean", "es" => "Spanish",
        "ru" => "Russian", "pt" => "Portuguese", "" => "",
        _ => lang,
    }.to_string()
}
pub fn locale_display_country(country: &str) -> String {
    match country {
        "US" => "United States", "GB" => "United Kingdom", "DE" => "Germany", "FR" => "France",
        "JP" => "Japan", "CN" => "China", "IT" => "Italy", "CA" => "Canada", "TW" => "Taiwan",
        "KR" => "South Korea", "ES" => "Spain", "RU" => "Russia", "BR" => "Brazil", "" => "",
        _ => country,
    }.to_string()
}
pub fn currency_symbol(code: &str) -> String {
    match code {
        "USD" => "$", "EUR" => "€", "GBP" => "£", "JPY" => "¥", "CNY" => "¥", "KRW" => "₩",
        _ => code,
    }.to_string()
}
pub fn currency_fraction_digits(code: &str) -> i64 {
    match code {
        "JPY" | "KRW" => 0, "BHD" | "KWD" | "JOD" | "OMR" | "TND" => 3, _ => 2,
    }
}
