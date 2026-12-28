//! Reference interpreter for MIR — validates that lowering preserves semantics.
//!
//! One flat byte address space (`mem`) models raw memory: `Alloc` returns an offset, and
//! `Gep`/`Load`/`Store` address into it. Strings, lists and dicts are side tables keyed by a
//! handle integer (they are opaque words in the runtime ABI).

use crate::ir::*;
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

pub struct Interp {
    pub mem: Vec<u8>,
    pub out: Vec<String>,
    pub lists: BTreeMap<i64, Vec<i64>>,
    pub dicts: BTreeMap<i64, BTreeMap<i64, i64>>,
    pub strings: BTreeMap<i64, Vec<u8>>,
    pub next_handle: i64,
    pub pending: Option<(i64, i64)>,
    pub uniq: i64,
    pub mailbox: Vec<(i64, i64)>,
    pub globals: Vec<(i64, i64)>, // (offset in mem, handle)
}

#[derive(Clone, Debug)]
pub enum Val {
    Int(i64),
    Float(f64),
}

fn js_parse_prefix_f64(text: &str) -> f64 {
    let bytes = text.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() && matches!(bytes[i], b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c) { i += 1; }
    let start = i;
    if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') { i += 1; }
    let mut saw_digit = false;
    while i < bytes.len() && bytes[i].is_ascii_digit() { i += 1; saw_digit = true; }
    if i < bytes.len() && bytes[i] == b'.' {
        let mut j = i + 1;
        let mut frac = false;
        while j < bytes.len() && bytes[j].is_ascii_digit() { j += 1; frac = true; }
        if saw_digit || frac { i = j; }
    }
    if !saw_digit { return 0.0; }
    text[start..i].parse::<f64>().unwrap_or(0.0)
}

impl Interp {
    pub fn new(p: &MProgram) -> Self {
        let mut mem = alloc::vec![0u8; 64];
        let mut strings = BTreeMap::new();
        let mut globals = Vec::new();
        let mut next_handle = 1i64;
        for g in &p.globals {
            let off = mem.len() as i64;
            mem.extend_from_slice(&g.bytes);
            mem.push(0);
            let h = next_handle;
            next_handle += 1;
            // string globals are NUL-terminated; register under their address (AddrOf gives `off`)
            let mut bytes = g.bytes.clone();
            if let Some(pos) = bytes.iter().position(|&b| b == 0) { bytes.truncate(pos); }
            strings.insert(off, bytes);
            globals.push((off, h));
        }
        Interp { mem, out: Vec::new(), lists: BTreeMap::new(), dicts: BTreeMap::new(), strings, next_handle, pending: None, uniq: 0, mailbox: Vec::new(), globals }
    }

    pub fn run(&mut self, p: &MProgram) -> Result<Vec<String>, String> {
        let entry = p.entry as usize;
        let n = p.funcs[entry].param_tys.len();
        let args = alloc::vec![Val::Int(0); n];
        self.call(p, entry, args)?;
        Ok(self.out.clone())
    }

    fn new_handle(&mut self) -> i64 {
        let h = self.next_handle;
        self.next_handle += 1;
        h
    }

    fn call(&mut self, p: &MProgram, fi: usize, args: Vec<Val>) -> Result<Val, String> {
        let f = &p.funcs[fi];
        let mut regs: Vec<Val> = alloc::vec![Val::Int(0); f.regs.len()];
        let mut cur = 0usize;
        let mut arg_vals = args;
        let mut fuel: u64 = 500_000_000;
        loop {
            if fuel == 0 { return Err("interp: fuel exhausted".into()); }
            fuel -= 1;
            let blk = &f.blocks[cur];
            for (pr, v) in blk.params.iter().zip(arg_vals.iter()) {
                if (*pr as usize) < regs.len() { regs[*pr as usize] = v.clone(); }
            }
            for ins in &blk.insts {
                self.exec_inst(p, f, ins, &mut regs)?;
            }
            match &blk.term {
                MTerm::Jmp { target, args } => {
                    arg_vals = args.iter().map(|&r| self.r(&regs, r)).collect();
                    cur = *target as usize;
                }
                MTerm::Br { cond, t, targs, f: fb, fargs } => {
                    let pick = matches!(self.r(&regs, *cond), Val::Int(x) if x != 0);
                    let (tg, aa) = if pick { (t, targs) } else { (fb, fargs) };
                    arg_vals = aa.iter().map(|&r| self.r(&regs, r)).collect();
                    cur = *tg as usize;
                }
                MTerm::Ret { val } => return Ok(self.r(&regs, *val)),
                MTerm::Unreachable => return Err("interp: unreachable".into()),
            }
        }
    }

    fn r(&self, regs: &[Val], r: VReg) -> Val {
        regs.get(r as usize).cloned().unwrap_or(Val::Int(0))
    }

