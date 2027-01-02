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

/// Dart `jsonEncode` with indentation (`JsonEncoder.withIndent(indent)`).
pub fn json_encode_indent(v: &SVal, indent: &str) -> String {
    let mut out = String::new();
    enc_value_indent(v, indent, 0, &mut out);
    out
}

fn enc_value_indent(v: &SVal, indent: &str, depth: usize, out: &mut String) {
    let pad = |d: usize, out: &mut String| { for _ in 0..d { out.push_str(indent); } };
    match v {
        SVal::List(xs) | SVal::Tuple(xs) | SVal::Agg(xs) => {
            if xs.is_empty() { out.push_str("[]"); return; }
            out.push_str("[\n");
            for (i, x) in xs.iter().enumerate() {
                if i > 0 { out.push_str(",\n"); }
                pad(depth + 1, out);
                enc_value_indent(x, indent, depth + 1, out);
            }
            out.push('\n'); pad(depth, out); out.push(']');
        }
        SVal::Dict(kv) => {
            if kv.is_empty() { out.push_str("{}"); return; }
            out.push_str("{\n");
            for (i, (k, val)) in kv.iter().enumerate() {
                if i > 0 { out.push_str(",\n"); }
                pad(depth + 1, out);
                match k { SVal::Str(s) => json_escape(s, out), other => { let mut ks = String::new(); enc_value_indent(other, indent, 0, &mut ks); json_escape(&ks, out); } }
                out.push_str(": ");
                enc_value_indent(val, indent, depth + 1, out);
            }
            out.push('\n'); pad(depth, out); out.push('}');
        }
        SVal::Rec(fields) => {
            if fields.is_empty() { out.push_str("{}"); return; }
            out.push_str("{\n");
            for (i, (k, val)) in fields.iter().enumerate() {
                if i > 0 { out.push_str(",\n"); }
                pad(depth + 1, out);
                json_escape(k, out);
                out.push_str(": ");
                enc_value_indent(val, indent, depth + 1, out);
            }
            out.push('\n'); pad(depth, out); out.push('}');
        }
        other => enc_value(other, out),
    }
}

pub fn base64_url_encode(v: &SVal) -> String {
    let std = base64_encode(v);
    let mut out = String::new();
    for c in std.chars() {
        match c { '+' => out.push('-'), '/' => out.push('_'), '=' => {}, other => out.push(other) }
    }
    out
}

pub fn base64_url_decode(s: &str) -> SVal {
    let mut fixed = String::new();
    for c in s.chars() {
        match c { '-' => fixed.push('+'), '_' => fixed.push('/'), other => fixed.push(other) }
    }
    while fixed.len() % 4 != 0 { fixed.push('='); }
    base64_decode(&fixed)
}

pub fn ascii_encode(s: &str) -> SVal {
    let mut out: Vec<SVal> = Vec::new();
    for b in s.bytes() { if b < 128 { out.push(SVal::Int(b as i64)); } }
    SVal::List(out)
}

pub fn ascii_decode(v: &SVal) -> String {
    let mut out = String::new();
    for x in bytes_of(v) { if x < 128 { out.push(x as char); } }
    out
}

/// Dart `LineSplitter.convert`: splits on `\n`, `\r\n` and `\r`, dropping a single trailing
/// empty line (like Dart's `String.split` semantics for line terminators).
pub fn line_split(s: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    if s.is_empty() { return out; }
    let b = s.as_bytes();
    let mut i = 0usize;
    let mut cur = String::new();
    while i < b.len() {
        if b[i] == b'\r' && i + 1 < b.len() && b[i + 1] == b'\n' { out.push(core::mem::take(&mut cur)); i += 2; continue; }
        if b[i] == b'\n' || b[i] == b'\r' { out.push(core::mem::take(&mut cur)); i += 1; continue; }
        cur.push(b[i] as char);
        i += 1;
    }
    if !cur.is_empty() { out.push(cur); }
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
        'n' => { *p += 4; Some(SVal::Unit) }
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
// Regular expressions (backtracking engine: literals, ., classes, \d\w\s\D\W\S, \b\B, groups
// including named `(?<name>...)` and non-capturing `(?:...)`, alternation, * + ? {m,n} lazy,
// anchors ^ $, lookahead `(?=...)`/`(?!...)`, lookbehind `(?<=...)`/`(?<!...)`, backrefs `\1`,
// and flags caseInsensitive/multiLine/dotAll).
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Copy, Default)]
pub struct RxFlags { pub case_insensitive: bool, pub multi_line: bool, pub dot_all: bool, pub unicode: bool }

#[derive(Clone, Debug)]
enum RNode {
    Empty,
    Char(char),
    Any,
    Class(Vec<(char, char)>, Vec<(String, bool)>, bool),
    Digit(bool),
    Word(bool),
    Space(bool),
    Start,
    End,
    WordBoundary(bool),
    Seq(Vec<RNode>),
    Alt(Vec<RNode>),
    Rep(Box<RNode>, usize, Option<usize>, bool),
    Group(usize, Box<RNode>),
    Lookahead(Box<RNode>, bool),
    Lookbehind(Box<RNode>, bool),
    Backref(usize),
    UnicodeProp(String, bool),
}

