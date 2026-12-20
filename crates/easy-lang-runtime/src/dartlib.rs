//! `dart:` library helper implementations for the reference interpreter (JSON, UTF-8, Base64,
//! regular expressions, number formatting, date formatting, and host filesystem I/O via
//! `std` on non-wasm targets). `no_std` + `alloc` only on wasm.
use alloc::boxed::Box;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use crate::SVal;

// ---------------------------------------------------------------------------------------------
// JSON
// ---------------------------------------------------------------------------------------------

fn json_escape(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => { out.push_str(&format!("\\u{:04x}", c as u32)); }
            c => out.push(c),
        }
    }
    out.push('"');
}

pub fn json_encode(v: &SVal) -> String {
    let mut out = String::new();
    enc_value(v, &mut out);
    out
}

fn enc_value(v: &SVal, out: &mut String) {
    match v {
        SVal::Int(i) => out.push_str(&format!("{}", i)),
        SVal::Float(f) => out.push_str(&crate::num_to_string(*f)),
        SVal::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        SVal::Str(s) => json_escape(s, out),
        SVal::Unit => out.push_str("null"),
        SVal::List(xs) | SVal::Tuple(xs) | SVal::Agg(xs) => {
            out.push('[');
            for (i, x) in xs.iter().enumerate() {
                if i > 0 { out.push(','); }
                enc_value(x, out);
            }
            out.push(']');
        }
        SVal::Vec(xs) => {
            out.push('[');
            for (i, x) in xs.iter().enumerate() {
                if i > 0 { out.push(','); }
                out.push_str(&format!("{}", x));
            }
            out.push(']');
        }
        SVal::Dict(kv) => {
            out.push('{');
            for (i, (k, val)) in kv.iter().enumerate() {
                if i > 0 { out.push(','); }
                match k {
                    SVal::Str(s) => json_escape(s, out),
                    other => { let mut ks = String::new(); enc_value(other, &mut ks); json_escape(&ks, out); }
                }
                out.push(':');
                enc_value(val, out);
            }
            out.push('}');
        }
        SVal::Rec(fields) => {
            out.push('{');
            for (i, (k, val)) in fields.iter().enumerate() {
                if i > 0 { out.push(','); }
                json_escape(k, out);
                out.push(':');
                enc_value(val, out);
            }
            out.push('}');
        }
        other => json_escape(&other.show(), out),
    }
}

pub fn json_decode(s: &str) -> SVal {
    let chars: Vec<char> = s.chars().collect();
    let mut p = 0usize;
    let v = dec_value(&chars, &mut p);
    v.unwrap_or(SVal::Unit)
}

fn skip_ws(c: &[char], p: &mut usize) {
    while *p < c.len() && (c[*p] == ' ' || c[*p] == '\n' || c[*p] == '\r' || c[*p] == '\t') { *p += 1; }
}