    fn exec_inst(&mut self, p: &MProgram, f: &MFunc, ins: &MInst, regs: &mut Vec<Val>) -> Result<(), String> {
        let _ = f;
        let set = |regs: &mut Vec<Val>, d: VReg, v: Val| {
            if (d as usize) >= regs.len() { regs.resize(d as usize + 1, Val::Int(0)); }
            regs[d as usize] = v;
        };
        match ins {
            MInst::Const { dst, ty, val } => {
                let v = match ty {
                    MTy::F32 => Val::Float(f32::from_bits(*val as u32) as f64),
                    MTy::F64 => Val::Float(f64::from_bits(*val as u64)),
                    MTy::I32 => Val::Int((*val as i32) as i64),
                    MTy::I16 => Val::Int((*val as i16) as i64),
                    MTy::I8 => Val::Int((*val as i8) as i64),
                    _ => Val::Int(*val),
                };
                set(regs, *dst, v);
            }
            MInst::Copy { dst, src } => { let v = self.r(regs, *src); set(regs, *dst, v); }
            MInst::UnOp { dst, op, ty, a } => {
                let v = match (op, self.r(regs, *a)) {
                    (MUn::Neg, Val::Int(x)) => Val::Int(wrap(*ty, x.wrapping_neg())),
                    (MUn::Neg, Val::Float(x)) => Val::Float(-x),
                    (MUn::Not, Val::Int(x)) => Val::Int((x == 0) as i64),
                    _ => return Err("unop".into()),
                };
                set(regs, *dst, v);
            }
            MInst::Bin { dst, op, ty, a, b } => {
                let (av, bv) = (self.r(regs, *a), self.r(regs, *b));
                let v = match (av, bv) {
                    (Val::Float(x), Val::Float(y)) => Val::Float(match op {
                        MBin::Add => x + y, MBin::Sub => x - y, MBin::Mul => x * y,
                        MBin::DivS | MBin::DivU => x / y, _ => return Err("fbin".into()),
                    }),
                    (Val::Int(x), Val::Int(y)) => {
                        let r = match op {
                            MBin::Add => x.wrapping_add(y),
                            MBin::Sub => x.wrapping_sub(y),
                            MBin::Mul => x.wrapping_mul(y),
                            MBin::DivS => if y == 0 { 0 } else { x.wrapping_div(y) },
                            MBin::RemS => if y == 0 { 0 } else { x.wrapping_rem(y) },
                            MBin::DivU => if y == 0 { 0 } else { ((x as u64) / (y as u64)) as i64 },
                            MBin::RemU => if y == 0 { 0 } else { ((x as u64) % (y as u64)) as i64 },
                            MBin::And => x & y,
                            MBin::Or => x | y,
                            MBin::Xor => x ^ y,
                            MBin::Shl => x.wrapping_shl(y as u32),
                            MBin::ShrS => x.wrapping_shr(y as u32),
                            MBin::ShrU => ((x as u64) >> (y as u32 & 63)) as i64,
                        };
                        Val::Int(wrap(*ty, r))
                    }
                    _ => return Err("binop type".into()),
                };
                set(regs, *dst, v);
            }
            MInst::Cmp { dst, pred, ty, a, b } => {
                let (av, bv) = (self.r(regs, *a), self.r(regs, *b));
                let res = match (av, bv) {
                    (Val::Int(x), Val::Int(y)) => {
                        let (x, y) = (wrap(*ty, x), wrap(*ty, y));
                        match pred {
                            MCmp::Eq => x == y, MCmp::Ne => x != y,
                            MCmp::LtS => x < y, MCmp::LeS => x <= y, MCmp::GtS => x > y, MCmp::GeS => x >= y,
                            MCmp::LtU => (x as u64) < (y as u64), MCmp::LeU => (x as u64) <= (y as u64),
                            MCmp::GtU => (x as u64) > (y as u64), MCmp::GeU => (x as u64) >= (y as u64),
                        }
                    }
                    _ => return Err("cmp type".into()),
                };
                set(regs, *dst, Val::Int(res as i64));
            }
            MInst::Cast { dst, to, src, .. } => {
                let sv = self.r(regs, *src);
                let v = match sv {
                    Val::Int(x) => if to.is_float() { Val::Float(x as f64) } else { Val::Int(wrap(*to, x)) },
                    Val::Float(x) => if to.is_float() { Val::Float(x) } else { Val::Int(wrap(*to, x as i64)) },
                };
                set(regs, *dst, v);
            }
            MInst::Select { dst, ty, cond, a, b } => {
                let pick = matches!(self.r(regs, *cond), Val::Int(x) if x != 0);
                let v = if pick { self.r(regs, *a) } else { self.r(regs, *b) };
                let v = match v { Val::Int(x) if ty.is_int() => Val::Int(wrap(*ty, x)), v => v };
                set(regs, *dst, v);
            }
            MInst::Gep { dst, base, idx, scale } => {
                let (Val::Int(b), Val::Int(i)) = (self.r(regs, *base), self.r(regs, *idx)) else { return Err("gep type".into()); };
                set(regs, *dst, Val::Int(b.wrapping_add(i.wrapping_mul(*scale as i64))));
            }
            MInst::Load { dst, ty, addr } => {
                let Val::Int(a) = self.r(regs, *addr) else { return Err("load addr".into()); };
                let v = self.load(*ty, a)?;
                set(regs, *dst, v);
            }
            MInst::Store { ty, addr, val } => {
                let Val::Int(a) = self.r(regs, *addr) else { return Err("store addr".into()); };
                let v = self.r(regs, *val);
                self.store(*ty, a, v)?;
            }
            MInst::AddrOf { dst, global } => {
                let (off, _h) = self.globals.get(*global as usize).copied().unwrap_or((0, 1));
                set(regs, *dst, Val::Int(off));
            }
            MInst::FuncAddr { dst, func } => set(regs, *dst, Val::Int(*func as i64)),
            MInst::Call { dst, callee, args } => {
                let av: Vec<Val> = args.iter().map(|&a| self.r(regs, a)).collect();
                let rv = self.do_call(p, callee, &av)?;
                if let Some(d) = dst { set(regs, *d, rv); }
            }
            MInst::CallClosure { dst, clo, args } => {
                let Val::Int(h) = self.r(regs, *clo) else { return Err("closure call: handle".into()); };
                let code = self.load(MTy::I64, h)?;
                let ncaps = self.load(MTy::I64, h + 8)?;
                let (Val::Int(fidx), Val::Int(n)) = (code, ncaps) else { return Err("closure call: header".into()); };
                let mut av: Vec<Val> = Vec::new();
                for i in 0..n { av.push(self.load(MTy::I64, h + 16 + 8 * i)?); }
                for &a in args { av.push(self.r(regs, a)); }
                let rv = self.call(p, fidx as usize, av)?;
                if let Some(d) = dst { set(regs, *d, rv); }
            }
            MInst::Safepoint { .. } => {}
        }
        Ok(())
    }