struct RParser { c: Vec<char>, p: usize, ngroups: usize, names: Vec<(String, usize)>, unicode: bool }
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
                    let mut lazy = false;
                    if self.peek() == Some('?') { self.p += 1; lazy = true; }
                    atom = RNode::Rep(Box::new(atom), min, max, lazy);
                }
            }
            items.push(atom);
        }
        match items.len() { 0 => RNode::Empty, 1 => items.pop().unwrap(), _ => RNode::Seq(items) }
    }
    fn parse_prop(&mut self) -> Option<(String, bool)> {
        // current char is 'p' or 'P' (after the backslash)
        let neg = self.next()? == 'P';
        if self.peek() != Some('{') { return None; }
        self.p += 1;
        let mut nm = String::new();
        while let Some(ch) = self.peek() {
            if ch == '}' { self.p += 1; break; }
            nm.push(ch); self.p += 1;
        }
        if nm.is_empty() { return None; }
        Some((nm, neg))
    }
    fn parse_atom(&mut self) -> RNode {
        match self.next() {
            Some('(') => {
                if self.peek() == Some('?') {
                    self.p += 1;
                    match self.peek() {
                        Some(':') => { self.p += 1; let inner = self.parse_alt(); if self.peek() == Some(')') { self.p += 1; } inner }
                        Some('=') => { self.p += 1; let inner = self.parse_alt(); if self.peek() == Some(')') { self.p += 1; } RNode::Lookahead(Box::new(inner), true) }
                        Some('!') => { self.p += 1; let inner = self.parse_alt(); if self.peek() == Some(')') { self.p += 1; } RNode::Lookahead(Box::new(inner), false) }
                        Some('<') => {
                            self.p += 1;
                            if self.peek() == Some('=') {
                                self.p += 1; let inner = self.parse_alt(); if self.peek() == Some(')') { self.p += 1; }
                                RNode::Lookbehind(Box::new(inner), true)
                            } else if self.peek() == Some('!') {
                                self.p += 1; let inner = self.parse_alt(); if self.peek() == Some(')') { self.p += 1; }
                                RNode::Lookbehind(Box::new(inner), false)
                            } else {
                                let mut nm = String::new();
                                while let Some(ch) = self.peek() { if ch == '>' { self.p += 1; break; } nm.push(ch); self.p += 1; }
                                self.ngroups += 1;
                                let idx = self.ngroups;
                                self.names.push((nm, idx));
                                let inner = self.parse_alt();
                                if self.peek() == Some(')') { self.p += 1; }
                                RNode::Group(idx, Box::new(inner))
                            }
                        }
                        _ => { let inner = self.parse_alt(); if self.peek() == Some(')') { self.p += 1; } inner }
                    }
                } else {
                    self.ngroups += 1;
                    let idx = self.ngroups;
                    let inner = self.parse_alt();
                    if self.peek() == Some(')') { self.p += 1; }
                    RNode::Group(idx, Box::new(inner))
                }
            }
            Some('[') => self.parse_class(),
            Some('.') => RNode::Any,
            Some('^') => RNode::Start,
            Some('$') => RNode::End,
            Some('\\') => match self.next() {
                // `\Q...\E`: everything between is a literal.
                Some('Q') => {
                    let mut lits: Vec<RNode> = Vec::new();
                    while let Some(ch) = self.peek() {
                        if ch == '\\' && self.c.get(self.p + 1) == Some(&'E') { self.p += 2; break; }
                        self.p += 1;
                        lits.push(RNode::Char(ch));
                    }
                    if lits.is_empty() { RNode::Empty } else if lits.len() == 1 { lits.pop().unwrap() } else { RNode::Seq(lits) }
                }
                Some('d') => RNode::Digit(true),
                Some('D') => RNode::Digit(false),
                Some('w') => RNode::Word(true),
                Some('W') => RNode::Word(false),
                Some('s') => RNode::Space(true),
                Some('S') => RNode::Space(false),
                Some('b') => RNode::WordBoundary(true),
                Some('B') => RNode::WordBoundary(false),
                Some(c) if c.is_ascii_digit() => RNode::Backref(c as usize - '0' as usize),
                Some('p') | Some('P') => {
                    self.p -= 1;
                    if self.unicode {
                        if let Some((nm, neg)) = self.parse_prop() { RNode::UnicodeProp(nm, neg) } else { RNode::Char('p') }
                    } else { self.p += 1; RNode::Char('p') }
                }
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
        let mut props: Vec<(String, bool)> = Vec::new();
        while let Some(c) = self.peek() {
            if c == ']' { self.p += 1; break; }
            self.p += 1;
            let lo = if c == '\\' {
                match self.next() {
                    Some('d') => { ranges.push(('0', '9')); continue; }
                    Some('D') => { ranges.push(('A', 'Z')); ranges.push(('a', 'z')); ranges.push(('_', '_')); continue; }
                    Some('w') => { ranges.push(('a', 'z')); ranges.push(('A', 'Z')); ranges.push(('0', '9')); ranges.push(('_', '_')); continue; }
                    Some('W') => { ranges.push((' ', '/')); ranges.push((':', '@')); continue; }
                    Some('s') => { ranges.push((' ', ' ')); ranges.push(('\t', '\t')); ranges.push(('\n', '\n')); ranges.push(('\r', '\r')); continue; }
                    Some('S') => { ranges.push(('!', '~')); continue; }
                    Some('p') | Some('P') => {
                        self.p -= 1;
                        if self.unicode {
                            if let Some((nm, n)) = self.parse_prop() { props.push((nm, n)); continue; }
                        }
                        self.p += 1;
                        'p'
                    }
                    Some('n') => '\n', Some('t') => '\t', Some('r') => '\r',
                    Some(x) => x, None => break,
                }
            } else if c == ']' { break; } else { c };
            if self.peek() == Some('-') && self.c.get(self.p + 1).copied() != Some(']') {
                self.p += 1;
                let hi = self.next().unwrap_or(lo);
                ranges.push((lo, hi));
            } else {
                ranges.push((lo, lo));
            }
        }
        RNode::Class(ranges, props, neg)
    }
}

#[derive(Clone)]
struct RxCompiled { root: RNode, flags: RxFlags, ngroups: usize, names: Vec<(String, usize)> }

fn parse_regex_full(pat: &str, mut flags: RxFlags) -> RxCompiled {
    // Leading inline flag group `(?i)`, `(?im)`, `(?s)`, `(?m)`, `(?-i)` etc.
    let mut pat_owned = pat.to_string();
    loop {
        let t = pat_owned.trim_start();
        if t.starts_with("(?") {
            if let Some(close) = t.find(')') {
                let inner: String = t[2..close].to_string();
                let all_flag = !inner.is_empty() && inner.chars().all(|c| matches!(c, 'i' | 'm' | 's' | 'u' | 'x' | '-'));
                if all_flag {
                    let mut neg = false;
                    for c in inner.chars() {
                        match c {
                            '-' => neg = true,
                            'i' => flags.case_insensitive = !neg,
                            'm' => flags.multi_line = !neg,
                            's' => flags.dot_all = !neg,
                            'u' => flags.unicode = !neg,
                            _ => {}
                        }
                    }
                    pat_owned = t[close + 1..].to_string();
                    continue;
                }
            }
        }
        break;
    }
    let mut p = RParser { c: pat_owned.chars().collect(), p: 0, ngroups: 0, names: Vec::new(), unicode: flags.unicode };
    let root = p.parse_alt();
    RxCompiled { root, flags, ngroups: p.ngroups, names: p.names }
}

fn parse_regex(pat: &str) -> RNode { parse_regex_full(pat, RxFlags::default()).root }

fn ch_eq(a: char, b: char, flags: &RxFlags) -> bool {
    if flags.case_insensitive { a.to_ascii_lowercase() == b.to_ascii_lowercase() } else { a == b }
}

fn atom_match(node: &RNode, c: char, flags: &RxFlags) -> bool {
    match node {
        RNode::Char(x) => ch_eq(*x, c, flags),
        RNode::Any => flags.dot_all || c != '\n',
        RNode::Digit(pos) => (if flags.unicode { c.is_ascii_digit() } else { c.is_ascii_digit() }) == *pos,
        RNode::Word(pos) => (if flags.unicode { c.is_alphanumeric() || c == '_' } else { c.is_ascii_alphanumeric() || c == '_' }) == *pos,
        RNode::Space(pos) => c.is_whitespace() == *pos,
        RNode::Class(ranges, props, neg) => {
            let cc = if flags.case_insensitive { c.to_ascii_lowercase() } else { c };
            let mut hit = false;
            for (lo, hi) in ranges {
                let (l, h) = if flags.case_insensitive { (lo.to_ascii_lowercase(), hi.to_ascii_lowercase()) } else { (*lo, *hi) };
                if cc >= l && cc <= h { hit = true; break; }
                if flags.case_insensitive && c >= *lo && c <= *hi { hit = true; break; }
            }
            if !hit {
                for (nm, pneg) in props {
                    if unicode_prop_match(nm, c, flags) != *pneg { hit = true; break; }
                }
            }
            hit != *neg
        }
        RNode::UnicodeProp(nm, neg) => unicode_prop_match(nm, c, flags) != *neg,
        _ => false,
    }
}

fn is_greek(c: char) -> bool { matches!(c as u32, 0x0370..=0x03FF | 0x1F00..=0x1FFF) }
fn is_latin(c: char) -> bool { matches!(c as u32, 0x0041..=0x005A | 0x0061..=0x007A | 0x00C0..=0x024F | 0x1E00..=0x1EFF) }
fn is_cyrillic(c: char) -> bool { matches!(c as u32, 0x0400..=0x052F) }
fn is_han(c: char) -> bool { matches!(c as u32, 0x4E00..=0x9FFF | 0x3400..=0x4DBF) }
fn is_hiragana(c: char) -> bool { matches!(c as u32, 0x3040..=0x309F) }
fn is_katakana(c: char) -> bool { matches!(c as u32, 0x30A0..=0x30FF) }
fn is_arabic(c: char) -> bool { matches!(c as u32, 0x0600..=0x06FF | 0x0750..=0x077F) }
fn is_hebrew(c: char) -> bool { matches!(c as u32, 0x0590..=0x05FF) }
fn is_devanagari(c: char) -> bool { matches!(c as u32, 0x0900..=0x097F) }
fn is_emoji(c: char) -> bool {
    matches!(c as u32, 0x1F300..=0x1FAFF | 0x2600..=0x27BF | 0x1F000..=0x1F0FF | 0x1F900..=0x1F9FF | 0x231A..=0x231B | 0x23E9..=0x23F3 | 0x25AA..=0x25FE | 0x2B00..=0x2BFF)
}

/// ECMAScript/Dart Unicode property escape matching for `\p{...}` / `\P{...}`.
fn unicode_prop_base(name: &str, c: char) -> bool {
    let (kind, val) = match name.split_once('=') {
        Some((k, v)) => (k, v),
        None => ("", name),
    };
    match kind {
        "Script" | "sc" | "Script_Extensions" | "scx" => match val {
            "Greek" | "Grek" => is_greek(c),
            "Latin" | "Latn" => is_latin(c),
            "Cyrillic" | "Cyrl" => is_cyrillic(c),
            "Han" | "Hani" => is_han(c),
            "Hiragana" | "Hira" => is_hiragana(c),
            "Katakana" | "Kana" => is_katakana(c),
            "Arabic" | "Arab" => is_arabic(c),
            "Hebrew" | "Hebr" => is_hebrew(c),
            "Devanagari" | "Deva" => is_devanagari(c),
            "Common" | "Zyyy" => !c.is_alphabetic(),
            "Inherited" | "Zinh" => false,
            _ => false,
        },
        _ => match name {
            "L" | "Letter" => c.is_alphabetic(),
            "Lu" | "Uppercase_Letter" => c.is_uppercase(),
            "Ll" | "Lowercase_Letter" => c.is_lowercase(),
            "Lt" | "Titlecase_Letter" => false,
            "Lm" | "Modifier_Letter" => c.is_alphabetic() && !c.is_uppercase() && !c.is_lowercase(),
            "Lo" | "Other_Letter" => c.is_alphabetic() && !c.is_uppercase() && !c.is_lowercase(),
            "LC" | "Cased_Letter" => c.is_uppercase() || c.is_lowercase(),
            "N" | "Number" => c.is_numeric(),
            "Nd" | "Decimal_Number" | "digit" => c.is_ascii_digit() || (c.is_numeric() && !c.is_alphabetic()),
            "Nl" | "Letter_Number" => c.is_numeric() && c.is_alphabetic(),
            "No" | "Other_Number" => c.is_numeric() && !c.is_ascii_digit(),
            "Alphabetic" | "Alpha" => c.is_alphabetic(),
            "White_Space" | "space" | "WSpace" => c.is_whitespace(),
            "Uppercase" | "Upper" => c.is_uppercase(),
            "Lowercase" | "Lower" => c.is_lowercase(),
            "Emoji" | "Emoji_Presentation" => is_emoji(c),
            "Any" => true,
            "ASCII" => c.is_ascii(),
            "Assigned" => c != '\u{FFFD}' && !c.is_control() || c == '\n' || c == '\r' || c == '\t',
            "P" | "Punctuation" | "punct" => c.is_ascii_punctuation() || matches!(c, '\u{2010}'..='\u{2027}'),
            "S" | "Symbol" => matches!(c, '$' | '+' | '<' | '=' | '>' | '^' | '`' | '|' | '~') || is_emoji(c),
            "Z" | "Separator" => c.is_whitespace() && c != '\n' && c != '\r' && c != '\t',
            "C" | "Other" => c.is_control(),
            "M" | "Mark" => matches!(c as u32, 0x0300..=0x036F | 0x1AB0..=0x1AFF | 0x20D0..=0x20FF),
            "XID_Start" | "ID_Start" | "XID_Continue" | "ID_Continue" => c.is_alphanumeric() || c == '_',
            "Default_Ignorable_Code_Point" | "Math" | "Dash" | "Hex_Digit" | "Quotation_Mark" => match name {
                "Dash" => c == '-' || matches!(c as u32, 0x2010..=0x2015),
                "Quotation_Mark" => c == '"' || c == '\'',
                "Hex_Digit" => c.is_ascii_hexdigit(),
                _ => false,
            },
            _ => false,
        },
    }
}

fn unicode_prop_match(name: &str, c: char, flags: &RxFlags) -> bool {
    if unicode_prop_base(name, c) { return true; }
    if flags.case_insensitive {
        for v in c.to_lowercase().chain(c.to_uppercase()) {
            if v != c && unicode_prop_base(name, v) { return true; }
        }
    }
    false
}

fn is_word(c: char) -> bool { c.is_ascii_alphanumeric() || c == '_' }

type Caps = Vec<Option<(usize, usize)>>;

fn eval_seq(nodes: &[RNode], i: usize, s: &[char], pos: usize, caps: &mut Caps, rx: &RxCompiled, cont: &mut dyn FnMut(usize, &mut Caps) -> bool) -> bool {
    if i >= nodes.len() { return cont(pos, caps); }
    let node = &nodes[i];
    let mut next = |p2: usize, c2: &mut Caps| eval_seq(nodes, i + 1, s, p2, c2, rx, cont);
    eval_node(node, s, pos, caps, rx, &mut next)
}

fn eval_node(node: &RNode, s: &[char], pos: usize, caps: &mut Caps, rx: &RxCompiled, cont: &mut dyn FnMut(usize, &mut Caps) -> bool) -> bool {
    match node {
        RNode::Empty => cont(pos, caps),
        RNode::Char(_) | RNode::Any | RNode::Class(..) | RNode::Digit(_) | RNode::Word(_) | RNode::Space(_) | RNode::UnicodeProp(..) => {
            if pos < s.len() && atom_match(node, s[pos], &rx.flags) { cont(pos + 1, caps) } else { false }
        }
        RNode::Start => {
            let ok = pos == 0 || (rx.flags.multi_line && s[pos - 1] == '\n');
            if ok { cont(pos, caps) } else { false }
        }
        RNode::End => {
            let ok = pos == s.len() || (rx.flags.multi_line && s[pos] == '\n');
            if ok { cont(pos, caps) } else { false }
        }
        RNode::WordBoundary(positive) => {
            let prev_word = pos > 0 && is_word(s[pos - 1]);
            let cur_word = pos < s.len() && is_word(s[pos]);
            let at_boundary = prev_word != cur_word;
            if at_boundary == *positive { cont(pos, caps) } else { false }
        }
        RNode::Seq(items) => eval_seq(items, 0, s, pos, caps, rx, cont),
        RNode::Alt(alts) => {
            for a in alts {
                if eval_node(a, s, pos, caps, rx, cont) { return true; }
            }
            false
        }
        RNode::Rep(inner, min, max, lazy) => eval_rep(inner, *min, *max, *lazy, 0, s, pos, caps, rx, cont),
        RNode::Group(idx, inner) => {
            let start = pos;
            let old = caps.get(*idx).cloned().flatten();
            let mut after = |p2: usize, c2: &mut Caps| {
                let prev = c2.get(*idx).cloned().flatten();
                if c2.len() <= *idx { c2.resize(*idx + 1, None); }
                c2[*idx] = Some((start, p2));
                if cont(p2, c2) { return true; }
                if c2.len() > *idx { c2[*idx] = prev; }
                false
            };
            if eval_node(inner, s, pos, caps, rx, &mut after) { return true; }
            if let Some(o) = old { if caps.len() > *idx { caps[*idx] = Some(o); } }
            false
        }
        RNode::Lookahead(inner, positive) => {
            let mut sub = caps.clone();
            let matched = eval_node(inner, s, pos, &mut sub, rx, &mut |_p, _c| true);
            if matched == *positive {
                if *positive {
                    let mut k = 0;
                    while k < sub.len() {
                        if sub[k].is_some() { if caps.len() <= k { caps.resize(k + 1, None); } caps[k] = sub[k]; }
                        k += 1;
                    }
                }
                cont(pos, caps)
            } else { false }
        }
        RNode::Lookbehind(inner, positive) => {
            let mut found: Option<Caps> = None;
            let mut sp = pos as i64;
            while sp >= 0 {
                let start = sp as usize;
                let mut sub = caps.clone();
                let mut ok = false;
                if eval_node(inner, s, start, &mut sub, rx, &mut |p2, _c| p2 == pos) { ok = true; }
                if ok { found = Some(sub); break; }
                sp -= 1;
            }
            if found.is_some() == *positive {
                if *positive { if let Some(sub) = found { let mut k = 0; while k < sub.len() { if sub[k].is_some() { if caps.len() <= k { caps.resize(k + 1, None); } caps[k] = sub[k]; } k += 1; } } }
                cont(pos, caps)
            } else { false }
        }
        RNode::Backref(idx) => {
            let Some(Some((a, b))) = caps.get(*idx).cloned() else { return cont(pos, caps); };
            let len = b - a;
            if pos + len > s.len() { return false; }
            for k in 0..len {
                if !ch_eq(s[a + k], s[pos + k], &rx.flags) { return false; }
            }
            cont(pos + len, caps)
        }
    }
}

fn eval_rep(inner: &RNode, min: usize, max: Option<usize>, lazy: bool, count: usize, s: &[char], pos: usize, caps: &mut Caps, rx: &RxCompiled, cont: &mut dyn FnMut(usize, &mut Caps) -> bool) -> bool {
    let can_more = max.map(|m| count < m).unwrap_or(true);
    if count < min {
        if !can_more { return false; }
        let saved = caps.clone();
        let mut after = |p2: usize, c2: &mut Caps| {
            if p2 == pos && count >= min { return cont(p2, c2); }
            eval_rep(inner, min, max, lazy, count + 1, s, p2, c2, rx, cont)
        };
        if eval_node(inner, s, pos, caps, rx, &mut after) { return true; }
        *caps = saved;
        return false;
    }
    if lazy {
        if cont(pos, caps) { return true; }
        if can_more {
            let saved = caps.clone();
            let mut after = |p2: usize, c2: &mut Caps| {
                if p2 == pos { return false; }
                eval_rep(inner, min, max, lazy, count + 1, s, p2, c2, rx, cont)
            };
            if eval_node(inner, s, pos, caps, rx, &mut after) { return true; }
            *caps = saved;
        }
        false
    } else {
        if can_more {
            let saved = caps.clone();
            let mut after = |p2: usize, c2: &mut Caps| {
                if p2 == pos { return false; }
                eval_rep(inner, min, max, lazy, count + 1, s, p2, c2, rx, cont)
            };
            if eval_node(inner, s, pos, caps, rx, &mut after) { return true; }
            *caps = saved;
        }
        cont(pos, caps)
    }
}

struct RxMatch { start: usize, end: usize, groups: Vec<Option<(usize, usize)>> }

fn rx_find_at(rx: &RxCompiled, s: &[char], from: usize) -> Option<RxMatch> {
    let mut start = from;
    while start <= s.len() {
        let mut caps: Caps = alloc::vec![None; rx.ngroups + 1];
        let mut end_pos: Option<usize> = None;
        let mut matched = false;
        {
            let mut cont = |p: usize, _c: &mut Caps| { end_pos = Some(p); true };
            matched = eval_node(&rx.root, s, start, &mut caps, rx, &mut cont);
        }
        if matched {
            let end = end_pos.unwrap_or(start);
            if caps.is_empty() { caps.push(None); }
            caps[0] = Some((start, end));
            return Some(RxMatch { start, end, groups: caps });
        }
        start += 1;
    }
    None
}

fn rx_find_all_full(rx: &RxCompiled, text: &str) -> Vec<RxMatch> {
    let s: Vec<char> = text.chars().collect();
    let mut out: Vec<RxMatch> = Vec::new();
    let mut from = 0usize;
    while from <= s.len() {
        match rx_find_at(rx, &s, from) {
            Some(m) => {
                let next = if m.end > m.start { m.end } else { m.start + 1 };
                out.push(m);
                from = next;
                if out.len() > 100000 { break; }
            }
            None => break,
        }
    }
    out
}

fn rx_match_obj(rx: &RxCompiled, text: &str, m: &RxMatch) -> SVal {
    let chars: Vec<char> = text.chars().collect();
    let mut items: Vec<SVal> = Vec::new();
    let n = chars.len();
    for gi in 0..=rx.ngroups {
        let v = match m.groups.get(gi).cloned().flatten() {
            Some((a, b)) => SVal::Str(chars[a.min(n)..b.min(n)].iter().collect()),
            None => SVal::Unit,
        };
        items.push(v);
    }
    items.push(SVal::Int(m.start as i64));
    items.push(SVal::Int(m.end as i64));
    items.push(SVal::Int(rx.ngroups as i64));
    let mut named: Vec<(SVal, SVal)> = Vec::new();
    for (nm, idx) in &rx.names { named.push((SVal::Str(nm.clone()), SVal::Int(*idx as i64))); }
    items.push(SVal::Dict(named));
    SVal::List(items)
}

fn rx_of_val(v: &SVal) -> (String, RxFlags) {
    // RegExp object is a list `[pattern, caseSensitive, multiLine, dotAll]` (or a plain string).
    match v {
        SVal::Str(s) => (s.clone(), RxFlags { case_insensitive: false, multi_line: false, dot_all: false, unicode: false }),
        SVal::List(xs) => {
            let pat = match xs.first() { Some(SVal::Str(s)) => s.clone(), _ => String::new() };
            let get = |i: usize, d: i64| -> i64 { xs.get(i).and_then(|v| v.as_int().ok()).unwrap_or(d) };
            let cs = get(1, 1) != 0;
            let ml = get(2, 0) != 0;
            let da = get(3, 0) != 0;
            let un = get(4, 0) != 0;
            (pat, RxFlags { case_insensitive: !cs, multi_line: ml, dot_all: da, unicode: un })
        }
        _ => (String::new(), RxFlags::default()),
    }
}

/// Kotlin `Regex.matches(text)`: the whole text must match the pattern (anchored both ends).
pub fn regex_matches_v(re: &SVal, text: &str) -> bool {
    let (pat, flags) = rx_of_val(re);
    let rx = parse_regex_full(&pat, flags);
    let s: Vec<char> = text.chars().collect();
    match rx_find_at(&rx, &s, 0) {
        Some(m) => m.start == 0 && m.end == s.len(),
        None => false,
    }
}

pub fn regex_has_match_v(re: &SVal, text: &str) -> bool {
    let (pat, flags) = rx_of_val(re);
    let rx = parse_regex_full(&pat, flags);
    let s: Vec<char> = text.chars().collect();
    rx_find_at(&rx, &s, 0).is_some()
}

pub fn regex_first_match_v(re: &SVal, text: &str) -> SVal {
    let (pat, flags) = rx_of_val(re);
    let rx = parse_regex_full(&pat, flags);
    let s: Vec<char> = text.chars().collect();
    match rx_find_at(&rx, &s, 0) {
        Some(m) => rx_match_obj(&rx, text, &m),
        None => SVal::Unit,
    }
}

pub fn regex_all_matches_v(re: &SVal, text: &str) -> SVal {
    let (pat, flags) = rx_of_val(re);
    let rx = parse_regex_full(&pat, flags);
    let ms = rx_find_all_full(&rx, text);
    SVal::List(ms.iter().map(|m| rx_match_obj(&rx, text, m)).collect())
}

pub fn regex_string_match_v(re: &SVal, text: &str) -> SVal {
    let (pat, flags) = rx_of_val(re);
    let rx = parse_regex_full(&pat, flags);
    let s: Vec<char> = text.chars().collect();
    match rx_find_at(&rx, &s, 0) {
        Some(m) => SVal::Str(s[m.start..m.end].iter().collect()),
        None => SVal::Unit,
    }
}

pub fn regex_match_as_prefix_v(re: &SVal, text: &str, start: usize) -> SVal {
    let (pat, flags) = rx_of_val(re);
    let rx = parse_regex_full(&pat, flags);
    let s: Vec<char> = text.chars().collect();
    if start > s.len() { return SVal::Unit; }
    let mut caps: Caps = alloc::vec![None; rx.ngroups + 1];
    let mut end_pos: Option<usize> = None;
    let mut matched = false;
    {
        let mut cont = |p: usize, _c: &mut Caps| { end_pos = Some(p); true };
        matched = eval_node(&rx.root, &s, start, &mut caps, &rx, &mut cont);
    }
    if matched {
        let end = end_pos.unwrap_or(start);
        if caps.is_empty() { caps.push(None); }
        caps[0] = Some((start, end));
        let m = RxMatch { start, end, groups: caps };
        rx_match_obj(&rx, text, &m)
    } else { SVal::Unit }
}

pub fn regex_split_v(re: &SVal, text: &str) -> SVal {
    let (pat, flags) = rx_of_val(re);
    let rx = parse_regex_full(&pat, flags);
    let s: Vec<char> = text.chars().collect();
    let ms = rx_find_all_full(&rx, text);
    let mut out: Vec<SVal> = Vec::new();
    let mut last = 0usize;
    for m in &ms {
        if m.start == m.end { continue; }
        out.push(SVal::Str(s[last..m.start].iter().collect()));
        last = m.end;
    }
    out.push(SVal::Str(s[last..].iter().collect()));
    SVal::List(out)
}

/// Replace all/only-first regex matches with a literal replacement string.
pub fn regex_replace_v(re: &SVal, text: &str, repl: &str, all: bool) -> String {
    let (pat, flags) = rx_of_val(re);
    let rx = parse_regex_full(&pat, flags);
    let s: Vec<char> = text.chars().collect();
    let ms = rx_find_all_full(&rx, text);
    let mut out = String::new();
    let mut last = 0usize;
    for m in &ms {
        out.extend(s[last..m.start].iter());
        // Expand `$0`..`$9` / `$nn` group references in the replacement (Kotlin/Java style).
        let rc: Vec<char> = repl.chars().collect();
        let mut i = 0usize;
        while i < rc.len() {
            if rc[i] == '$' && i + 1 < rc.len() {
                if rc[i + 1] == '$' { out.push('$'); i += 2; continue; }
                if rc[i + 1].is_ascii_digit() {
                    let mut gi = (rc[i + 1] as u8 - b'0') as usize;
                    let mut j = i + 2;
                    while j < rc.len() && rc[j].is_ascii_digit() {
                        let cand = gi * 10 + (rc[j] as u8 - b'0') as usize;
                        if cand < m.groups.len() { gi = cand; j += 1; } else { break; }
                    }
                    if let Some(Some((a, b))) = m.groups.get(gi).cloned() {
                        let n = s.len();
                        out.extend(s[a.min(n)..b.min(n)].iter());
                    }
                    i = j;
                    continue;
                }
            }
            out.push(rc[i]);
            i += 1;
        }
        last = m.end;
        if !all { break; }
    }
    if last <= s.len() { out.extend(s[last..].iter()); }
    out
}

pub fn regex_match_field(m: &SVal, code: i64) -> SVal {
    if let SVal::List(xs) = m {
        if xs.len() < 5 { return SVal::Int(0); }
        match code {
            0 => xs.get(xs.len() - 4).cloned().unwrap_or(SVal::Int(0)),
            1 => xs.get(xs.len() - 3).cloned().unwrap_or(SVal::Int(0)),
            _ => xs.get(xs.len() - 2).cloned().unwrap_or(SVal::Int(0)),
        }
    } else { SVal::Int(0) }
}

pub fn regex_match_group(m: &SVal, idx: i64) -> SVal {
    if let SVal::List(xs) = m {
        if idx < 0 { return SVal::Unit; }
        if let Some(v) = xs.get(idx as usize) { return v.clone(); }
    }
    SVal::Unit
}

pub fn regex_match_named(m: &SVal, name: &str) -> SVal {
    if let SVal::List(xs) = m {
        if let Some(SVal::Dict(kv)) = xs.last() {
            for (k, v) in kv {
                if let (SVal::Str(kn), SVal::Int(idx)) = (k, v) {
                    if kn == name {
                        return xs.get(*idx as usize).cloned().unwrap_or(SVal::Int(0));
                    }
                }
            }
        }
    }
    SVal::Int(0)
}

pub fn regex_find_all(pat: &str, text: &str) -> Vec<(usize, usize)> {
    let rx = parse_regex_full(pat, RxFlags::default());
    rx_find_all_full(&rx, text).iter().map(|m| (m.start, m.end)).collect()
}

pub fn regex_has_match(pat: &str, text: &str) -> bool {
    let rx = parse_regex_full(pat, RxFlags::default());
    let s: Vec<char> = text.chars().collect();
    rx_find_at(&rx, &s, 0).is_some()
}

pub fn regex_first_match(pat: &str, text: &str) -> Option<String> {
    let rx = parse_regex_full(pat, RxFlags::default());
    let s: Vec<char> = text.chars().collect();
    rx_find_at(&rx, &s, 0).map(|m| s[m.start..m.end].iter().collect())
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

/// Dart `num.toStringAsPrecision(precision)`: `precision` significant digits, using scientific
/// notation when the decimal exponent is < -4 or >= precision.
pub fn to_precision(v: &SVal, digits: i64) -> String {
    let p = digits.clamp(1, 21) as usize;
    let f = match v { SVal::Float(x) => *x, SVal::Int(i) => *i as f64, SVal::Bool(b) => if *b { 1.0 } else { 0.0 }, _ => 0.0 };
    if f == 0.0 {
        // 0.00... (p significant digits: "0" then p-1 fraction zeros)
        if p == 1 { return String::from("0"); }
        let mut s = String::from("0.");
        for _ in 1..p { s.push('0'); }
        return s;
    }
    let neg = f < 0.0;
    let af = if neg { -f } else { f };
    // exponent = floor(log10(af))
    let mut exp = libm::floor(libm::log10(af)) as i32;
    // Round to p significant digits: scaled = round(af * 10^(p-1-exp)), half away from zero.
    let scale_exp = (p as i32) - 1 - exp;
    let mut scaled = if scale_exp >= 0 {
        let mut pow10 = 1.0f64;
        for _ in 0..scale_exp { pow10 *= 10.0; }
        libm::floor(af * pow10 + 0.5)
    } else {
        let mut pow10 = 1.0f64;
        for _ in 0..(-scale_exp) { pow10 *= 10.0; }
        libm::floor(af / pow10 + 0.5)
    };
    // carry: if scaled reached 10^p, increment exponent and rescale
    let mut limit = 1.0f64;
    for _ in 0..p { limit *= 10.0; }
    if scaled >= limit {
        scaled /= 10.0;
        scaled = libm::floor(scaled + 0.5);
        exp += 1;
    }
    let mut ds = format!("{:.0}", scaled);
    while ds.len() < p { ds.insert(0, '0'); }
    if ds.len() > p { ds.truncate(p); }
    let mut out = String::new();
    if neg { out.push('-'); }
    if exp < -4 || exp >= p as i32 {
        // scientific: d.ddde±e
        out.push_str(&ds[..1]);
        if p > 1 { out.push('.'); out.push_str(&ds[1..]); }
        out.push('e');
        out.push(if exp >= 0 { '+' } else { '-' });
        out.push_str(&format!("{}", exp.abs()));
    } else if exp >= 0 {
        let int_len = (exp + 1) as usize;
        if ds.len() <= int_len {
            out.push_str(&ds);
            for _ in ds.len()..int_len { out.push('0'); }
        } else {
            out.push_str(&ds[..int_len]);
            out.push('.');
            out.push_str(&ds[int_len..]);
        }
    } else {
        out.push_str("0.");
        for _ in 0..(-exp - 1) { out.push('0'); }
        out.push_str(&ds);
    }
    out
}

/// Dart `num.toStringAsExponential([fractionDigits])`.
pub fn to_exponential(v: &SVal, digits: Option<i64>) -> String {
    let f = match v { SVal::Float(x) => *x, SVal::Int(i) => *i as f64, SVal::Bool(b) => if *b { 1.0 } else { 0.0 }, _ => 0.0 };
    if f == 0.0 {
        let d = match digits { Some(n) => n.clamp(0, 20) as usize, None => 0 };
        let mut s = String::from("0");
        if d > 0 { s.push('.'); for _ in 0..d { s.push('0'); } }
        s.push_str("e+0");
        return s;
    }
    let neg = f < 0.0;
    let af = if neg { -f } else { f };
    let exp = libm::floor(libm::log10(af)) as i32;
    let p = match digits { Some(d) => (d.clamp(0, 20) as usize) + 1, None => 17 };
    let scale_exp = (p as i32) - 1 - exp;
    let mut scaled = if scale_exp >= 0 {
        let mut pow10 = 1.0f64;
        for _ in 0..scale_exp { pow10 *= 10.0; }
        libm::floor(af * pow10 + 0.5)
    } else {
        let mut pow10 = 1.0f64;
        for _ in 0..(-scale_exp) { pow10 *= 10.0; }
        libm::floor(af / pow10 + 0.5)
    };
    let mut limit = 1.0f64;
    for _ in 0..p { limit *= 10.0; }
    let mut e = exp;
    if scaled >= limit { scaled /= 10.0; scaled = libm::floor(scaled + 0.5); e += 1; }
    let mut ds = format!("{:.0}", scaled);
    while ds.len() < p { ds.insert(0, '0'); }
    if ds.len() > p { ds.truncate(p); }
    if digits.is_none() {
        while ds.len() > 1 && ds.ends_with('0') { ds.pop(); }
    }
    let mut out = String::new();
    if neg { out.push('-'); }
    out.push_str(&ds[..1]);
    if ds.len() > 1 { out.push('.'); out.push_str(&ds[1..]); }
    out.push('e');
    out.push(if e >= 0 { '+' } else { '-' });
    out.push_str(&format!("{}", e.abs()));
    out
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
    pub fn env_vars() -> Vec<(String, String)> {
        let mut v: Vec<(String, String)> = std::env::vars().collect();
        v.sort();
        v
    }
    /// A live spawned child process with piped stdin/stdout/stderr (Dart `Process.start`).
    pub struct LiveProc {
        pub child: std::process::Child,
        pub stdin: Option<std::process::ChildStdin>,
    }
    /// Spawn a child process with piped stdio. Returns (proc, pid) or an error string.
    pub fn process_spawn(exe: &str, args: &[String]) -> Result<(LiveProc, i64), String> {
        let mut cmd = std::process::Command::new(exe);
        cmd.args(args);
        cmd.stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped());
        match cmd.spawn() {
            Ok(mut child) => {
                let pid = child.id() as i64;
                let stdin = child.stdin.take();
                Ok((LiveProc { child, stdin }, pid))
            }
            Err(e) => Err(alloc::format!("{}", e)),
        }
    }
    impl LiveProc {
        pub fn write_stdin(&mut self, data: &[u8]) {
            if let Some(si) = self.stdin.as_mut() {
                use std::io::Write;
                let _ = si.write_all(data);
                let _ = si.flush();
            }
        }
        pub fn close_stdin(&mut self) { self.stdin = None; }
        /// Wait for exit and collect stdout/stderr. Returns (exitCode, stdout, stderr, pid).
        pub fn wait_output(&mut self) -> (i64, String, String, i64) {
            self.stdin = None;
            let pid = self.child.id() as i64;
            // `Child::wait_with_output` consumes the child; take stdout/stderr and wait manually.
            let mut out = std::string::String::new();
            let mut err = std::string::String::new();
            if let Some(mut so) = self.child.stdout.take() {
                use std::io::Read;
                let mut buf = alloc::vec::Vec::new();
                let _ = so.read_to_end(&mut buf);
                out = String::from_utf8_lossy(&buf).into_owned();
            }
            if let Some(mut se) = self.child.stderr.take() {
                use std::io::Read;
                let mut buf = alloc::vec::Vec::new();
                let _ = se.read_to_end(&mut buf);
                err = String::from_utf8_lossy(&buf).into_owned();
            }
            match self.child.wait() {
                Ok(st) => {
                    let code = match st.code() { Some(c) => c as i64, None => {
                        // terminated by a signal: Dart reports the negative signal number
                        #[cfg(unix)] { use std::os::unix::process::ExitStatusExt; st.signal().map(|s| -(s as i64)).unwrap_or(-1) }
                        #[cfg(not(unix))] { -1 }
                    } };
                    (code, out, err, pid)
                }
                Err(e) => (127, out, alloc::format!("{}", e), pid),
            }
        }
        pub fn kill(&mut self) -> bool {
            // SIGKILL is a hard kill; Dart's `Process.kill()` defaults to SIGTERM. Use libc kill()
            // for SIGTERM so the child's exit code matches Dart (`-15`).
            #[cfg(unix)]
            {
                extern "C" { fn kill(pid: i32, sig: i32) -> i32; }
                let pid = self.child.id() as i32;
                let rc = unsafe { kill(pid, 15) };
                if rc == 0 { return true; }
            }
            self.child.kill().is_ok()
        }
    }
    /// Run a subprocess synchronously (Dart `Process.runSync`). Returns (exitCode, stdout, stderr, pid).
    pub fn process_run_sync(exe: &str, args: &[String]) -> (i64, String, String, i64) {
        let mut cmd = std::process::Command::new(exe);
        cmd.args(args);
        cmd.stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped());
        match cmd.spawn() {
            Ok(child) => {
                let pid = child.id() as i64;
                match child.wait_with_output() {
                    Ok(o) => {
                        let code = o.status.code().map(|c| c as i64).unwrap_or(-1);
                        (code, String::from_utf8_lossy(&o.stdout).into_owned(), String::from_utf8_lossy(&o.stderr).into_owned(), pid)
                    }
                    Err(e) => (127, String::new(), alloc::format!("{}", e), pid),
                }
            }
            Err(e) => (127, String::new(), alloc::format!("{}", e), 0),
        }
    }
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
    pub fn env_vars() -> Vec<(String, String)> { Vec::new() }
    pub fn process_run_sync(_exe: &str, _args: &[String]) -> (i64, String, String, i64) { (-1, String::new(), String::new(), 0) }
    pub struct LiveProc;
    impl LiveProc {
        pub fn write_stdin(&mut self, _data: &[u8]) {}
        pub fn close_stdin(&mut self) {}
        pub fn wait_output(&mut self) -> (i64, String, String, i64) { (-1, String::new(), String::new(), 0) }
        pub fn kill(&mut self) -> bool { false }
    }
    pub fn process_spawn(_exe: &str, _args: &[String]) -> Result<(LiveProc, i64), String> { Err(String::from("unavailable")) }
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
pub fn env_vars() -> Vec<(String, String)> { io_impl::env_vars() }
pub fn process_run_sync(exe: &str, args: &[String]) -> (i64, String, String, i64) { io_impl::process_run_sync(exe, args) }
pub use io_impl::LiveProc;
pub fn process_spawn(exe: &str, args: &[String]) -> Result<(LiveProc, i64), String> { io_impl::process_spawn(exe, args) }
