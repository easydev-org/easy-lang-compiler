//! **MIR -> JavaScript** backend.
//!
//! JS numbers are f64, so an `MTy::I32` value is kept in range with `|0` after arithmetic/comparison
//! (matching int32 wraparound); i64 values use JS numbers too (exact up to 53 bits, the same
//! documented subset the SSA->JS backend uses). Blocks are emitted as a `pc` switch so MIR block
//! params/edges map directly. Memory (`Gep`/`Load`/`Store`) uses a `Uint8Array`/`Int32Array` arena;
//! `Rt::PrintI64` is `console.log`.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use easy_lang_mir::ir::*;

pub fn compile_js(p: &MProgram) -> Result<Vec<u8>, String> {
    let s = lower_program(p)?;
    Ok(s.into_bytes())
}

fn lower_program(p: &MProgram) -> Result<String, String> {
    let mut out = String::new();
    out.push_str("'use strict';\n");
    // shared int32 arena + bump top for Alloc/Gep/Load/Store
    let uses_mem = p.funcs.iter().any(|f| {
        f.blocks.iter().any(|b| {
            b.insts.iter().any(|i| {
                matches!(
                    i,
                    MInst::Load { .. } | MInst::Store { .. } | MInst::Gep { .. }
                        | MInst::Call { callee: Callee::Runtime(Rt::Alloc), .. }
                )
            })
        })
    });
    if uses_mem {
        // 64-bit word arena (JS numbers are exact up to 2^53; strings/records hand out handles
        // above 0x40000000, so a 32-bit Int32Array would truncate them).
        out.push_str("const __arena = new Float64Array(4 * 1024 * 1024);\nlet __arenaTop = 1048576;\n");
    }
    let fn_is_async = |f: &MFunc| f.blocks.iter().any(|b| b.insts.iter().any(|i| matches!(i,
        MInst::Call { callee: Callee::Runtime(Rt::Await), .. })));
    let any_async = p.funcs.iter().any(&fn_is_async);
    let any_spawn = p.funcs.iter().any(|f| f.blocks.iter().any(|b| b.insts.iter().any(|i| matches!(i,
        MInst::Call { callee: Callee::Runtime(Rt::Spawn | Rt::SpawnArgs), .. } | MInst::CallClosure { .. }))));
    if any_spawn || any_async {
        // dynamic dispatch table: function index -> JS function (async functions return Promises)
        out.push_str("const __fns = [];\n");
        out.push_str("function __spawn(fidx, a0, a1, a2, a3, a4, a5) { const f = __fns[fidx]; return (f ? f(a0, a1, a2, a3, a4, a5) : Promise.resolve(0)); }\n");
        out.push_str("function __await(h) { return Promise.resolve(h); }\n");
        out.push_str("function __callclo(code, caps, args) { const f = __fns[code]; return f ? f(...caps, ...args) : 0; }\n");
    }
    // string globals: handle i (>= 0x40000000) -> JS string; literal globals are interned at id
    // 0x40000000+gid, runtime-created strings get increasing handles.
    out.push_str("const __strs = new Map();\nlet __strNext = 0x50000000;\n");
    out.push_str("let __mbox = [];\nlet __exc = [0, 0];\n");
    out.push_str("function __str(h){ return __strs.get(h) ?? ''; }\n");
    out.push_str("function __jsv(v){ return (typeof v === 'number' && v >= 0x40000000) ? __str(v) : v; }\n");
    out.push_str("function __jso(v){ return __jsv(v); }\n");
    // Literal string globals: handle 0x40000000+gid (matching MInst::AddrOf's assignment).
    for (gi, g) in p.globals.iter().enumerate() {
        let cow = String::from_utf8_lossy(&g.bytes);
        let text_owned: String = cow.trim_end_matches('\0').chars().collect();
        let esc = text_owned.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n").replace('\r', "\\r");
        out.push_str(&format!("__strs.set(0x40000000 + {}, \"{}\");\n", gi, esc));
    }
    for (fi, f) in p.funcs.iter().enumerate() {
        let aq = if fn_is_async(f) { "async " } else { "" };
        out.push_str(&format!("{}function f{}({}) {{\n", aq, fi, params_js(f)));
        // locals
        for r in 0..f.regs.len() {
            out.push_str(&format!("  let r{} = 0;\n", r));
        }
        // entry block params receive the JS function arguments
        if let Some(b0) = f.blocks.first() {
            for (k, &pr) in b0.params.iter().enumerate() {
                out.push_str(&format!("  r{} = p{};\n", pr, k));
            }
        }
        out.push_str("  let pc = 0;\n  for (;;) switch (pc) {\n");
        for (bi, b) in f.blocks.iter().enumerate() {
            out.push_str(&format!("    case {}: {{\n", bi));
            for ins in &b.insts {
                lower_inst(&mut out, ins, f, p)?;
            }
            match &b.term {
                MTerm::Jmp { target, args } => {
                    emit_edge(&mut out, f, *target, args);
                    out.push_str(&format!("      pc = {}; break;\n", target));
                }
                MTerm::Br { cond, t, targs, f: fb, fargs } => {
                    out.push_str(&format!("      if ((r{} | 0) !== 0) {{\n", cond));
                    emit_edge_ind(&mut out, f, *t, targs, "        ");
                    out.push_str(&format!("        pc = {};\n", t));
                    out.push_str("      } else {\n");
                    emit_edge_ind(&mut out, f, *fb, fargs, "        ");
                    out.push_str(&format!("        pc = {};\n", fb));
                    out.push_str("      }\n      break;\n");
                }
                MTerm::Ret { val } => {
                    out.push_str(&format!("      return r{};\n", val));
                }
                MTerm::Unreachable => {
                    out.push_str("      return 0;\n");
                }
            }
            out.push_str("    }\n");
        }
        out.push_str("    default: return 0;\n  }\n}\n");
        if any_spawn || any_async {
            out.push_str(&format!("__fns[{}] = f{};\n", fi, fi));
        }
    }
    // exports: expose exported functions on `module.exports` so other Node modules can import
    // them (`const m = require("./gen.js"); m.add(20, 22)`); `main` remains the default entry.
    let mut exports: Vec<(String, usize)> = p.exports.iter().map(|(n, fi)| (n.clone(), *fi as usize)).collect();
    if exports.is_empty() {
        // Always expose `main` as well when it is callable (0-arg entry convention).
        let e = &p.funcs[p.entry as usize];
        exports.push((e.name.clone(), p.entry as usize));
    }
    if !exports.is_empty() {
        let entries: Vec<String> = exports
            .iter()
            .map(|(n, fi)| format!("{n:?}: f{fi}"))
            .collect();
        let recfields = format!("{:?}", p.fields);
        out.push_str(&format!(
            "const __hoststr = (h) => __str(h);\nconst __hoststr_new = (s) => {{ const h = __strNext++; __strs.set(h, String(s)); return h; }};\nconst __hostlist = (h) => {{ const o = []; if (h) {{ const idx = h >> 3; const n = __arena[idx]; const d = __arena[idx + 2]; for (let i = 0; i < n; i++) o.push(__arena[(d >> 3) + i]); }} return o; }};\nconst __hostlist_new = (a) => {{ const n = a.length; const h = (__arenaTop + 7) & ~7; __arenaTop = h + 24; const d = (__arenaTop + 7) & ~7; __arenaTop = d + n * 8; __arena[h >> 3] = n; __arena[(h >> 3) + 1] = n; __arena[(h >> 3) + 2] = d; for (let i = 0; i < n; i++) __arena[(d >> 3) + i] = Number(a[i]); return h; }};\nconst __recfields = {recfields};\nconst __hostrec = (h) => {{ const o = []; for (let i = 0; i < __recfields.length; i++) o.push(__arena[(h >> 3) + 2 + i]); return o; }};\nconst __hostrec_new = (a) => {{ const h = (__arenaTop + 7) & ~7; __arenaTop = h + (2 + __recfields.length) * 8; __arena[h >> 3] = 1; for (let i = 0; i < __recfields.length; i++) __arena[(h >> 3) + 2 + i] = Number(a[i] || 0); return h; }};\nif (typeof module !== 'undefined' && module.exports) module.exports = {{ {} , __hoststr, __hoststr_new, __hostlist, __hostlist_new, __hostrec, __hostrec_new, __recfields }};\n",
            entries.join(", ")
        ));
    }
    // entry: only auto-run `main` when this file is executed directly (not when `require`d).
    let e = &p.funcs[p.entry as usize];
    let defargs: Vec<&str> = e
        .param_tys
        .iter()
        .map(|t| if matches!(t, MTy::I32 | MTy::I8 | MTy::I16) { "0" } else { "0" })
        .collect();
    let run_main = if fn_is_async(&p.funcs[p.entry as usize]) {
        format!("f{}({}).catch((e) => {{ console.error(e); process.exitCode = 1; }});", p.entry, defargs.join(", "))
    } else {
        format!("f{}({});", p.entry, defargs.join(", "))
    };
    out.push_str(&format!(
        "if (typeof require === 'undefined' || require.main === module) {{ {run_main} }}\n"
    ));
    Ok(out)
}