    fn load(&self, ty: MTy, a: i64) -> Result<Val, String> {
        let o = a as usize;
        let sz = ty.size_bytes().unwrap_or(8) as usize;
        if o + sz > self.mem.len() { return Err(format!("load OOB {} (mem {})", o, self.mem.len())); }
        Ok(match ty {
            MTy::I8 => Val::Int((self.mem[o] as i8) as i64),
            MTy::I16 => Val::Int(i16::from_le_bytes([self.mem[o], self.mem[o + 1]]) as i64),
            MTy::I32 => Val::Int(i32::from_le_bytes([self.mem[o], self.mem[o + 1], self.mem[o + 2], self.mem[o + 3]]) as i64),
            MTy::F64 => {
                let mut x = [0u8; 8]; x.copy_from_slice(&self.mem[o..o + 8]);
                Val::Float(f64::from_le_bytes(x))
            }
            _ => {
                let mut x = [0u8; 8]; x.copy_from_slice(&self.mem[o..o + 8]);
                Val::Int(i64::from_le_bytes(x))
            }
        })
    }
    fn store(&mut self, ty: MTy, a: i64, v: Val) -> Result<(), String> {
        let o = a as usize;
        let sz = ty.size_bytes().unwrap_or(8) as usize;
        if o + sz > self.mem.len() { return Err(format!("store OOB {} (mem {})", o, self.mem.len())); }
        match ty {
            MTy::I8 => self.mem[o] = match v { Val::Int(x) => x as u8, _ => 0 },
            MTy::I16 => { let x = match v { Val::Int(x) => x as i16, _ => 0 }; self.mem[o..o + 2].copy_from_slice(&x.to_le_bytes()); }
            MTy::I32 => { let x = match v { Val::Int(x) => x as i32, _ => 0 }; self.mem[o..o + 4].copy_from_slice(&x.to_le_bytes()); }
            MTy::F64 => { let x = match v { Val::Float(x) => x, _ => 0.0 }; self.mem[o..o + 8].copy_from_slice(&x.to_le_bytes()); }
            _ => { let x = match v { Val::Int(x) => x, _ => 0 }; self.mem[o..o + 8].copy_from_slice(&x.to_le_bytes()); }
        }
        Ok(())
    }

    fn do_call(&mut self, p: &MProgram, callee: &Callee, args: &[Val]) -> Result<Val, String> {
        match callee {
            Callee::Direct(fi) => self.call(p, *fi as usize, args.to_vec()),
            Callee::Indirect(_) => Err("interp: indirect call unsupported".into()),
            Callee::Runtime(rt) => self.rt(*rt, args),
            Callee::Foreign(name) => {
                match crate::rtlib::foreign_to_rt(name) {
                    Some(rt) => self.rt(rt, args),
                    None => Err(alloc::format!("interp: foreign symbol `{}` not implemented", name)),
                }
            }
        }
    }

    fn ai(args: &[Val], k: usize) -> i64 {
        match args.get(k) { Some(Val::Int(x)) => *x, Some(Val::Float(f)) => *f as i64, None => 0 }
    }

    fn alloc(&mut self, size: usize) -> i64 {
        let cur = (self.mem.len() + 7) & !7;
        if self.mem.len() < cur { self.mem.resize(cur, 0); }
        let off = self.mem.len() as i64;
        self.mem.resize(cur + size.max(8), 0);
        off
    }

    fn str_bytes(&self, h: i64) -> Vec<u8> {
        let mut b = self.strings.get(&h).cloned().unwrap_or_default();
        if let Some(p) = b.iter().position(|&x| x == 0) { b.truncate(p); }
        b
    }