fn dec_value(c: &[char], p: &mut usize) -> Option<SVal> {
    skip_ws(c, p);
    if *p >= c.len() { return None; }
    match c[*p] {
        '{' => {
            *p += 1;
            let mut kv: Vec<(SVal, SVal)> = Vec::new();
            skip_ws(c, p);
            if *p < c.len() && c[*p] == '}' { *p += 1; return Some(SVal::Dict(kv)); }
            loop {
                skip_ws(c, p);
                let k = dec_value(c, p)?;
                skip_ws(c, p);
                if *p >= c.len() || c[*p] != ':' { return None; }
                *p += 1;
                let v = dec_value(c, p)?;
                kv.push((k, v));
                skip_ws(c, p);
                if *p < c.len() && c[*p] == ',' { *p += 1; continue; }
                if *p < c.len() && c[*p] == '}' { *p += 1; break; }
                return None;
            }
            Some(SVal::Dict(kv))
        }
        '[' => {
            *p += 1;
            let mut xs: Vec<SVal> = Vec::new();
            skip_ws(c, p);
            if *p < c.len() && c[*p] == ']' { *p += 1; return Some(SVal::List(xs)); }
            loop {
                let v = dec_value(c, p)?;
                xs.push(v);
                skip_ws(c, p);
                if *p < c.len() && c[*p] == ',' { *p += 1; continue; }
                if *p < c.len() && c[*p] == ']' { *p += 1; break; }
                return None;
            }
            Some(SVal::List(xs))
        }
        '"' => {
            *p += 1;
            let mut s = String::new();
            while *p < c.len() && c[*p] != '"' {
                if c[*p] == '\\' && *p + 1 < c.len() {
                    *p += 1;
                    match c[*p] {
                        'n' => s.push('\n'), 'r' => s.push('\r'), 't' => s.push('\t'),
                        'u' => {
                            let mut code = 0u32;
                            for k in 1..=4 {
                                if *p + k < c.len() {
                                    if let Some(d) = c[*p + k].to_digit(16) { code = code * 16 + d; }
                                }
                            }
                            *p += 4;
                            if let Some(ch) = char::from_u32(code) { s.push(ch); }
                        }
                        other => s.push(other),
                    }
                    *p += 1;
                } else { s.push(c[*p]); *p += 1; }
            }
            if *p < c.len() { *p += 1; }
            Some(SVal::Str(s))
        }
        't' => { *p += 4; Some(SVal::Bool(true)) }
        'f' => { *p += 5; Some(SVal::Bool(false)) }
        'n' => { *p += 4; Some(SVal::Int(0)) }
        _ => {
            let start = *p;
            let mut is_float = false;
            if *p < c.len() && (c[*p] == '-' || c[*p] == '+') { *p += 1; }
            while *p < c.len() && (c[*p].is_ascii_digit() || c[*p] == '.' || c[*p] == 'e' || c[*p] == 'E' || c[*p] == '+' || c[*p] == '-') {
                if c[*p] == '.' || c[*p] == 'e' || c[*p] == 'E' { is_float = true; }
                *p += 1;
            }
            let txt: String = c[start..*p].iter().collect();
            if is_float {
                txt.parse::<f64>().ok().map(SVal::Float)
            } else {
                txt.parse::<i64>().ok().map(SVal::Int).or_else(|| txt.parse::<f64>().ok().map(SVal::Float))
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// UTF-8 and Base64 (byte lists are SVal::List of Int)
// ---------------------------------------------------------------------------------------------

pub fn utf8_encode(s: &str) -> SVal {
    SVal::List(s.as_bytes().iter().map(|b| SVal::Int(*b as i64)).collect())
}

pub fn bytes_of(v: &SVal) -> Vec<u8> {
    match v {
        SVal::List(xs) | SVal::Tuple(xs) | SVal::Agg(xs) => {
            let mut out = Vec::new();
            for x in xs {
                let n = match x { SVal::Int(i) => *i, SVal::Float(f) => *f as i64, SVal::Bool(b) => if *b { 1 } else { 0 }, _ => 0 };
                out.push(n as u8);
            }
            out
        }
        SVal::Vec(xs) => xs.iter().map(|i| *i as u8).collect(),
        SVal::Str(s) => s.as_bytes().to_vec(),
        _ => Vec::new(),
    }
}

pub fn utf8_decode(v: &SVal) -> String {
    match v {
        SVal::Str(s) => s.clone(),
        other => String::from_utf8_lossy(&bytes_of(other)).into_owned(),
    }
}

const B64: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn base64_encode(v: &SVal) -> String {
    let data = bytes_of(v);
    let mut out = String::new();
    let mut i = 0usize;
    while i + 2 < data.len() {
        let n = ((data[i] as u32) << 16) | ((data[i + 1] as u32) << 8) | data[i + 2] as u32;
        out.push(B64[((n >> 18) & 63) as usize] as char);
        out.push(B64[((n >> 12) & 63) as usize] as char);
        out.push(B64[((n >> 6) & 63) as usize] as char);
        out.push(B64[(n & 63) as usize] as char);
        i += 3;
    }
    let rem = data.len() - i;
    if rem == 1 {
        let n = (data[i] as u32) << 16;
        out.push(B64[((n >> 18) & 63) as usize] as char);
        out.push(B64[((n >> 12) & 63) as usize] as char);
        out.push('='); out.push('=');
    } else if rem == 2 {
        let n = ((data[i] as u32) << 16) | ((data[i + 1] as u32) << 8);
        out.push(B64[((n >> 18) & 63) as usize] as char);
        out.push(B64[((n >> 12) & 63) as usize] as char);
        out.push(B64[((n >> 6) & 63) as usize] as char);
        out.push('=');
    }
    out
}

pub fn base64_decode(s: &str) -> SVal {
    let mut vals: Vec<u8> = Vec::new();
    for b in s.bytes() {
        if b == b'=' { break; }
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => continue,
        };
        vals.push(v);
    }
    let mut out: Vec<u8> = Vec::new();
    let mut i = 0usize;
    while i + 3 < vals.len() {
        let n = ((vals[i] as u32) << 18) | ((vals[i + 1] as u32) << 12) | ((vals[i + 2] as u32) << 6) | vals[i + 3] as u32;
        out.push(((n >> 16) & 255) as u8);
        out.push(((n >> 8) & 255) as u8);
        out.push((n & 255) as u8);
        i += 4;
    }
    let rem = vals.len() - i;
    if rem == 2 {
        let n = ((vals[i] as u32) << 18) | ((vals[i + 1] as u32) << 12);
        out.push(((n >> 16) & 255) as u8);
    } else if rem == 3 {
        let n = ((vals[i] as u32) << 18) | ((vals[i + 1] as u32) << 12) | ((vals[i + 2] as u32) << 6);
        out.push(((n >> 16) & 255) as u8);
        out.push(((n >> 8) & 255) as u8);
    }
    SVal::List(out.into_iter().map(|b| SVal::Int(b as i64)).collect())
}

// ---------------------------------------------------------------------------------------------
// Regular expressions (subset: literals, ., classes, \d\w\s, groups, alternation, * + ? {m,n},
// anchors ^ $). Returns match ranges over char indices.
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Debug)]
enum RNode {
    Empty,
    Char(char),
    Any,
    Class(Vec<(char, char)>, bool),
    Digit(bool),
    Word(bool),
    Space(bool),
    Seq(Vec<RNode>),
    Alt(Vec<RNode>),
    Rep(Box<RNode>, usize, Option<usize>),
    Start,
    End,
}

struct RParser { c: Vec<char>, p: usize }
impl RParser {
    fn peek(&self) -> Option<char> { self.c.get(self.p).copied() }
    fn next(&mut self) -> Option<char> { let x = self.peek(); self.p += 1; x }
    fn parse_alt(&mut self) -> RNode {
        let mut alts = vec![self.parse_seq()];
        while self.peek() == Some('|') { self.p += 1; alts.push(self.parse_seq()); }
        if alts.len() == 1 { alts.pop().unwrap() } else { RNode::Alt(alts) }
    }
    fn parse_seq(&mut self) -> RNode {
        let mut items: Vec<RNode> = Vec::new();
        while let Some(c) = self.peek() {
            if c == ')' || c == '|' { break; }
            let mut atom = self.parse_atom();
            // quantifier
            if let Some(q) = self.peek() {
                let mut min = 0usize; let mut max: Option<usize> = None; let mut is_q = true;
                match q {
                    '*' => { self.p += 1; max = None; }
                    '+' => { self.p += 1; min = 1; max = None; }
                    '?' => { self.p += 1; max = Some(1); }
                    '{' => {
                        let save = self.p;
                        self.p += 1;
                        let mut n1 = String::new();
                        while matches!(self.peek(), Some(ch) if ch.is_ascii_digit()) { n1.push(self.next().unwrap()); }
                        if n1.is_empty() { self.p = save; is_q = false; }
                        else if self.peek() == Some('}') { self.p += 1; let n = n1.parse::<usize>().unwrap_or(1); min = n; max = Some(n); }
                        else if self.peek() == Some(',') {
                            self.p += 1;
                            let mut n2 = String::new();
                            while matches!(self.peek(), Some(ch) if ch.is_ascii_digit()) { n2.push(self.next().unwrap()); }
                            if self.peek() == Some('}') { self.p += 1; min = n1.parse().unwrap_or(0); max = if n2.is_empty() { None } else { Some(n2.parse().unwrap_or(min)) }; }
                            else { self.p = save; is_q = false; }
                        } else { self.p = save; is_q = false; }
                    }
                    _ => { is_q = false; }
                }
                if is_q {
                    if self.peek() == Some('?') { self.p += 1; } // lazy modifier: treated as greedy for match set
                    atom = RNode::Rep(Box::new(atom), min, max);
                }
            }
            items.push(atom);
        }
        match items.len() { 0 => RNode::Empty, 1 => items.pop().unwrap(), _ => RNode::Seq(items) }
    }
    fn parse_atom(&mut self) -> RNode {
        match self.next() {
            Some('(') => { let inner = self.parse_alt(); if self.peek() == Some(')') { self.p += 1; } inner }
            Some('[') => self.parse_class(),
            Some('.') => RNode::Any,
            Some('^') => RNode::Start,
            Some('$') => RNode::End,
            Some('\\') => match self.next() {
                Some('d') => RNode::Digit(true),
                Some('D') => RNode::Digit(false),
                Some('w') => RNode::Word(true),
                Some('W') => RNode::Word(false),
                Some('s') => RNode::Space(true),
                Some('S') => RNode::Space(false),
                Some(ch) => RNode::Char(ch),
                None => RNode::Empty,
            },
            Some(ch) => RNode::Char(ch),
            None => RNode::Empty,
        }
    }
    fn parse_class(&mut self) -> RNode {
        let mut neg = false;
        if self.peek() == Some('^') { neg = true; self.p += 1; }
        let mut ranges: Vec<(char, char)> = Vec::new();
        while let Some(c) = self.peek() {
            if c == ']' { self.p += 1; break; }
            self.p += 1;
            let lo = if c == '\\' {
                match self.next() {
                    Some('d') => { ranges.push(('0', '9')); continue; }
                    Some('w') => { ranges.push(('a', 'z')); ranges.push(('A', 'Z')); ranges.push(('0', '9')); ranges.push(('_', '_')); continue; }
                    Some('s') => { ranges.push((' ', ' ')); ranges.push(('\t', '\t')); ranges.push(('\n', '\n')); continue; }
                    Some(x) => x, None => break,
                }
            } else { c };
            if self.peek() == Some('-') && self.c.get(self.p + 1).copied() != Some(']') {
                self.p += 1;
                let hi = self.next().unwrap_or(lo);
                ranges.push((lo, hi));
            } else {
                ranges.push((lo, lo));
            }
        }
        RNode::Class(ranges, neg)
    }
}

fn parse_regex(pat: &str) -> RNode {
    let mut p = RParser { c: pat.chars().collect(), p: 0 };
    p.parse_alt()
}

fn atom_match(node: &RNode, c: char) -> bool {
    match node {
        RNode::Char(x) => *x == c,
        RNode::Any => c != '\n',
        RNode::Digit(pos) => c.is_ascii_digit() == *pos,
        RNode::Word(pos) => (c.is_ascii_alphanumeric() || c == '_') == *pos,
        RNode::Space(pos) => c.is_whitespace() == *pos,
        RNode::Class(ranges, neg) => {
            let hit = ranges.iter().any(|(lo, hi)| c >= *lo && c <= *hi);
            hit != *neg
        }
        _ => false,
    }
}

/// All end positions reachable by matching `node` starting at `pos` (first match semantics: the
/// returned vector is ordered by preference — greedy first).
fn match_node(node: &RNode, s: &[char], pos: usize, limit: usize) -> Vec<usize> {
    match node {
        RNode::Empty => vec![pos],
        RNode::Char(_) | RNode::Any | RNode::Class(..) | RNode::Digit(_) | RNode::Word(_) | RNode::Space(_) => {
            if pos < limit && atom_match(node, s[pos]) { vec![pos + 1] } else { Vec::new() }
        }
        RNode::Start => if pos == 0 { vec![pos] } else { Vec::new() },
        RNode::End => if pos == limit { vec![pos] } else { Vec::new() },
        RNode::Seq(items) => {
            let mut cur = vec![pos];
            for it in items {
                let mut nxt: Vec<usize> = Vec::new();
                for p in cur {
                    for q in match_node(it, s, p, limit) {
                        if !nxt.contains(&q) { nxt.push(q); }
                    }
                }
                cur = nxt;
                if cur.is_empty() { break; }
            }
            cur
        }
        RNode::Alt(alts) => {
            let mut out: Vec<usize> = Vec::new();
            for a in alts {
                for q in match_node(a, s, pos, limit) {
                    if !out.contains(&q) { out.push(q); }
                }
            }
            out
        }
        RNode::Rep(inner, min, max) => {
            // Greedy: explore deeper counts first; collect positions by count.
            let mut levels: Vec<Vec<usize>> = vec![vec![pos]];
            let mut maxc = max.unwrap_or(64).min(64).max(*min);
            let mut c = 0usize;
            while c < maxc {
                let mut nxt: Vec<usize> = Vec::new();
                for p in levels[c].clone() {
                    for q in match_node(inner, s, p, limit) {
                        // Guard against zero-width infinite loops.
                        if q != p && !nxt.contains(&q) { nxt.push(q); }
                    }
                }
                if nxt.is_empty() { break; }
                levels.push(nxt);
                c += 1;
            }
            let mut out: Vec<usize> = Vec::new();
            let mut k = levels.len() - 1;
            loop {
                if k >= *min {
                    for q in levels[k].clone() { if !out.contains(&q) { out.push(q); } }
                }
                if k == 0 { break; }
                k -= 1;
            }
            let _ = &mut maxc;
            out
        }
    }
}

pub fn regex_find_all(pat: &str, text: &str) -> Vec<(usize, usize)> {
    let node = parse_regex(pat);
    let s: Vec<char> = text.chars().collect();
    let n = s.len();
    let mut out: Vec<(usize, usize)> = Vec::new();
    let mut start = 0usize;
    while start <= n {
        let mut found: Option<usize> = None;
        for p in start..=n {
            // Prefer the longest match for greedy semantics: match_node returns greedy order.
            if let Some(&end) = match_node(&node, &s, p, n).first() {
                found = Some(if end == p { p + 1 } else { end });
                let (a, b) = (p, if end == p { p + 1 } else { end });
                out.push((a, b.min(n)));
                start = if end > p { end } else { p + 1 };
                let _ = found;
                break;
            }
        }
        if found.is_none() { break; }
        if out.len() > 10000 { break; }
    }
    out
}

pub fn regex_has_match(pat: &str, text: &str) -> bool {
    let node = parse_regex(pat);
    let s: Vec<char> = text.chars().collect();
    let n = s.len();
    for p in 0..=n {
        if !match_node(&node, &s, p, n).is_empty() { return true; }
    }
    false
}

pub fn regex_first_match(pat: &str, text: &str) -> Option<String> {
    let node = parse_regex(pat);
    let s: Vec<char> = text.chars().collect();
    let n = s.len();
    for p in 0..=n {
        if let Some(&end) = match_node(&node, &s, p, n).first() {
            return Some(s[p..end.min(n)].iter().collect());
        }
    }
    None
}

// ---------------------------------------------------------------------------------------------
// Number formatting (`toStringAsFixed`) and DateTime ISO formatting
// ---------------------------------------------------------------------------------------------

/// Dart `num.toStringAsFixed(digits)`: decimal with exactly `digits` fraction digits, rounding the
/// decimal expansion half away from zero.
pub fn to_fixed(v: &SVal, digits: i64) -> String {
    let digits = digits.max(0).min(20) as usize;
    let f = match v { SVal::Float(x) => *x, SVal::Int(i) => *i as f64, SVal::Bool(b) => if *b { 1.0 } else { 0.0 }, _ => 0.0 };
    let neg = f < 0.0;
    let af = if neg { -f } else { f };
    // Dart's toStringAsFixed rounds the exact binary double value half away from zero: scale in
    // floating point (`1.005 * 100 == 100.49999999999999`) and take floor(x + 0.5).
    let mut pow10 = 1.0f64;
    for _ in 0..digits { pow10 *= 10.0; }
    let scaled = libm::floor(af * pow10 + 0.5);
    let mut ints = format!("{:.0}", scaled);
    if digits > 0 {
        while ints.len() <= digits { ints.insert(0, '0'); }
        let split = ints.len() - digits;
        let frac = ints.split_off(split);
        let mut out = String::new();
        let nonzero = ints.chars().any(|c| c != '0') || frac.chars().any(|c| c != '0');
        if neg && nonzero { out.push('-'); }
        out.push_str(&ints);
        out.push('.');
        out.push_str(&frac);
        out
    } else {
        let mut out = String::new();
        if neg && ints.chars().any(|c| c != '0') { out.push('-'); }
        out.push_str(&ints);
        out
    }
}

pub fn date_iso(y: i64, mo: i64, d: i64, h: i64, mi: i64, s: i64) -> String {
    format!("{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.000Z", y, mo, d, h, mi, s)
}

/// Dart `Uri.parse` in the subset needed by the demos: returns
/// `[scheme, host, port, path, queryParameters(dict)]`.
pub fn uri_parse(u: &str) -> SVal {
    let mut rest = u;
    let mut scheme = String::from("");
    if let Some(idx) = rest.find("://") {
        scheme = rest[..idx].to_string();
        rest = &rest[idx + 3..];
    }
    let (mut before_q, query) = match rest.find('?') {
        Some(i) => (&rest[..i], &rest[i + 1..]),
        None => (rest, ""),
    };
    let _ = &mut before_q;
    let mut path = String::from("");
    let mut hostport = before_q;
    if let Some(i) = before_q.find('/') {
        hostport = &before_q[..i];
        path = before_q[i..].to_string();
    }
    let (host, port) = match hostport.rfind(':') {
        Some(i) => (hostport[..i].to_string(), hostport[i + 1..].parse::<i64>().unwrap_or(0)),
        None => (hostport.to_string(), 0),
    };
    let mut qp: Vec<(SVal, SVal)> = Vec::new();
    if !query.is_empty() {
        for part in query.split('&') {
            if part.is_empty() { continue; }
            match part.split_once('=') {
                Some((k, val)) => qp.push((SVal::Str(k.to_string()), SVal::Str(val.to_string()))),
                None => qp.push((SVal::Str(part.to_string()), SVal::Str(String::new()))),
            }
        }
    }
    SVal::List(vec![
        SVal::Str(scheme),
        SVal::Str(host),
        SVal::Int(port),
        SVal::Str(path),
        SVal::Dict(qp),
    ])
}


// ---------------------------------------------------------------------------------------------
// dart:io — host filesystem / platform. On non-wasm targets these use the real OS filesystem
// through `std`; on wasm32 (no std) they degrade to safe stubs (false / empty / -1).
// ---------------------------------------------------------------------------------------------

#[cfg(not(target_arch = "wasm32"))]
mod io_impl {
    extern crate std;
    use alloc::string::{String, ToString};
    use alloc::vec::Vec;
    use std::fs;
    use std::io::Write;

    fn path_of(s: &str) -> &str { s }

    pub fn file_exists(p: &str) -> bool { fs::metadata(path_of(p)).map(|m| m.is_file()).unwrap_or(false) }
    pub fn file_read(p: &str) -> String { fs::read_to_string(path_of(p)).unwrap_or_default() }
    pub fn file_write(p: &str, data: &str, append: bool) -> bool {
        let res = if append {
            fs::OpenOptions::new().create(true).append(true).open(path_of(p)).and_then(|mut f| f.write_all(data.as_bytes()))
        } else {
            fs::write(path_of(p), data.as_bytes())
        };
        res.is_ok()
    }
    pub fn file_delete(p: &str) -> bool { fs::remove_file(path_of(p)).is_ok() }
    pub fn file_copy(src: &str, dst: &str) -> bool { fs::copy(path_of(src), path_of(dst)).is_ok() }
    pub fn file_length(p: &str) -> i64 { fs::metadata(path_of(p)).map(|m| m.len() as i64).unwrap_or(-1) }
    pub fn file_lines(p: &str) -> Vec<String> {
        let s = file_read(p);
        let mut out: Vec<String> = Vec::new();
        if s.is_empty() { return out; }
        // Dart's readAsLinesSync splits on '\n' / '\r\n' and drops a trailing empty line.
        let mut cur = String::new();
        let bytes = s.as_bytes();
        let mut i = 0usize;
        while i < bytes.len() {
            if bytes[i] == b'\r' && i + 1 < bytes.len() && bytes[i + 1] == b'\n' { out.push(core::mem::take(&mut cur)); i += 2; continue; }
            if bytes[i] == b'\n' { out.push(core::mem::take(&mut cur)); i += 1; continue; }
            cur.push(bytes[i] as char);
            i += 1;
        }
        if !cur.is_empty() { out.push(cur); }
        out
    }
    pub fn dir_exists(p: &str) -> bool { fs::metadata(path_of(p)).map(|m| m.is_dir()).unwrap_or(false) }
    pub fn dir_create(p: &str, recursive: bool) -> bool {
        let r = if recursive { fs::create_dir_all(path_of(p)) } else { fs::create_dir(path_of(p)) };
        r.is_ok()
    }
    pub fn dir_delete(p: &str, recursive: bool) -> bool {
        let r = if recursive { fs::remove_dir_all(path_of(p)) } else { fs::remove_dir(path_of(p)) };
        r.is_ok()
    }
    pub fn dir_temp(prefix: &str) -> String {
        let base = std::env::temp_dir();
        let pid = std::process::id();
        let mut n = 0u32;
        loop {
            let cand = base.join(alloc::format!("{}{}_{}_{:08x}", prefix, pid, n, (pid.wrapping_mul(2654435761)) & 0xffff));
            if fs::create_dir(&cand).is_ok() { return cand.to_string_lossy().to_string(); }
            n += 1;
            if n > 10_000 { return String::new(); }
        }
    }
    fn walk(dir: &str, recursive: bool, out: &mut Vec<String>) {
        if let Ok(rd) = fs::read_dir(path_of(dir)) {
            let mut names: Vec<String> = rd.filter_map(|e| e.ok()).map(|e| e.path().to_string_lossy().to_string()).collect();
            names.sort();
            for n in names {
                if recursive && fs::metadata(&n).map(|m| m.is_dir()).unwrap_or(false) { walk(&n, true, out); }
                out.push(n);
            }
        }
    }
    pub fn dir_list(p: &str, recursive: bool) -> Vec<String> {
        let mut out = Vec::new();
        walk(p, recursive, &mut out);
        out
    }
    pub fn platform_os() -> String { std::env::consts::OS.to_string() }
    pub fn platform_env(name: &str) -> String { std::env::var(name).unwrap_or_default() }
    pub fn platform_sep() -> String { std::string::String::from(std::path::MAIN_SEPARATOR) }
    pub fn system_temp() -> String { std::env::temp_dir().to_string_lossy().to_string() }
}

#[cfg(target_arch = "wasm32")]
mod io_impl {
    use alloc::string::String;
    use alloc::vec::Vec;
    pub fn file_exists(_p: &str) -> bool { false }
    pub fn file_read(_p: &str) -> String { String::new() }
    pub fn file_write(_p: &str, _d: &str, _a: bool) -> bool { false }
    pub fn file_delete(_p: &str) -> bool { false }
    pub fn file_copy(_s: &str, _d: &str) -> bool { false }
    pub fn file_length(_p: &str) -> i64 { -1 }
    pub fn file_lines(_p: &str) -> Vec<String> { Vec::new() }
    pub fn dir_exists(_p: &str) -> bool { false }
    pub fn dir_create(_p: &str, _r: bool) -> bool { false }
    pub fn dir_delete(_p: &str, _r: bool) -> bool { false }
    pub fn dir_temp(_p: &str) -> String { String::new() }
    pub fn dir_list(_p: &str, _r: bool) -> Vec<String> { Vec::new() }
    pub fn platform_os() -> String { String::from("linux") }
    pub fn platform_env(_n: &str) -> String { String::new() }
    pub fn platform_sep() -> String { String::from("/") }
    pub fn system_temp() -> String { String::from("/tmp") }
}

pub fn file_exists(p: &str) -> bool { io_impl::file_exists(p) }
pub fn file_read(p: &str) -> String { io_impl::file_read(p) }
pub fn file_write(p: &str, data: &str, append: bool) -> bool { io_impl::file_write(p, data, append) }
pub fn file_delete(p: &str) -> bool { io_impl::file_delete(p) }
pub fn file_copy(src: &str, dst: &str) -> bool { io_impl::file_copy(src, dst) }
pub fn file_length(p: &str) -> i64 { io_impl::file_length(p) }
pub fn file_lines(p: &str) -> Vec<String> { io_impl::file_lines(p) }
pub fn dir_exists(p: &str) -> bool { io_impl::dir_exists(p) }
pub fn dir_create(p: &str, recursive: bool) -> bool { io_impl::dir_create(p, recursive) }
pub fn dir_delete(p: &str, recursive: bool) -> bool { io_impl::dir_delete(p, recursive) }
pub fn dir_temp(prefix: &str) -> String { io_impl::dir_temp(prefix) }
pub fn dir_list(p: &str, recursive: bool) -> Vec<String> { io_impl::dir_list(p, recursive) }
pub fn platform_os() -> String { io_impl::platform_os() }
pub fn platform_env(name: &str) -> String { io_impl::platform_env(name) }
pub fn platform_sep() -> String { io_impl::platform_sep() }
pub fn system_temp() -> String { io_impl::system_temp() }
