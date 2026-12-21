//! Minimal arbitrary-precision signed integers for Dart `BigInt` (interpreter side).
//! Representation: sign + little-endian base-1e9 limbs. Pure `alloc`, no external crates.
use alloc::string::String;
use alloc::vec::Vec;
use alloc::format;
use alloc::string::ToString;

const BASE: u64 = 1_000_000_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BigInt {
    pub neg: bool,
    pub limbs: Vec<u32>, // little-endian base 1e9; empty == 0
}

impl BigInt {
    pub fn zero() -> Self { BigInt { neg: false, limbs: Vec::new() } }
    pub fn is_zero(&self) -> bool { self.limbs.is_empty() }
    fn norm(&mut self) {
        while self.limbs.last() == Some(&0) { self.limbs.pop(); }
        if self.limbs.is_empty() { self.neg = false; }
    }
    pub fn from_i64(mut v: i64) -> Self {
        let neg = v < 0;
        let mut u = if neg { (v as i128).unsigned_abs() as u128 } else { v as u128 };
        let mut limbs = Vec::new();
        while u > 0 { limbs.push((u % BASE as u128) as u32); u /= BASE as u128; }
        let mut b = BigInt { neg, limbs };
        b.norm();
        let _ = &mut v;
        b
    }
    pub fn from_str_radix(s: &str, radix: u32) -> Option<Self> {
        let s = s.trim();
        if s.is_empty() { return None; }
        let (neg, body) = if let Some(r) = s.strip_prefix('-') { (true, r) } else if let Some(r) = s.strip_prefix('+') { (false, r) } else { (false, s) };
        if body.is_empty() || !(2..=36).contains(&radix) { return None; }
        let mut acc = BigInt::zero();
        let rad = BigInt::from_i64(radix as i64);
        for ch in body.chars() {
            let d = ch.to_digit(radix)?;
            acc = BigInt::mul(&acc, &rad);
            acc = BigInt::add(&acc, &BigInt::from_i64(d as i64));
        }
        acc.neg = neg && !acc.is_zero();
        Some(acc)
    }
    pub fn abs(&self) -> Self { let mut c = self.clone(); c.neg = false; c }
    pub fn neg(&self) -> Self { let mut c = self.clone(); if !c.is_zero() { c.neg = !c.neg; } c }
    pub fn cmp_abs(a: &BigInt, b: &BigInt) -> core::cmp::Ordering {
        use core::cmp::Ordering;
        if a.limbs.len() != b.limbs.len() { return a.limbs.len().cmp(&b.limbs.len()); }
        for i in (0..a.limbs.len()).rev() {
            match a.limbs[i].cmp(&b.limbs[i]) { Ordering::Equal => {}, o => return o }
        }
        Ordering::Equal
    }
    pub fn cmp(a: &BigInt, b: &BigInt) -> core::cmp::Ordering {
        use core::cmp::Ordering;
        match (a.neg, b.neg) {
            (false, true) => Ordering::Greater,
            (true, false) => Ordering::Less,
            (false, false) => BigInt::cmp_abs(a, b),
            (true, true) => BigInt::cmp_abs(b, a),
        }
    }
    fn add_abs(a: &BigInt, b: &BigInt) -> Vec<u32> {
        let n = a.limbs.len().max(b.limbs.len());
        let mut out = Vec::with_capacity(n + 1);
        let mut carry = 0u64;
        for i in 0..n {
            let x = *a.limbs.get(i).unwrap_or(&0) as u64;
            let y = *b.limbs.get(i).unwrap_or(&0) as u64;
            let s = x + y + carry;
            out.push((s % BASE) as u32);
            carry = s / BASE;
        }
        if carry > 0 { out.push(carry as u32); }
        out
    }
    // assumes a >= b
    fn sub_abs(a: &BigInt, b: &BigInt) -> Vec<u32> {
        let mut out = Vec::with_capacity(a.limbs.len());
        let mut borrow = 0i64;
        for i in 0..a.limbs.len() {
            let x = a.limbs[i] as i64;
            let y = *b.limbs.get(i).unwrap_or(&0) as i64;
            let mut d = x - y - borrow;
            if d < 0 { d += BASE as i64; borrow = 1; } else { borrow = 0; }
            out.push(d as u32);
        }
        out
    }
    pub fn add(a: &BigInt, b: &BigInt) -> BigInt {
        if a.neg == b.neg {
            let limbs = BigInt::add_abs(a, b);
            let mut r = BigInt { neg: a.neg, limbs };
            r.norm(); r
        } else {
            match BigInt::cmp_abs(a, b) {
                core::cmp::Ordering::Equal => BigInt::zero(),
                core::cmp::Ordering::Greater => {
                    let limbs = BigInt::sub_abs(a, b);
                    let mut r = BigInt { neg: a.neg, limbs }; r.norm(); r
                }
                core::cmp::Ordering::Less => {
                    let limbs = BigInt::sub_abs(b, a);
                    let mut r = BigInt { neg: b.neg, limbs }; r.norm(); r
                }
            }
        }
    }
    pub fn sub(a: &BigInt, b: &BigInt) -> BigInt { BigInt::add(a, &b.neg()) }
    pub fn mul(a: &BigInt, b: &BigInt) -> BigInt {
        if a.is_zero() || b.is_zero() { return BigInt::zero(); }
        let mut out = alloc::vec![0u64; a.limbs.len() + b.limbs.len()];
        for (i, &x) in a.limbs.iter().enumerate() {
            let mut carry = 0u64;
            for (j, &y) in b.limbs.iter().enumerate() {
                let cur = out[i + j] + (x as u64) * (y as u64) + carry;
                out[i + j] = cur % BASE;
                carry = cur / BASE;
            }
            let mut k = i + b.limbs.len();
            while carry > 0 {
                let cur = out[k] + carry;
                out[k] = cur % BASE;
                carry = cur / BASE;
                k += 1;
            }
        }
        let mut limbs: Vec<u32> = out.into_iter().map(|v| v as u32).collect();
        while limbs.last() == Some(&0) { limbs.pop(); }
        let mut r = BigInt { neg: a.neg != b.neg, limbs };
        r.norm(); r
    }
    /// Small-dividend helper: multiply positive limb vector by a small factor.
    fn mul_small(limbs: &[u32], m: u64) -> Vec<u32> {
        let mut out = Vec::with_capacity(limbs.len() + 1);
        let mut carry = 0u64;
        for &l in limbs {
            let cur = (l as u64) * m + carry;
            out.push((cur % BASE) as u32);
            carry = cur / BASE;
        }
        if carry > 0 { out.push(carry as u32); }
        out
    }
    fn trim(mut v: Vec<u32>) -> Vec<u32> { while v.last() == Some(&0) { v.pop(); } v }
    fn cmp_limbs(a: &[u32], b: &[u32]) -> core::cmp::Ordering {
        use core::cmp::Ordering;
        if a.len() != b.len() { return a.len().cmp(&b.len()); }
        for i in (0..a.len()).rev() { match a[i].cmp(&b[i]) { Ordering::Equal => {}, o => return o } }
        Ordering::Equal
    }
    fn sub_limbs(a: &[u32], b: &[u32]) -> Vec<u32> {
        let mut out = Vec::with_capacity(a.len());
        let mut borrow = 0i64;
        for i in 0..a.len() {
            let x = a[i] as i64;
            let y = *b.get(i).unwrap_or(&0) as i64;
            let mut d = x - y - borrow;
            if d < 0 { d += BASE as i64; borrow = 1; } else { borrow = 0; }
            out.push(d as u32);
        }
        BigInt::trim(out)
    }
    /// Truncating division (Dart `~/` and `%` sign rules: remainder has the dividend's sign).
    pub fn div_rem(a: &BigInt, b: &BigInt) -> Option<(BigInt, BigInt)> {
        if b.is_zero() { return None; }
        let babs = b.abs();
        let aabs = a.abs();
        if BigInt::cmp_abs(a, &b.abs()) == core::cmp::Ordering::Less {
            return Some((BigInt::zero(), a.clone()));
        }
        // Schoolbook long division in base 1e9 using per-digit binary search on the multiplier.
        let mut q: Vec<u32> = alloc::vec![0u32; aabs.limbs.len()];
        let mut rem: Vec<u32> = Vec::new();
        for i in (0..aabs.limbs.len()).rev() {
            // rem = rem * BASE + digit
            if !rem.is_empty() {
                rem.insert(0, aabs.limbs[i]);
            } else if aabs.limbs[i] != 0 {
                rem.push(aabs.limbs[i]);
            }
            rem = BigInt::trim(rem);
            if BigInt::cmp_limbs(&rem, &babs.limbs) == core::cmp::Ordering::Less {
                q[i] = 0;
                continue;
            }
            let mut lo = 1u64;
            let mut hi = BASE - 1;
            let mut best = 0u64;
            while lo <= hi {
                let mid = lo + (hi - lo) / 2;
                let prod = BigInt::mul_small(&babs.limbs, mid);
                match BigInt::cmp_limbs(&prod, &rem) {
                    core::cmp::Ordering::Greater => { hi = mid - 1; }
                    _ => { best = mid; lo = mid + 1; }
                }
            }
            q[i] = best as u32;
            let prod = BigInt::mul_small(&babs.limbs, best);
            rem = BigInt::sub_limbs(&rem, &prod);
        }
        let mut qbig = BigInt { neg: a.neg != b.neg, limbs: q };
        qbig.norm();
        let mut rbig = BigInt { neg: a.neg && !rem.is_empty(), limbs: rem };
        rbig.norm();
        Some((qbig, rbig))
    }
    /// Floored modulo (Dart `%` on BigInt): result has the divisor's sign.
    pub fn modulo(a: &BigInt, b: &BigInt) -> Option<BigInt> {
        let (_, r) = BigInt::div_rem(a, b)?;
        if r.is_zero() || r.neg == b.neg { return Some(r); }
        Some(BigInt::add(&r, b))
    }
    pub fn pow(&self, exp: u32) -> BigInt {
        let mut result = BigInt::from_i64(1);
        let mut base = self.clone();
        let mut e = exp;
        while e > 0 {
            if e & 1 == 1 { result = BigInt::mul(&result, &base); }
            e >>= 1;
            if e > 0 { base = BigInt::mul(&base, &base); }
        }
        result
    }
    pub fn gcd(a: &BigInt, b: &BigInt) -> BigInt {
        let mut x = a.abs();
        let mut y = b.abs();
        while !y.is_zero() {
            let (_, r) = BigInt::div_rem(&x, &y).unwrap_or((BigInt::zero(), BigInt::zero()));
            x = y; y = r;
        }
        x
    }
    /// Exact bit length (number of bits in |self|).
    pub fn bit_len(&self) -> i64 {
        let n = self.abs();
        if n.is_zero() { return 0; }
        // bit length = floor(log2 n) + 1: largest k with 2^k <= n, plus one.
        let mut lo = 0i64;
        let mut hi = (n.limbs.len() as i64) * 30 + 30;
        while lo < hi {
            let mid = (lo + hi + 1) / 2;
            let p = BigInt::from_i64(2).pow(mid as u32);
            if BigInt::cmp(&p, &n) != core::cmp::Ordering::Greater { lo = mid; } else { hi = mid - 1; }
        }
        lo + 1
    }
    /// Saturating conversion to i64 (Dart `BigInt.toInt()` semantics: clamps on overflow).
    pub fn to_i64(&self) -> i64 {
        let max = BigInt::from_i64(i64::MAX);
        let min_abs = BigInt::add(&BigInt::from_i64(i64::MAX), &BigInt::from_i64(1));
        if self.neg {
            match BigInt::cmp(&self.abs(), &min_abs) {
                core::cmp::Ordering::Greater => return i64::MIN,
                core::cmp::Ordering::Equal => return i64::MIN,
                core::cmp::Ordering::Less => {}
            }
        } else if BigInt::cmp(self, &max) == core::cmp::Ordering::Greater {
            return i64::MAX;
        }
        let mut acc: i64 = 0;
        for &l in self.limbs.iter().rev() { acc = acc.wrapping_mul(1_000_000_000).wrapping_add(l as i64); }
        if self.neg { -acc } else { acc }
    }
    pub fn to_f64(&self) -> f64 {
        let mut acc = 0.0f64;
        for &l in self.limbs.iter().rev() { acc = acc * 1e9 + l as f64; }
        if self.neg { -acc } else { acc }
    }
    pub fn to_decimal(&self) -> String {
        if self.limbs.is_empty() { return String::from("0"); }
        let mut out = String::new();
        if self.neg { out.push('-'); }
        out.push_str(&format!("{}", self.limbs.last().unwrap()));
        for l in self.limbs.iter().rev().skip(1) { out.push_str(&format!("{:09}", l)); }
        out
    }
    pub fn to_radix(&self, radix: u32) -> String {
        if !(2..=36).contains(&radix) { return String::from("0"); }
        if self.is_zero() { return String::from("0"); }
        let mut n = self.abs();
        let rad = BigInt::from_i64(radix as i64);
        let mut digits: Vec<char> = Vec::new();
        while !n.is_zero() {
            let (q, r) = BigInt::div_rem(&n, &rad).unwrap_or((BigInt::zero(), BigInt::zero()));
            let d = r.limbs.first().copied().unwrap_or(0) as u32;
            digits.push(core::char::from_digit(d, radix).unwrap_or('0'));
            n = q;
        }
        if self.neg { digits.push('-'); }
        digits.iter().rev().collect()
    }
    pub fn sign(&self) -> i64 { if self.is_zero() { 0 } else if self.neg { -1 } else { 1 } }
    pub fn parse(s: &str, radix: u32) -> Option<BigInt> { BigInt::from_str_radix(s, radix) }
    pub fn to_string(&self) -> String { self.to_decimal() }
    pub fn from_i64_public(v: i64) -> Self { BigInt::from_i64(v) }
    pub fn from_f64(v: f64) -> Self {
        if v.is_nan() || v.is_infinite() { return BigInt::zero(); }
        let t = v.trunc();
        if t >= -(i64::MAX as f64) && t <= i64::MAX as f64 { return BigInt::from_i64(t as i64); }
        // Large float: format as integer string then parse.
        let s = format!("{:.0}", t);
        BigInt::from_str_radix(&s, 10).unwrap_or(BigInt::zero())
    }
}

impl core::fmt::Display for BigInt {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result { f.write_str(&self.to_decimal()) }
}