    fn rt(&mut self, rt: Rt, args: &[Val]) -> Result<Val, String> {
        let ai = |k| Self::ai(args, k);
        match rt {
            Rt::StrParsePrefixNum => {
                let h = self.str_bytes(ai(0));
                let text = String::from_utf8_lossy(&h).into_owned();
                Ok(Val::Int(js_parse_prefix_f64(&text) as i64))
            }
            Rt::StrCharCodeAt => {
                let h = self.str_bytes(ai(0));
                let text = String::from_utf8_lossy(&h).into_owned();
                let idx = ai(1);
                let code = if idx >= 0 { text.chars().nth(idx as usize).map(|c| c as i64).unwrap_or(0) } else { 0 };
                Ok(Val::Int(code))
            }
            Rt::ListSlice => {
                let lh = ai(0);
                let items = self.lists.get(&lh).cloned().unwrap_or_default();
                let n = items.len() as i64;
                let st = ai(1).clamp(0, n) as usize;
                let en = ai(2).clamp(0, n) as usize;
                let sub = if st <= en { items[st..en].to_vec() } else { Vec::new() };
                let h = self.new_handle();
                self.lists.insert(h, sub);
                Ok(Val::Int(h))
            }
            Rt::NumToStringAsFixed => {
                let f = match args.get(0) { Some(Val::Float(x)) => *x, Some(Val::Int(i)) => *i as f64, _ => 0.0 };
                let digits = ai(1).max(0).min(20) as usize;
                let h = self.new_handle();
                let s = alloc::format!("{:.*}", digits, f);
                self.strings.insert(h, s.into_bytes());
                Ok(Val::Int(h))
            }
            Rt::NumToStringAsPrecision => {
                let f = match args.get(0) { Some(Val::Float(x)) => *x, Some(Val::Int(i)) => *i as f64, _ => 0.0 };
                let digits = ai(1);
                let h = self.new_handle();
                let s = format_precision(f, digits);
                self.strings.insert(h, s.into_bytes());
                Ok(Val::Int(h))
            }
            Rt::NumToStringAsExponential => {
                let f = match args.get(0) { Some(Val::Float(x)) => *x, Some(Val::Int(i)) => *i as f64, _ => 0.0 };
                let digits = ai(1);
                let h = self.new_handle();
                let s = format_exponential(f, digits);
                self.strings.insert(h, s.into_bytes());
                Ok(Val::Int(h))
            }
            Rt::StrFromCharCode => {
                let code = ai(0) as u32;
                let h = self.new_handle();
                let s = char::from_u32(code).map(|c| c.to_string()).unwrap_or_default();
                self.strings.insert(h, s.into_bytes());
                Ok(Val::Int(h))
            }
            Rt::StrParsePrefixDouble => {
                let h = self.str_bytes(ai(0));
                let text = String::from_utf8_lossy(&h).into_owned();
                Ok(Val::Float(js_parse_prefix_f64(&text)))
            }
            Rt::Alloc => Ok(Val::Int(self.alloc(ai(0).max(0) as usize))),
            Rt::Free | Rt::Retain | Rt::Release | Rt::GcRoot | Rt::GcUnroot | Rt::GcWriteBarrier => Ok(Val::Int(0)),
            Rt::Memcpy => {
                let (d, s, n) = (ai(0) as usize, ai(1) as usize, ai(2).max(0) as usize);
                let mut tmp = alloc::vec![0u8; n];
                for i in 0..n { if s + i < self.mem.len() { tmp[i] = self.mem[s + i]; } }
                for i in 0..n { if d + i < self.mem.len() { self.mem[d + i] = tmp[i]; } }
                Ok(Val::Int(0))
            }
            Rt::Memset => {
                let (d, b, n) = (ai(0) as usize, ai(1) as u8, ai(2).max(0) as usize);
                for i in 0..n { if d + i < self.mem.len() { self.mem[d + i] = b; } }
                Ok(Val::Int(0))
            }
            Rt::PrintI64 => { self.out.push(format!("{}", ai(0))); Ok(Val::Int(0)) }
            Rt::PrintF64 => { self.out.push(format!("{}", match args.first() { Some(Val::Float(f)) => *f, _ => 0.0 })); Ok(Val::Int(0)) }
            Rt::PrintRec => {
                // MIR interp has no record map; print as `{}` for now (native implements fully).
                self.out.push(String::from("{...}"));
                Ok(Val::Int(0))
            }
            Rt::PrintVal => {
                let v = ai(0);
                // interpret: string handle if present in the strings map, else list/dict, else int
                if let Some(b) = self.strings.get(&v) {
                    self.out.push(alloc::string::String::from(String::from_utf8_lossy(b).trim_end_matches('\0')));
                } else if let Some(l) = self.lists.get(&v) {
                    let parts: Vec<String> = l.iter().map(|&x| format!("{}", x)).collect();
                    self.out.push(format!("[{}]", parts.join(", ")));
                } else {
                    self.out.push(format!("{}", v));
                }
                Ok(Val::Int(0))
            }
            Rt::PrintStr => {
                let s = self.str_bytes(ai(0));
                self.out.push(String::from_utf8_lossy(&s).into_owned());
                Ok(Val::Int(0))
            }
            Rt::StrLenBytes => Ok(Val::Int(self.str_bytes(ai(0)).len() as i64)),
            Rt::StrCharCount => Ok(Val::Int(String::from_utf8_lossy(&self.str_bytes(ai(0))).chars().count() as i64)),
            Rt::StrConcat => {
                let mut a = self.str_bytes(ai(0));
                let b = self.str_bytes(ai(1));
                a.extend(b);
                let h = self.new_handle(); self.strings.insert(h, a); Ok(Val::Int(h))
            }
            Rt::StrSlice => {
                let s = self.str_bytes(ai(0));
                let st = ai(1).clamp(0, s.len() as i64) as usize;
                let en = ai(2).clamp(0, s.len() as i64) as usize;
                let sub = if st <= en { s[st..en].to_vec() } else { Vec::new() };
                let h = self.new_handle(); self.strings.insert(h, sub); Ok(Val::Int(h))
            }
            Rt::StrEq => {
                let a = self.str_bytes(ai(0));
                let b = self.str_bytes(ai(1));
                Ok(Val::Int((a == b) as i64))
            }
            Rt::StrToInt => {
                let s = self.str_bytes(ai(0));
                Ok(Val::Int(String::from_utf8_lossy(&s).trim().parse::<i64>().unwrap_or(0)))
            }
            Rt::IntToStr => {
                let h = self.new_handle();
                self.strings.insert(h, format!("{}", ai(0)).into_bytes());
                Ok(Val::Int(h))
            }
            Rt::ListNew => { let h = self.new_handle(); self.lists.insert(h, Vec::new()); Ok(Val::Int(h)) }
            Rt::ListCap => Ok(Val::Int(ai(0))),
            Rt::ListPush => { let h = ai(0); self.lists.entry(h).or_default().push(ai(1)); Ok(Val::Int(h)) }
            Rt::ListGet => Ok(Val::Int(self.lists.get(&ai(0)).and_then(|l| l.get(ai(1) as usize).copied()).unwrap_or(0))),
            Rt::ListSet => {
                let h = ai(0); let i = ai(1) as usize; let v = ai(2);
                let l = self.lists.entry(h).or_default();
                if i < l.len() { l[i] = v; } else { while l.len() < i { l.push(0); } l.push(v); }
                Ok(Val::Int(h))
            }
            Rt::ListLen => Ok(Val::Int(self.lists.get(&ai(0)).map(|l| l.len() as i64).unwrap_or(0))),
            Rt::ListConcat => {
                let a = self.lists.get(&ai(0)).cloned().unwrap_or_default();
                let b = self.lists.get(&ai(1)).cloned().unwrap_or_default();
                let mut l = a; l.extend(b);
                let h = self.new_handle(); self.lists.insert(h, l); Ok(Val::Int(h))
            }
            Rt::DictNew => { let h = self.new_handle(); self.dicts.insert(h, BTreeMap::new()); Ok(Val::Int(h)) }
            Rt::DictSet => { let h = ai(0); self.dicts.entry(h).or_default().insert(ai(1), ai(2)); Ok(Val::Int(h)) }
            Rt::DictGet => Ok(Val::Int(self.dicts.get(&ai(0)).and_then(|d| d.get(&ai(1)).copied()).unwrap_or(0))),
            Rt::DictGetOr => Ok(Val::Int(self.dicts.get(&ai(0)).and_then(|d| d.get(&ai(1)).copied()).unwrap_or(ai(2)))),
            Rt::DictRemove => { let h = ai(0); if let Some(d) = self.dicts.get_mut(&h) { d.remove(&ai(1)); } Ok(Val::Int(h)) }
            Rt::DictLen => Ok(Val::Int(self.dicts.get(&ai(0)).map(|d| d.len() as i64).unwrap_or(0))),
            Rt::DictKeys => {
                let ks: Vec<i64> = self.dicts.get(&ai(0)).map(|d| d.keys().copied().collect()).unwrap_or_default();
                let h = self.new_handle(); self.lists.insert(h, ks); Ok(Val::Int(h))
            }
            Rt::DictValues => {
                let vs: Vec<i64> = self.dicts.get(&ai(0)).map(|d| d.values().copied().collect()).unwrap_or_default();
                let h = self.new_handle(); self.lists.insert(h, vs); Ok(Val::Int(h))
            }
            Rt::Raise => { self.pending = Some((ai(0), ai(1))); Ok(Val::Int(0)) }
            Rt::PrintBool => {
                let v = ai(0);
                self.out.push(if v != 0 { String::from("true") } else { String::from("false") });
                Ok(Val::Int(0))
            }
            Rt::ExcPending => Ok(Val::Int(self.pending.is_some() as i64)),
            Rt::ExcTakeValue => Ok(Val::Int(self.pending.take().map(|x| x.0).unwrap_or(0))),
            Rt::ExcTakeTag => Ok(Val::Int(self.pending.as_ref().map(|x| x.1).unwrap_or(0))),
            Rt::TypeOf => Ok(Val::Int(0)),
            Rt::Abs => Ok(Val::Int(ai(0).wrapping_abs())),
            Rt::UniqueInt => { self.uniq += 1; Ok(Val::Int(self.uniq)) }
            Rt::Spawn | Rt::Await | Rt::SpawnArgs => Err(format!("interp: rt {:?} not modeled", rt)),
            Rt::ProcSpawn | Rt::ProcSend | Rt::ProcRecvIf | Rt::ProcAlive | Rt::ProcExit | Rt::ProcExitKind | Rt::ProcYield => Err(format!("interp: rt {:?} not modeled (requires the process scheduler)", rt)),
            Rt::FloatSqrt | Rt::FloatExp | Rt::FloatLog | Rt::FloatSin | Rt::FloatCos => {
                let x = match args.first() { Some(Val::Float(f)) => *f, Some(Val::Int(i)) => *i as f64, _ => 0.0 };
                let r = match rt { Rt::FloatSqrt => libm::sqrt(x), Rt::FloatExp => libm::exp(x), Rt::FloatLog => libm::log(x), Rt::FloatSin => libm::sin(x), _ => libm::cos(x) };
                Ok(Val::Float(r))
            }
            Rt::ToDouble => {
                let f = match args.first() { Some(Val::Float(f)) => *f, Some(Val::Int(i)) => *i as f64, _ => 0.0 };
                Ok(Val::Float(f))
            }
            Rt::DartPow => {
                let x = match args.first() { Some(Val::Float(f)) => *f, Some(Val::Int(i)) => *i as f64, _ => 0.0 };
                let y = match args.get(1) { Some(Val::Float(f)) => *f, Some(Val::Int(i)) => *i as f64, _ => 0.0 };
                Ok(Val::Float(libm::pow(x, y)))
            }
            Rt::NumFloor | Rt::NumCeil | Rt::NumRound | Rt::NumTrunc => {
                let x = match args.first() { Some(Val::Float(f)) => *f, Some(Val::Int(i)) => *i as f64, _ => 0.0 };
                let r = match rt { Rt::NumFloor => libm::floor(x), Rt::NumCeil => libm::ceil(x), Rt::NumTrunc => libm::trunc(x), _ => libm::round(x) };
                Ok(Val::Int(r as i64))
            }
            Rt::ProcSelf => Ok(Val::Int(0)),
            Rt::ProcSchedulers => Ok(Val::Int(1)),
            Rt::ProcLink | Rt::ProcMonitor | Rt::ProcTrapExit | Rt::RegexHasMatchRaw | Rt::CryptoHash => Ok(Val::Int(0)),
            Rt::CtxSwitch | Rt::Tick => Ok(Val::Int(0)),
            Rt::AggSet => Err(String::from("interp: rt AggSet should be linked as direct call")),
            Rt::GenNew => Err(String::from("interp: rt GenNew should be lowered away")),
            Rt::GenStep => Err(String::from("interp: rt GenStep should be lowered away")),
            Rt::ListSum => {
                let l = self.lists.get(&ai(0)).cloned().unwrap_or_default();
                Ok(Val::Int(l.iter().fold(0i64, |a, b| a.wrapping_add(*b))))
            }
            Rt::ListReversed => {
                let mut l = self.lists.get(&ai(0)).cloned().unwrap_or_default();
                l.reverse();
                let h = self.new_handle(); self.lists.insert(h, l); Ok(Val::Int(h))
            }
            Rt::ListSorted => {
                let mut l = self.lists.get(&ai(0)).cloned().unwrap_or_default();
                l.sort();
                let h = self.new_handle(); self.lists.insert(h, l); Ok(Val::Int(h))
            }
            Rt::ListContains => {
                let l = self.lists.get(&ai(0)).cloned().unwrap_or_default();
                Ok(Val::Int(l.contains(&ai(1)) as i64))
            }
            Rt::ListLastIndex => {
                let l = self.lists.get(&ai(0)).cloned().unwrap_or_default();
                let target = ai(1);
                let pos = l.iter().rposition(|&x| x == target).map(|i| i as i64).unwrap_or(-1);
                Ok(Val::Int(pos))
            }
            Rt::ListIndexOf => {
                let l = self.lists.get(&ai(0)).cloned().unwrap_or_default();
                Ok(Val::Int(l.iter().position(|x| *x == ai(1)).map(|i| i as i64).unwrap_or(-1)))
            }
            Rt::ListRange => {
                let (st, en, step) = (ai(0), ai(1), ai(2));
                let mut l = Vec::new();
                let mut i = st;
                if step > 0 { while i < en { l.push(i); i += step; } }
                else if step < 0 { while i > en { l.push(i); i += step; } }
                let h = self.new_handle(); self.lists.insert(h, l); Ok(Val::Int(h))
            }
            Rt::ListEnumerate => {
                let l = self.lists.get(&ai(0)).cloned().unwrap_or_default();
                let mut out = Vec::new();
                for (i, v) in l.iter().enumerate() { out.push(i as i64); out.push(*v); }
                let h = self.new_handle(); self.lists.insert(h, out); Ok(Val::Int(h))
            }
            Rt::CollCopy => {
                let c = ai(0);
                if let Some(d) = self.dicts.get(&c).cloned() {
                    let h = self.new_handle(); self.dicts.insert(h, d); Ok(Val::Int(h))
                } else {
                    let l = self.lists.get(&c).cloned().unwrap_or_default();
                    let h = self.new_handle(); self.lists.insert(h, l); Ok(Val::Int(h))
                }
            }
            Rt::DictSetDefault => {
                let h = ai(0);
                if let Some(d) = self.dicts.get_mut(&h) {
                    if let Some(v) = d.get(&ai(1)) { return Ok(Val::Int(*v)); }
                }
                self.dicts.entry(h).or_default().insert(ai(1), ai(2));
                Ok(Val::Int(ai(2)))
            }
            Rt::DictPop => {
                let h = ai(0);
                let v = self.dicts.get_mut(&h).and_then(|d| d.remove(&ai(1))).unwrap_or(0);
                Ok(Val::Int(v))
            }
            Rt::DictMerge => {
                let h = ai(0);
                let other = self.dicts.get(&ai(1)).cloned().unwrap_or_default();
                let d = self.dicts.entry(h).or_default();
                for (k, v) in other { d.insert(k, v); }
                Ok(Val::Int(h))
            }
            Rt::ListPop => {
                let h = ai(0);
                let v = self.lists.get_mut(&h).and_then(|l| l.pop()).unwrap_or(0);
                Ok(Val::Int(v))
            }
            Rt::ListDistinct => {
                let l = self.lists.get(&ai(0)).cloned().unwrap_or_default();
                let mut out: Vec<i64> = Vec::new();
                for x in l { if !out.contains(&x) { out.push(x); } }
                let h = self.new_handle(); self.lists.insert(h, out); Ok(Val::Int(h))
            }
            Rt::ListSetAdd => {
                let h = ai(0);
                let v = ai(1);
                let l = self.lists.entry(h).or_default();
                if !l.contains(&v) { l.push(v); }
                Ok(Val::Int(h))
            }
            Rt::ListSetUnion => {
                let mut out: Vec<i64> = Vec::new();
                for l in [self.lists.get(&ai(0)).cloned().unwrap_or_default(), self.lists.get(&ai(1)).cloned().unwrap_or_default()] {
                    for x in l { if !out.contains(&x) { out.push(x); } }
                }
                let h = self.new_handle(); self.lists.insert(h, out); Ok(Val::Int(h))
            }
            Rt::ListSetInter => {
                let a = self.lists.get(&ai(0)).cloned().unwrap_or_default();
                let b = self.lists.get(&ai(1)).cloned().unwrap_or_default();
                let mut out: Vec<i64> = Vec::new();
                for x in a { if b.contains(&x) && !out.contains(&x) { out.push(x); } }
                let h = self.new_handle(); self.lists.insert(h, out); Ok(Val::Int(h))
            }
            Rt::ListSetDiff => {
                let a = self.lists.get(&ai(0)).cloned().unwrap_or_default();
                let b = self.lists.get(&ai(1)).cloned().unwrap_or_default();
                let mut out: Vec<i64> = Vec::new();
                for x in a { if !b.contains(&x) && !out.contains(&x) { out.push(x); } }
                let h = self.new_handle(); self.lists.insert(h, out); Ok(Val::Int(h))
            }
            Rt::ListCount => {
                let l = self.lists.get(&ai(0)).cloned().unwrap_or_default();
                Ok(Val::Int(l.iter().filter(|&&x| x == ai(1)).count() as i64))
            }
            Rt::ListAny => {
                let l = self.lists.get(&ai(0)).cloned().unwrap_or_default();
                Ok(Val::Int(l.iter().any(|&x| x != 0) as i64))
            }
            Rt::ListAll => {
                let l = self.lists.get(&ai(0)).cloned().unwrap_or_default();
                Ok(Val::Int(l.iter().all(|&x| x != 0) as i64))
            }
            Rt::ListMin => {
                let l = self.lists.get(&ai(0)).cloned().unwrap_or_default();
                Ok(Val::Int(l.iter().copied().min().unwrap_or(0)))
            }
            Rt::ListMax => {
                let l = self.lists.get(&ai(0)).cloned().unwrap_or_default();
                Ok(Val::Int(l.iter().copied().max().unwrap_or(0)))
            }
            Rt::ResNew => {
                let tag = ai(1); let payload = ai(2);
                let h = self.new_handle();
                // model a Result as a 2-word arena block so Ok/Err tags survive
                let off = self.alloc(16);
                self.store(MTy::I64, off, Val::Int(tag))?;
                self.store(MTy::I64, off + 8, Val::Int(payload))?;
                let _ = h;
                Ok(Val::Int(off))
            }
            Rt::StrUpper => {
                let s = self.strings.get(&ai(0)).cloned().unwrap_or_default();
                let up = String::from_utf8_lossy(&s).to_uppercase().into_bytes();
                let h = self.new_handle(); self.strings.insert(h, up); Ok(Val::Int(h))
            }
            Rt::StrLower => {
                let s = self.strings.get(&ai(0)).cloned().unwrap_or_default();
                let lo = String::from_utf8_lossy(&s).to_lowercase().into_bytes();
                let h = self.new_handle(); self.strings.insert(h, lo); Ok(Val::Int(h))
            }
            Rt::StrTrim => {
                let s = self.strings.get(&ai(0)).cloned().unwrap_or_default();
                let t = String::from_utf8_lossy(&s).trim().to_string().into_bytes();
                let h = self.new_handle(); self.strings.insert(h, t); Ok(Val::Int(h))
            }
            Rt::StrFind | Rt::StrLastIndex => {
                let s = String::from_utf8_lossy(self.strings.get(&ai(0)).map(|v| v.as_slice()).unwrap_or(&[])).to_string();
                let n = String::from_utf8_lossy(self.strings.get(&ai(1)).map(|v| v.as_slice()).unwrap_or(&[])).to_string();
                let pos = if rt == Rt::StrFind { s.find(&n) } else { s.rfind(&n) };
                Ok(Val::Int(pos.map(|i| i as i64).unwrap_or(-1)))
            }
            Rt::StrContains => {
                let s = String::from_utf8_lossy(self.strings.get(&ai(0)).map(|v| v.as_slice()).unwrap_or(&[])).to_string();
                let n = String::from_utf8_lossy(self.strings.get(&ai(1)).map(|v| v.as_slice()).unwrap_or(&[])).to_string();
                Ok(Val::Int(s.contains(&n) as i64))
            }
            Rt::StrStartsWith | Rt::StrEndsWith => {
                let s = String::from_utf8_lossy(self.strings.get(&ai(0)).map(|v| v.as_slice()).unwrap_or(&[])).to_string();
                let n = String::from_utf8_lossy(self.strings.get(&ai(1)).map(|v| v.as_slice()).unwrap_or(&[])).to_string();
                let b = if rt == Rt::StrStartsWith { s.starts_with(&n) } else { s.ends_with(&n) };
                Ok(Val::Int(b as i64))
            }
            Rt::StrReplace => {
                let s = String::from_utf8_lossy(self.strings.get(&ai(0)).map(|v| v.as_slice()).unwrap_or(&[])).to_string();
                let f = String::from_utf8_lossy(self.strings.get(&ai(1)).map(|v| v.as_slice()).unwrap_or(&[])).to_string();
                let t = String::from_utf8_lossy(self.strings.get(&ai(2)).map(|v| v.as_slice()).unwrap_or(&[])).to_string();
                let out = s.replace(&f, &t).into_bytes();
                let h = self.new_handle(); self.strings.insert(h, out); Ok(Val::Int(h))
            }
            Rt::StrSplit => {
                let s = String::from_utf8_lossy(self.strings.get(&ai(0)).map(|v| v.as_slice()).unwrap_or(&[])).to_string();
                let sep = String::from_utf8_lossy(self.strings.get(&ai(1)).map(|v| v.as_slice()).unwrap_or(&[])).to_string();
                let parts: Vec<String> = if sep.is_empty() { s.chars().map(|c| c.to_string()).collect() } else { s.split(&sep).map(|x| x.to_string()).collect() };
                let mut hs = Vec::new();
                for pt in parts { let h = self.new_handle(); self.strings.insert(h, pt.into_bytes()); hs.push(h); }
                let lh = self.new_handle(); self.lists.insert(lh, hs); Ok(Val::Int(lh))
            }
            Rt::StrJoin => {
                let sep = String::from_utf8_lossy(self.strings.get(&ai(0)).map(|v| v.as_slice()).unwrap_or(&[])).to_string();
                let l = self.lists.get(&ai(1)).cloned().unwrap_or_default();
                let parts: Vec<String> = l.iter().map(|&x| {
                    if let Some(b) = self.strings.get(&x) { String::from_utf8_lossy(b).to_string() } else { format!("{}", x) }
                }).collect();
                let h = self.new_handle(); self.strings.insert(h, parts.join(&sep).into_bytes()); Ok(Val::Int(h))
            }
            Rt::StrCharAt => {
                let s = String::from_utf8_lossy(self.strings.get(&ai(0)).map(|v| v.as_slice()).unwrap_or(&[])).to_string();
                let i = ai(1);
                let c = if i >= 0 { s.chars().nth(i as usize).map(|c| c as i64).unwrap_or(0) } else { 0 };
                Ok(Val::Int(c))
            }
            Rt::StrRepeat => {
                let s = String::from_utf8_lossy(self.strings.get(&ai(0)).map(|v| v.as_slice()).unwrap_or(&[])).to_string();
                let n = ai(1).max(0) as usize;
                let out = s.repeat(n).into_bytes();
                let h = self.new_handle(); self.strings.insert(h, out); Ok(Val::Int(h))
            }
            Rt::StringLen => Ok(Val::Int(self.strings.get(&ai(0)).map(|v| v.len() as i64).unwrap_or(0))),
            Rt::KeyEq => {
                let (a, b) = (ai(0), ai(1));
                let sa = self.strings.get(&a);
                let sb = self.strings.get(&b);
                let eq = match (sa, sb) {
                    (Some(x), Some(y)) => x == y,
                    (Some(_), None) | (None, Some(_)) => false,
                    (None, None) => a == b,
                };
                Ok(Val::Int(eq as i64))
            }
            Rt::KeyCmp => {
                let (a, b) = (ai(0), ai(1));
                let ord = match (self.strings.get(&a), self.strings.get(&b)) {
                    (Some(x), Some(y)) => x.cmp(y),
                    _ => a.cmp(&b),
                };
                Ok(Val::Int(match ord { core::cmp::Ordering::Less => -1, core::cmp::Ordering::Equal => 0, core::cmp::Ordering::Greater => 1 }))
            }
            Rt::ValToStr => {
                let v = ai(0);
                if self.strings.contains_key(&v) { return Ok(Val::Int(v)); }
                let text = format!("{}", v).into_bytes();
                let h = self.new_handle(); self.strings.insert(h, text); Ok(Val::Int(h))
            }
            Rt::LenDyn => {
                let v = ai(0);
                let n = if let Some(b) = self.strings.get(&v) { b.len() as i64 }
                    else if let Some(l) = self.lists.get(&v) { l.len() as i64 }
                    else if let Some(d) = self.dicts.get(&v) { d.len() as i64 }
                    else if v >= 64 {
                        // rtlib list/dict blocks live in the flat memory: [len/count @0]...
                        match self.load(MTy::I64, v) { Ok(Val::Int(x)) => x, _ => 0 }
                    } else { 0 };
                Ok(Val::Int(n))
            }
            Rt::StrRepeat => {
                let s = String::from_utf8_lossy(self.strings.get(&ai(0)).map(|v| v.as_slice()).unwrap_or(&[])).to_string();
                let n = ai(1).max(0) as usize;
                let h = self.new_handle(); self.strings.insert(h, s.repeat(n).into_bytes()); Ok(Val::Int(h))
            }
            Rt::StrIndex => {
                let s = String::from_utf8_lossy(self.strings.get(&ai(0)).map(|v| v.as_slice()).unwrap_or(&[])).to_string();
                let i = ai(1);
                let out = if i >= 0 { s.chars().nth(i as usize).map(|c| c.to_string()).unwrap_or_default() } else { String::new() };
                let h = self.new_handle(); self.strings.insert(h, out.into_bytes()); Ok(Val::Int(h))
            }
            Rt::StrCmp => {
                let (a, b) = (ai(0), ai(1));
                let sa = self.strings.get(&a).cloned().unwrap_or_default();
                let sb = self.strings.get(&b).cloned().unwrap_or_default();
                Ok(Val::Int(match sa.cmp(&sb) { core::cmp::Ordering::Less => -1, core::cmp::Ordering::Equal => 0, core::cmp::Ordering::Greater => 1 }))
            }
            Rt::FloorDiv => {
                let x = ai(0); let y = ai(1);
                if y == 0 { return Ok(Val::Int(0)); }
                let q = x / y; let r = x % y;
                Ok(Val::Int(if r != 0 && ((r < 0) != (y < 0)) { q - 1 } else { q }))
            }
            Rt::ListZip => {
                let a = self.lists.get(&ai(0)).cloned().unwrap_or_default();
                let b2 = self.lists.get(&ai(1)).cloned().unwrap_or_default();
                let n = a.len().min(b2.len());
                let mut out = Vec::new();
                for i in 0..n {
                    let p = self.new_handle();
                    self.lists.insert(p, alloc::vec![a[i], b2[i]]);
                    out.push(p);
                }
                let h = self.new_handle(); self.lists.insert(h, out); Ok(Val::Int(h))
            }
            Rt::Pow => {
                let (mut b, mut e) = (ai(0), ai(1));
                let mut r = 1i64;
                while e > 0 { if e & 1 == 1 { r = r.wrapping_mul(b); } b = b.wrapping_mul(b); e >>= 1; }
                Ok(Val::Int(r))
            }
            Rt::GcCompact => Ok(Val::Int(0)),
            Rt::MsgSend => { self.mailbox.push((ai(1), ai(0))); Ok(Val::Int(0)) }
            Rt::MsgSendTo => { self.mailbox.push((ai(1), ai(0))); Ok(Val::Int(0)) }
            Rt::MsgRecv => Ok(Val::Int(self.mailbox.pop().map(|x| x.0).unwrap_or(0))),
            Rt::MsgRecvTag => {
                let tag = ai(1);
                if let Some(pos) = self.mailbox.iter().position(|(_, t)| *t == tag) {
                    let (v, _) = self.mailbox.remove(pos);
                    Ok(Val::Int(v))
                } else { Ok(Val::Int(0)) }
            }
            Rt::Syscall => {
                // minimal: mmap (nr=9) allocates `len` bytes; everything else returns 0
                if ai(1) == 9 {
                    let len = ai(3).max(1) as usize;
                    Ok(Val::Int(self.alloc(len)))
                } else { Ok(Val::Int(0)) }
            }
            Rt::Atomic => {
                let op = ai(1); let addr = ai(2); let val = ai(3); let arg2 = ai(4);
                let old = self.load(MTy::I64, addr).map(|v| Self::ai(&[v], 0)).unwrap_or(0);
                match op {
                    1 => { let _ = self.store(MTy::I64, addr, Val::Int(val)); }
                    2 => { let _ = self.store(MTy::I64, addr, Val::Int(old.wrapping_add(val))); }
                    3 => { let _ = self.store(MTy::I64, addr, Val::Int(old.wrapping_sub(val))); }
                    4 => { let _ = self.store(MTy::I64, addr, Val::Int(val)); }
                    5 => { if old == val { let _ = self.store(MTy::I64, addr, Val::Int(arg2)); } }
                    _ => {}
                }
                Ok(Val::Int(old))
            }
        }
    }
}