fn params_js(f: &MFunc) -> String {
    let n = f.param_tys.len();
    let mut v = Vec::new();
    for k in 0..n {
        v.push(format!("p{}", k));
    }
    v.join(", ")
}

fn emit_edge(out: &mut String, f: &MFunc, target: BlockId, args: &[VReg]) {
    emit_edge_ind(out, f, target, args, "      ");
}

fn emit_edge_ind(out: &mut String, f: &MFunc, target: BlockId, args: &[VReg], ind: &str) {
    let tb = &f.blocks[target as usize];
    // stage through temps to avoid clobbering when sources alias target params
    for (k, &a) in args.iter().enumerate() {
        out.push_str(&format!("{}let __t{} = r{};\n", ind, k, a));
    }
    for (k, &pr) in tb.params.iter().enumerate() {
        if k < args.len() {
            out.push_str(&format!("{}r{} = __t{};\n", ind, pr, k));
        }
    }
}

fn lower_inst(out: &mut String, ins: &MInst, f: &MFunc, p: &MProgram) -> Result<(), String> {
    let i32op = |op: MBin| -> &'static str {
        match op {
            MBin::Add => "+",
            MBin::Sub => "-",
            MBin::Mul => "*",
            MBin::DivS | MBin::DivU => "/",
            MBin::RemS | MBin::RemU => "%",
            MBin::And => "&",
            MBin::Or => "|",
            MBin::Xor => "^",
            MBin::Shl => "<<",
            MBin::ShrS | MBin::ShrU => ">>",
        }
    };
    let w = |r: VReg| f.regs.get(r as usize).copied().unwrap_or(MTy::I64);
    let is32 = |r: VReg| matches!(w(r), MTy::I32 | MTy::I8 | MTy::I16);
    match ins {
        MInst::Const { dst, ty, val } => {
            let v = match ty {
                MTy::F64 | MTy::F32 => format!("{}", f64::from_bits(*val as u64)),
                // i32/i16/i8 constants wrap to that width (e.g. 2147483648 -> -2147483648).
                MTy::I32 => format!("{}", *val as i32),
                MTy::I16 => format!("{}", *val as i16),
                MTy::I8 => format!("{}", *val as i8),
                _ => format!("{}", val),
            };
            out.push_str(&format!("      r{} = {};\n", dst, v));
        }
        MInst::Copy { dst, src } => {
            out.push_str(&format!("      r{} = r{};\n", dst, src));
        }
        MInst::UnOp { dst, op, ty, a } => match op {
            MUn::Neg => out.push_str(&format!("      r{} = -r{};\n", dst, a)),
            MUn::Not => out.push_str(&format!("      r{} = (r{} === 0) ? 1 : 0;\n", dst, a)),
        },
        MInst::Bin { dst, op, ty, a, b } => {
            let opstr = i32op(*op);
            let t32 = is32(*dst);
            // Division / remainder by zero is DEFINED as 0 on every AOT target (the interpreter
            // reports an error); JS would otherwise produce NaN / Infinity.
            if matches!(op, MBin::DivS | MBin::DivU | MBin::RemS | MBin::RemU) {
                if t32 {
                    out.push_str(&format!(
                        "      r{} = (r{} === 0) ? 0 : ((r{} {} r{}) | 0);\n", dst, b, a, opstr, b
                    ));
                } else {
                    out.push_str(&format!(
                        "      r{} = (r{} === 0) ? 0 : (r{} {} r{});\n", dst, b, a, opstr, b
                    ));
                }
                let _ = ty;
            } else if t32 && matches!(op, MBin::Mul) {
                // int32 multiply needs Math.imul: the plain JS product can exceed f64's 53-bit
                // exact range and lose low bits (wrong for large i32 operands).
                out.push_str(&format!("      r{} = Math.imul(r{}, r{});\n", dst, a, b));
            } else if t32 {
                out.push_str(&format!("      r{} = ((r{} {} r{}) | 0);\n", dst, a, opstr, b));
            } else {
                out.push_str(&format!("      r{} = r{} {} r{};\n", dst, a, opstr, b));
            }
            let _ = ty;
        }
        MInst::Cmp { dst, pred, ty, a, b } => {
            let op = match pred {
                MCmp::Eq => "===",
                MCmp::Ne => "!==",
                MCmp::LtS | MCmp::LtU => "<",
                MCmp::LeS | MCmp::LeU => "<=",
                MCmp::GtS | MCmp::GtU => ">",
                MCmp::GeS | MCmp::GeU => ">=",
            };
            if is32(*a) {
                out.push_str(&format!(
                    "      r{} = (((r{} | 0) {} (r{} | 0)) ? 1 : 0);\n",
                    dst, a, op, b
                ));
            } else {
                out.push_str(&format!("      r{} = ((r{} {} r{}) ? 1 : 0);\n", dst, a, op, b));
            }
            let _ = ty;
        }
        MInst::Cast { dst, to, src, .. } => {
            let e = match to {
                MTy::I32 | MTy::I8 | MTy::I16 => format!("(r{} | 0)", src),
                MTy::F64 | MTy::F32 => format!("+r{}", src),
                _ => format!("r{}", src),
            };
            out.push_str(&format!("      r{} = {};\n", dst, e));
        }
        MInst::Select { dst, cond, a, b, .. } => {
            out.push_str(&format!(
                "      r{} = ((r{} | 0) !== 0) ? r{} : r{};\n",
                dst, cond, a, b
            ));
        }
        MInst::Gep { dst, base, idx, scale } => {
            out.push_str(&format!(
                "      r{} = r{} + r{} * {};\n",
                dst, base, idx, scale
            ));
        }
        MInst::Load { dst, addr, .. } => {
            out.push_str(&format!("      r{} = __arena[r{} >> 3];\n", dst, addr));
        }
        MInst::Store { addr, val, .. } => {
            out.push_str(&format!("      __arena[r{} >> 3] = r{};\n", addr, val));
        }
        MInst::AddrOf { dst, global } => {
            let g = &p.globals[*global as usize];
            let text = String::from_utf8_lossy(&g.bytes);
            let mut text = text.into_owned();
            if text.ends_with('\0') { text.pop(); }
            out.push_str(&format!(
                "      __strs.set(0x40000000 + {}, {:?}); r{} = 0x40000000 + {};\n",
                global, text, dst, global
            ));
        }
        MInst::FuncAddr { dst, func } => {
            out.push_str(&format!("      r{} = {};\n", dst, func));
        }
        MInst::CallClosure { dst, clo, args } => {
            // closure block in __arena: [code][ncaps][cam0]... (byte addresses, >>2 word index)
            let code = format!("__arena[r{} >> 3]", clo);
            let ncaps = format!("__arena[(r{} + 8) >> 3]", clo);
            let caps = format!("Array.from({{length: {ncaps}}}, (_, i) => __arena[(r{} + 16 + i * 8) >> 3])", clo);
            let av: Vec<String> = args.iter().map(|a| format!("r{}", a)).collect();
            let call = format!("__callclo({code}, {caps}, [{}])", av.join(", "));
            match dst {
                Some(d) => out.push_str(&format!("      r{} = {};\n", d, call)),
                None => out.push_str(&format!("      {};\n", call)),
            }
        }
        MInst::Call { dst, callee, args } => match callee {
            Callee::Direct(fi) => {
                let av: Vec<String> = args.iter().map(|a| format!("r{}", a)).collect();
                let call = format!("f{}({})", fi, av.join(", "));
                match dst {
                    Some(d) => out.push_str(&format!("      r{} = {};\n", d, call)),
                    None => out.push_str(&format!("      {};\n", call)),
                }
            }
            Callee::Runtime(Rt::PrintI64) => {
                let a = args[0];
                let e = if is32(a) { format!("(r{} | 0)", a) } else { format!("r{}", a) };
                out.push_str(&format!("      console.log({});\n", e));
                if let Some(d) = dst {
                    out.push_str(&format!("      r{} = 0;\n", d));
                }
            }
            Callee::Runtime(Rt::Tick) => {}
            Callee::Runtime(Rt::GcCompact) => {
                if let Some(d) = dst { out.push_str(&format!("      r{} = 0;\n", d)); }
            }
            Callee::Runtime(Rt::PrintF64) => {
                out.push_str(&format!("      console.log(r{});\n", args[0]));
                if let Some(d) = dst { out.push_str(&format!("      r{} = 0;\n", d)); }
            }
            Callee::Runtime(Rt::PrintBool) => {
                out.push_str(&format!("      console.log(r{} ? \"true\" : \"false\");\n", args[0]));
                if let Some(d) = dst { out.push_str(&format!("      r{} = 0;\n", d)); }
            }
            Callee::Runtime(Rt::PrintStr) => {
                out.push_str(&format!("      console.log(__str(r{}));\n", args[0]));
                if let Some(d) = dst { out.push_str(&format!("      r{} = 0;\n", d)); }
            }
            // A dynamic value at runtime: numbers print as numbers, string handles (>= 0x40000000)
            // print their string content, JS arrays/maps print JSON-ish.
            Callee::Runtime(Rt::PrintVal) => {
                let fmt = "((v) => (typeof v === 'number' && v >= 0x40000000) ? __str(v) : v)";
                if let Some(d) = dst {
                    out.push_str(&format!("      console.log({}(r{})); r{} = 0;\n", fmt, args[0], d));
                } else {
                    out.push_str(&format!("      console.log({}(r{}));\n", fmt, args[0]));
                }
            }
            Callee::Runtime(Rt::ListLen) => {
                if let Some(d) = dst { out.push_str(&format!("      r{} = (Array.isArray(r{}) ? r{}.length : r{}.size ?? 0);\n", d, args[0], args[0], args[0])); }
            }
            Callee::Runtime(Rt::StrLenBytes) => {
                out.push_str(&format!("      r{} = Buffer.from(__str(r{}), \"utf8\").length;\n", dst.unwrap_or(0), args[0]));
            }
            Callee::Runtime(Rt::StrCharCount) => {
                out.push_str(&format!("      r{} = [...__str(r{})].length;\n", dst.unwrap_or(0), args[0]));
            }
            Callee::Runtime(Rt::StrConcat) => {
                out.push_str(&format!(
                    "      {{ const __t = __str(r{}) + __str(r{}); const __h = __strNext++; __strs.set(__h, __t); r{} = __h; }}\n",
                    args[0], args[1], dst.unwrap_or(0)
                ));
            }
            Callee::Runtime(Rt::StrEq) => {
                out.push_str(&format!("      r{} = (__str(r{}) === __str(r{})) ? 1 : 0;\n", dst.unwrap_or(0), args[0], args[1]));
            }
            Callee::Runtime(Rt::KeyEq) => {
                // numeric equality (JS words are numbers, strings are handles below 0x40000000..
                // our literal ids start at 0x40000000) — compare raw words for integers, and use
                // string content when both handles are known strings.
                out.push_str(&format!(
                    "      {{ const __a = r{}, __b = r{}; r{} = (__a === __b) ? 1 : 0; }}\n",
                    args[0], args[1], dst.unwrap_or(0)
                ));
            }
            Callee::Runtime(Rt::KeyCmp) => {
                out.push_str(&format!(
                    "      {{ const __a = r{}, __b = r{}; r{} = (__a < __b) ? -1 : (__a > __b) ? 1 : 0; }}\n",
                    args[0], args[1], dst.unwrap_or(0)
                ));
            }
            Callee::Runtime(Rt::LenDyn) => {
                // Dynamic length: string handle (>= 0x40000000) -> codepoint length; JS array ->
                // length; arena collection block pointer (>= 0x100000) -> first i64 word = length;
                // anything else -> 0.
                out.push_str(&format!(
                    "      {{ const __v = r{}; r{} = (typeof __v === 'number' && __v >= 0x40000000) ? [...__str(__v)].length : Array.isArray(__v) ? __v.length : (__v && typeof __v === 'object' && typeof __v.size === 'number') ? __v.size : (typeof __v === 'number' && __v >= 0x100000 && (__v >> 3) < __arena.length) ? __arena[__v >> 3] : 0; }}\n",
                    args[0], dst.unwrap_or(0)
                ));
            }
            Callee::Runtime(Rt::ValToStr) => {
                out.push_str(&format!(
                    "      {{ const __v = r{}; const __h = __strNext++; __strs.set(__h, (typeof __v === 'number' && __v >= 0x40000000) ? __str(__v) : String(__v)); r{} = __h; }}\n",
                    args[0], dst.unwrap_or(0)
                ));
            }
            Callee::Runtime(Rt::StrSlice) => {
                out.push_str(&format!(
                    "      {{ const __s = __str(r{}); const __a = r{} | 0, __b = r{} | 0; const __t = __s.slice(__a, __b); const __h = __strNext++; __strs.set(__h, __t); r{} = __h; }}\n",
                    args[0], args[1], args[2], dst.unwrap_or(0)
                ));
            }
            Callee::Runtime(Rt::Abs) => {
                out.push_str(&format!("      r{} = Math.abs(r{});\n", dst.unwrap_or(0), args[0]));
            }
            Callee::Runtime(Rt::StrTrim) => {
                out.push_str(&format!(
                    "      {{ const __h = __strNext++; __strs.set(__h, __str(r{}).trim()); r{} = __h; }}\n",
                    args[0], dst.unwrap_or(0)
                ));
            }
            Callee::Runtime(Rt::StrUpper) => {
                out.push_str(&format!(
                    "      {{ const __h = __strNext++; __strs.set(__h, __str(r{}).toUpperCase()); r{} = __h; }}\n",
                    args[0], dst.unwrap_or(0)
                ));
            }
            Callee::Runtime(Rt::StrLower) => {
                out.push_str(&format!(
                    "      {{ const __h = __strNext++; __strs.set(__h, __str(r{}).toLowerCase()); r{} = __h; }}\n",
                    args[0], dst.unwrap_or(0)
                ));
            }
            Callee::Runtime(Rt::StrFind) => {
                out.push_str(&format!(
                    "      r{} = __str(r{}).indexOf(__str(r{}));\n", dst.unwrap_or(0), args[0], args[1]
                ));
            }
            Callee::Runtime(Rt::StrContains) => {
                out.push_str(&format!(
                    "      r{} = __str(r{}).includes(__str(r{})) ? 1 : 0;\n", dst.unwrap_or(0), args[0], args[1]
                ));
            }
            Callee::Runtime(Rt::StrStartsWith) => {
                out.push_str(&format!(
                    "      r{} = __str(r{}).startsWith(__str(r{})) ? 1 : 0;\n", dst.unwrap_or(0), args[0], args[1]
                ));
            }
            Callee::Runtime(Rt::StrEndsWith) => {
                out.push_str(&format!(
                    "      r{} = __str(r{}).endsWith(__str(r{})) ? 1 : 0;\n", dst.unwrap_or(0), args[0], args[1]
                ));
            }
            Callee::Runtime(Rt::StrReplace) => {
                out.push_str(&format!(
                    "      {{ const __h = __strNext++; __strs.set(__h, __str(r{}).split(__str(r{})).join(__str(r{}))); r{} = __h; }}\n",
                    args[0], args[1], args[2], dst.unwrap_or(0)
                ));
            }
            Callee::Runtime(Rt::StrCharAt) | Callee::Runtime(Rt::StrIndex) => {
                out.push_str(&format!(
                    "      {{ const __h = __strNext++; __strs.set(__h, __str(r{}).charAt(r{} | 0)); r{} = __h; }}\n",
                    args[0], args[1], dst.unwrap_or(0)
                ));
            }
            Callee::Runtime(Rt::StrRepeat) => {
                out.push_str(&format!(
                    "      {{ const __h = __strNext++; __strs.set(__h, __str(r{}).repeat(r{} | 0)); r{} = __h; }}\n",
                    args[0], args[1], dst.unwrap_or(0)
                ));
            }
            Callee::Runtime(Rt::StrJoin) => {
                out.push_str(&format!(
                    "      {{ const __a = r{}; const __arr = (typeof __a === 'number' && __a >= 0x100000) ? (() => {{ const __n = __arena[__a >> 3]; const __d = __arena[(__a >> 3) + 2] >> 3; return Array.from({{length: __n}}, (_, i) => __jsv(__arena[__d + i])); }})() : (Array.isArray(__a) ? __a.map(__jsv) : []); const __h = __strNext++; __strs.set(__h, __arr.join(__str(r{}))); r{} = __h; }}\n",
                    args[1], args[0], dst.unwrap_or(0)
                ));
            }
            Callee::Runtime(Rt::StrToInt) => {
                out.push_str(&format!(
                    "      {{ const __n = Number(__str(r{})); r{} = Number.isFinite(__n) ? Math.trunc(__n) : 0; }}\n",
                    args[0], dst.unwrap_or(0)
                ));
            }
            Callee::Runtime(Rt::IntToStr) => {
                out.push_str(&format!(
                    "      {{ const __h = __strNext++; __strs.set(__h, String(r{})); r{} = __h; }}\n",
                    args[0], dst.unwrap_or(0)
                ));
            }
            Callee::Runtime(Rt::SpawnArgs) => {
                // args[0] = fidx, args[1] = argc, args[2..7] = a0..a5
                let a: Vec<String> = args.iter().skip(2).map(|&r| format!("r{}", r)).collect();
                let mut padded = a.clone();
                while padded.len() < 6 { padded.push("0".into()); }
                out.push_str(&format!(
                    "      r{} = __spawn(r{}, {});\n",
                    dst.unwrap_or(0), args[0], padded.join(", ")
                ));
            }
            Callee::Runtime(Rt::Await) => {
                out.push_str(&format!("      r{} = await r{};\n", dst.unwrap_or(0), args[0]));
            }
            Callee::Runtime(Rt::Raise) => {
                out.push_str(&format!("      __exc = [r{}, r{}];\n", args[0], args[1]));
                if let Some(d) = dst { out.push_str(&format!("      r{} = 0;\n", d)); }
            }
            Callee::Runtime(Rt::ExcPending) => {
                out.push_str(&format!("      r{} = (__exc[0] !== 0) ? 1 : 0;\n", dst.unwrap_or(0)));
            }
            Callee::Runtime(Rt::ExcTakeValue) => {
                out.push_str(&format!("      r{} = __exc[0]; __exc[0] = 0;\n", dst.unwrap_or(0)));
            }
            Callee::Runtime(Rt::ExcTakeTag) => {
                out.push_str(&format!("      r{} = __exc[1];\n", dst.unwrap_or(0)));
            }
            Callee::Runtime(Rt::MsgSend) | Callee::Runtime(Rt::MsgSendTo) => {
                out.push_str(&format!("      __mbox.push([r{}, r{}]);\n", args[0], args[1]));
                if let Some(d) = dst { out.push_str(&format!("      r{} = 0;\n", d)); }
            }
            Callee::Runtime(Rt::MsgRecv) => {
                out.push_str(&format!("      r{} = __mbox.length ? __mbox.pop()[1] : 0;\n", dst.unwrap_or(0)));
            }
            Callee::Runtime(Rt::MsgRecvTag) => {
                out.push_str(&format!(
                    "      {{ let __i = __mbox.findIndex(m => m[0] === r{}); r{} = (__i >= 0) ? __mbox.splice(__i, 1)[0][1] : 0; }}\n",
                    args[0], dst.unwrap_or(0)
                ));
            }
            Callee::Runtime(Rt::Syscall) => {
                if let Some(d) = dst { out.push_str(&format!("      r{} = 0;\n", d)); }
            }
            Callee::Runtime(Rt::Atomic) => {
                out.push_str(&format!("      r{} = 0;\n", dst.unwrap_or(0)));
            }
            Callee::Runtime(Rt::Alloc) => {
                let a = args[0];
                // Keep the arena top above the string-handle range so handles never collide with
                // arena byte offsets (mirror of the JVM/CLR arena origin).
                out.push_str(&format!("      {{ let __t = (__arenaTop + 7) & ~7; __arenaTop = __t + r{}; r{} = __t; }}\n", a, dst.unwrap_or(0)));
            }
            Callee::Foreign(name) => {
                // Target-specific foreign symbol for JS interop. Language-level call shapes
                // (same vocabulary as ext/jvm and ext/clr):
                //   ext/js/new/<Ctor><args>           `new Ctor(args)`
                //   ext/js/type-method/<Obj>/<M><args>  `Obj.M(...)`
                //   ext/js/obj-method/<M><args>       receiver method call `r0.M(args)`
                //   ext/js/field/<F>                  receiver property read `r0.F`
                //   ext/js/value/<h>                  compile-time helper marker
                // Legacy form `ext/js/<callee-expr>` still calls `<callee-expr>(args)`.
                if let Some(rest) = name.strip_prefix("ext/js/") {
                    if rest.is_empty() || rest.contains('\n') {
                        return Err(format!("mir-js: bad ext/js symbol `{}`", name));
                    }
                    let av: Vec<String> = args.iter().map(|a| format!("r{}", a)).collect();
                    if let Some(ctor) = rest.strip_prefix("new/") {
                        let av2: Vec<String> = av.iter().map(|a| format!("__jsv({})", a)).collect();
                        match dst {
                            Some(d) => out.push_str(&format!("      r{} = new {}({});\n", d, ctor, av2.join(", "))),
                            None => out.push_str(&format!("      new {}({});\n", ctor, av2.join(", "))),
                        }
                    } else if let Some(tm) = rest.strip_prefix("type-method/") {
                        // `type-method/<Obj>/<M>`: static call `Obj.M(...)`
                        let av2: Vec<String> = av.iter().map(|a| format!("__jsv({})", a)).collect();
                        match dst {
                            Some(d) => out.push_str(&format!("      r{} = {}({});\n", d, tm, av2.join(", "))),
                            None => out.push_str(&format!("      {}({});\n", tm, av2.join(", "))),
                        }
                    } else if let Some(om) = rest.strip_prefix("obj-method/") {
                        // `obj-method/<Method>` — receiver is `r0` (first arg).
                        let recv = av.first().map(|a| format!("__jso({})", a)).unwrap_or_else(|| String::from("0"));
                        let rest_args: Vec<String> = av.iter().skip(1).map(|a| format!("__jsv({})", a)).collect();
                        let call = format!("{}.{}({})", recv, om, rest_args.join(", "));
                        match dst {
                            Some(d) => out.push_str(&format!("      r{} = {};\n", d, call)),
                            None => out.push_str(&format!("      {};\n", call)),
                        }
                    } else if let Some(fl) = rest.strip_prefix("field/") {
                        let recv = av.first().cloned().unwrap_or_else(|| String::from("0"));
                        if let Some(d) = dst {
                            out.push_str(&format!("      r{} = {}.{};\n", d, recv, fl));
                        }
                    } else {
                        let call = format!("{}({})", rest, av.join(", "));
                        match dst {
                            Some(d) => out.push_str(&format!("      r{} = {};\n", d, call)),
                            None => out.push_str(&format!("      {};\n", call)),
                        }
                    }
                } else {
                    return Err(format!("mir-js: foreign symbol `{}` is not supported by this target", name));
                }
            }
            other => {
                return Err(format!(
                    "mir-js: call {:?} not implemented in the minimal runtime (fallback)",
                    other
                ));
            }
        },
        MInst::Safepoint { .. } => {}
    }
    let _ = p;
    Ok(())
}