fn wrap(ty: MTy, x: i64) -> i64 {
    match ty {
        MTy::I8 => (x as i8) as i64,
        MTy::I16 => (x as i16) as i64,
        MTy::I32 => (x as i32) as i64,
        _ => x,
    }
}


fn format_precision(f: f64, digits: i64) -> String {
    let p = digits.clamp(1, 21) as usize;
    if f == 0.0 {
        if p == 1 { return String::from("0"); }
        let mut s = String::from("0.");
        for _ in 1..p { s.push('0'); }
        return s;
    }
    let neg = f < 0.0;
    let af = if neg { -f } else { f };
    let mut exp = libm::floor(libm::log10(af)) as i32;
    let scale_exp = (p as i32) - 1 - exp;
    let scale = |x: i32| -> f64 { let mut pow10 = 1.0f64; for _ in 0..x { pow10 *= 10.0; } pow10 };
    let mut scaled = if scale_exp >= 0 { libm::floor(af * scale(scale_exp) + 0.5) } else { libm::floor(af / scale(-scale_exp) + 0.5) };
    let limit = scale(p as i32);
    if scaled >= limit { scaled = libm::floor(scaled / 10.0 + 0.5); exp += 1; }
    let mut ds = format!("{:.0}", scaled);
    while ds.len() < p { ds.insert(0, '0'); }
    if ds.len() > p { ds.truncate(p); }
    let mut out = String::new();
    if neg { out.push('-'); }
    if exp < -4 || exp >= p as i32 {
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

fn format_exponential(f: f64, digits: i64) -> String {
    let e = if f == 0.0 {
        let d = digits.clamp(0, 20) as usize;
        let mut s = String::from("0");
        if d > 0 { s.push('.'); for _ in 0..d { s.push('0'); } }
        s.push_str("e+0");
        return s;
    } else {
        let neg = f < 0.0;
        let af = if neg { -f } else { f };
        let exp = libm::floor(libm::log10(af)) as i32;
        let p = (digits.clamp(0, 20) as usize) + 1;
        let scale_exp = (p as i32) - 1 - exp;
        let scale = |x: i32| -> f64 { let mut pow10 = 1.0f64; for _ in 0..x { pow10 *= 10.0; } pow10 };
        let mut scaled = if scale_exp >= 0 { libm::floor(af * scale(scale_exp) + 0.5) } else { libm::floor(af / scale(scale_exp.abs()) + 0.5) };
        let limit = scale(p as i32);
        let mut e = exp;
        if scaled >= limit { scaled = libm::floor(scaled / 10.0 + 0.5); e += 1; }
        let mut ds = format!("{:.0}", scaled);
        while ds.len() < p { ds.insert(0, '0'); }
        if ds.len() > p { ds.truncate(p); }
        let mut out = String::new();
        if neg { out.push('-'); }
        out.push_str(&ds[..1]);
        if ds.len() > 1 { out.push('.'); out.push_str(&ds[1..]); }
        out.push('e');
        out.push(if e >= 0 { '+' } else { '-' });
        out.push_str(&format!("{}", e.abs()));
        return out;
    };
    e
}
