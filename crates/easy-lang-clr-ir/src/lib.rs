//! **CLR-target IR** — a small CIL (Common Intermediate Language) assembly model that the
//! canonical `easy_lang_ir::Program` is lowered into once, then serialised to `.il` text and
//! assembled by `ilasm` into a real PE/CIL assembly. We never emit C# source and never write PE
//! bytes ourselves.
//!
//! ```text
//!   easy-lang-ir --lower_to_clr--> easy-lang-clr-ir (ClrAssembly/ClrMethod/CilOp)
//!                --to_il()-------> .il text --ilasm--> .exe / .dll (real CIL)
//! ```
#![no_std]
#![allow(dead_code)]

extern crate alloc;

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// One CIL stack-machine instruction (the i64 subset the canonical IR needs).
#[derive(Clone, Debug, PartialEq)]
pub enum CilOp {
    /// `ldc.i8 <v>` — push an int64 constant.
    LdcI8(i64),
    /// `ldc.i4 <v>` — push an int32 constant (used to re-invert a comparison result).
    LdcI4(i32),
    /// `ldarg <n>` — push the n-th method argument as int64.
    Ldarg(u16),
    /// `ldloc <n>` / `stloc <n>` (the backend uses the `.n` short forms via names).
    Ldloc(String),
    Stloc(String),
    /// `pop`
    Pop,
    /// Binary int64 arithmetic.
    Add, Sub, Mul, Div, Rem, And, Or, Xor, Shl, Shr,
    /// `neg`
    Neg,
    /// Compare two int64s -> int32 (-1/0/1): `clt` pairs are used instead in practice; here we use
    /// `ceq`/`cgt`/`clt` directly for boolean results.
    Ceq, Cgt, Clt,
    /// Branch on the int32 on the stack.
    Brtrue(String),
    Brfalse(String),
    /// Unconditional branch.
    Br(String),
    /// Label definition.
    Label(String),
    /// Call a static method: `call <ret> Class::Name(<args>)`.
    Call(String),
    /// Call a virtual/instance method: `callvirt instance <ret> Class::Name(<args>)`.
    Callvirt(String),
    /// `ldstr` + `call void [mscorlib]System.Console::WriteLine(int64)` handled by the emitter.
    /// Push a string literal (used only if we widen beyond ints).
    Ldstr(String),
    /// Return void / return a value.
    Ret,
    /// Convert int64 -> int32 (for CompareTo-free comparisons) — kept for completeness.
    ConvI4,
    /// `conv.i8` from int32.
    ConvI8,
    /// `ldsfld <field-sig>` — push a static field.
    Ldsfld(String),
    /// `stsfld <field-sig>` — pop into a static field.
    Stsfld(String),
    /// `newobj instance void <ctor-sig>` — allocate an object and run its constructor.
    Newobj(String),
    /// `box <valuetype>` — box an int64 into an object reference.
    Box(String),
    /// `unbox.any <valuetype>` — unbox an object reference to an int64.
    UnboxAny(String),
    /// `newarr int64` — allocate an int64 array of the int count on the stack.
    NewarrI8,
    /// `newarr int32` — allocate an int32[] array.
    NewarrI4,
    /// `ldelem.i4` / `stelem.i4` — int32[] element access.
    LdelemI4, StelemI4,
    /// `ldelem.i8` / `stelem.i8` — read/write an int64[] element.
    LdelemI8,
    StelemI8,
    /// `castclass <type>` — cast an `object` reference to a specific type.
    Castclass(String),
    /// `ldlen` — push the length of the array reference on the stack (as native int).
    Ldlen,
    /// `ldc.r8 <v>` — push a float64 constant.
    LdcR8(f64),
    /// float64 arithmetic + neg.
    FAdd, FSub, FMul, FDiv, FRem, FNeg,
    /// `ceq`/`cgt`/`clt` on float64 (push int32).
    Feq, Fgt, Flt,
    /// `conv.r8` / `conv.i8` — int64 <-> float64.
    ConvR8, ConvI8FromR8,
    /// `callvirt instance <ret> <method-sig>` (added for generics/instance calls).
    /// `dup` (single slot — used for strings/references, not for int64 which needs `dup2`).
    Dup,
    /// `ldnull` — push a null reference.
    Ldnull,
    /// `ldfld <field-sig>` — read an instance field (objectref on stack).
    Ldfld(String),
    /// `stfld <field-sig>` — write an instance field (objectref + value on stack).
    Stfld(String),
    /// `ldftn instance <ret> Class::M(args)` — push a managed pointer to an instance method.
    LdftnInstance(String),
    /// `bne.un <label>` — branch if the two values on the stack are not equal.
    BneUn(String),
    /// `stloc` to a named local that holds a reference (same opcode as `stloc`, distinct intent).
    Ldloca(String),
    /// `ldelem.ref` / `stelem.ref` — reference-array element access (string tables).
    LdelemRef,
    StelemRef,
    /// `newarr string` — allocate a reference array of strings.
    NewarrString,
    /// `ldc.i4.m1` / exact small int push (used by runtime helpers).
    LdcI4Const(i32),
    /// `ldc.i4.0`..`ldc.i4.8`-style short constant (rendered as `ldc.i4 <n>`).
    LdcI4S(i32),
    /// `stloc.0`-style short store/load for reference locals.
    /// `isinst <type>` — test whether the object reference on top is of the given type.
    Isinst(String),
    /// `newarr <type>` — allocate an array of the given element type (`object`, `int64`).
    Newarr(String),
}

#[derive(Clone, Debug)]
pub struct ClrMethod {
    pub name: String,
    /// `true` for `public static`; `false` for an instance method (receiver is `ldarg 0`).
    pub is_static: bool,
    /// Parameter type list, all `int64`.
    pub params: Vec<String>,
    /// Return type (`int64` or `void`).
    pub ret: String,
    pub max_stack: u16,
    /// Named locals: (name, type).
    pub locals: Vec<(String, String)>,
    pub code: Vec<CilOp>,
    pub entry: bool,
}

#[derive(Clone, Debug)]
pub struct ClrAssembly {
    pub name: String,
    /// extra `.assembly extern` references (beyond mscorlib), e.g. System.Core for LINQ
    pub externs: Vec<String>,
    pub methods: Vec<ClrMethod>,
    /// Static fields on the class: `(name, type)`. Used by exception state shared across methods.
    pub static_fields: Vec<(String, String)>,
    /// Instance fields on the class: `(name, type)`. Used to carry a task between spawn and its
    /// worker thread's `Run()`.
    pub instance_fields: Vec<(String, String)>,
}

impl ClrAssembly {
    /// Serialise to CIL `.il` assembly text (assembled by `ilasm`).
    pub fn to_il(&self) -> String {
        let mut out = String::new();
        out.push_str(".assembly extern mscorlib {}\n");
        for e in &self.externs { out.push_str(e); if !e.ends_with('\n') { out.push('\n'); } }
        out.push_str(&format!(".assembly {} {{}}\n", self.name));
        out.push_str(&format!(
            ".class public auto ansi {} extends [mscorlib]System.Object {{\n",
            self.name
        ));
        for (n, t) in &self.static_fields {
            out.push_str(&format!("  .field public static {} {}\n", t, n));
        }
        for (n, t) in &self.instance_fields {
            out.push_str(&format!("  .field public {} {}\n", t, n));
        }
        for m in &self.methods {
            let params = m.params.join(", ");
            let kw = if m.is_static { "public static" } else { "public" };
            out.push_str(&format!(
                "  .method {} {} {}({}) cil managed {{\n",
                kw, m.ret, m.name, params
            ));
            if m.entry {
                out.push_str("    .entrypoint\n");
            }
            out.push_str(&format!("    .maxstack {}\n", m.max_stack));
            if !m.locals.is_empty() {
                out.push_str("    .locals init (\n");
                let decls: Vec<String> = m
                    .locals
                    .iter()
                    .map(|(n, t)| format!("{} {}", t, n))
                    .collect();
                out.push_str(&format!("      {}\n", decls.join(",\n      ")));
                out.push_str("    )\n");
            }
            for op in &m.code {
                out.push_str("    ");
                out.push_str(&cil_op(op));
                out.push('\n');
            }
            out.push_str("  }\n");
        }
        out.push_str("}\n");
        out
    }
}

fn cil_op(op: &CilOp) -> String {
    match op {
        CilOp::LdcI8(v) => format!("ldc.i8 {v}"),
        CilOp::LdcI4(v) => format!("ldc.i4 {v}"),
        CilOp::Ldarg(n) => format!("ldarg {n}"),
        CilOp::Ldloc(n) => format!("ldloc {n}"),
        CilOp::Stloc(n) => format!("stloc {n}"),
        CilOp::Pop => "pop".to_string(),
        CilOp::Add => "add".to_string(),
        CilOp::Sub => "sub".to_string(),
        CilOp::Mul => "mul".to_string(),
        CilOp::Div => "div".to_string(),
        CilOp::Rem => "rem".to_string(),
        CilOp::And => "and".to_string(),
        CilOp::Or => "or".to_string(),
        CilOp::Xor => "xor".to_string(),
        CilOp::Shl => "shl".to_string(),
        CilOp::Shr => "shr".to_string(),
        CilOp::Neg => "neg".to_string(),
        CilOp::Ceq => "ceq".to_string(),
        CilOp::Cgt => "cgt".to_string(),
        CilOp::Clt => "clt".to_string(),
        CilOp::Brtrue(l) => format!("brtrue {l}"),
        CilOp::Brfalse(l) => format!("brfalse {l}"),
        CilOp::Br(l) => format!("br {l}"),
        CilOp::Label(l) => format!("{l}:"),
        CilOp::Call(sig) => format!("call {sig}"),
        CilOp::Callvirt(sig) => format!("callvirt instance {sig}"),
        CilOp::Ldstr(s) => {
            let esc = s.replace('\\', "\\\\").replace('"', "\\\"");
            format!("ldstr \"{esc}\"")
        }
        CilOp::Ret => "ret".to_string(),
        CilOp::ConvI4 => "conv.i4".to_string(),
        CilOp::ConvI8 => "conv.i8".to_string(),
        CilOp::Ldsfld(sig) => format!("ldsfld {sig}"),
        CilOp::Stsfld(sig) => format!("stsfld {sig}"),
        CilOp::Newobj(sig) => format!("newobj instance void {sig}"),
        CilOp::Box(t) => format!("box {t}"),
        CilOp::UnboxAny(t) => format!("unbox.any {t}"),
        CilOp::NewarrI8 => "newarr int64".to_string(),
        CilOp::NewarrI4 => "newarr int32".to_string(),
        CilOp::LdelemI4 => "ldelem.i4".to_string(),
        CilOp::StelemI4 => "stelem.i4".to_string(),
        CilOp::LdelemI8 => "ldelem.i8".to_string(),
        CilOp::StelemI8 => "stelem.i8".to_string(),
        CilOp::LdelemRef => "ldelem.ref".to_string(),
        CilOp::StelemRef => "stelem.ref".to_string(),
        CilOp::NewarrString => "newarr string".to_string(),
        CilOp::LdcI4Const(v) => format!("ldc.i4 {}", v),
        CilOp::LdcI4S(v) => format!("ldc.i4 {}", v),
        CilOp::Isinst(t) => format!("isinst {t}"),
        CilOp::Newarr(t) => format!("newarr {t}"),
        CilOp::Castclass(t) => format!("castclass {t}"),
        CilOp::Ldlen => "ldlen".to_string(),
        CilOp::LdcR8(v) => format!("ldc.r8 {v}"),
        CilOp::FAdd => "add".to_string(),
        CilOp::FSub => "sub".to_string(),
        CilOp::FMul => "mul".to_string(),
        CilOp::FDiv => "div".to_string(),
        CilOp::FRem => "rem".to_string(),
        CilOp::FNeg => "neg".to_string(),
        CilOp::Feq => "ceq".to_string(),
        CilOp::Fgt => "cgt".to_string(),
        CilOp::Flt => "clt".to_string(),
        CilOp::ConvR8 => "conv.r8".to_string(),
        CilOp::ConvI8FromR8 => "conv.i8".to_string(),
        CilOp::Dup => "dup".to_string(),
        CilOp::Ldnull => "ldnull".to_string(),
        CilOp::Ldfld(sig) => format!("ldfld {sig}"),
        CilOp::Stfld(sig) => format!("stfld {sig}"),
        CilOp::LdftnInstance(sig) => format!("ldftn {sig}"),
        CilOp::BneUn(l) => format!("bne.un {l}"),
        CilOp::Ldloca(name) => format!("ldloca {name}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emits_hello_il() {
        let a = ClrAssembly {
            name: "P".into(), externs: vec![],
            static_fields: alloc::vec![],
            instance_fields: alloc::vec![],
            methods: alloc::vec![ClrMethod {
                name: "Main".into(),
                is_static: true,
                params: alloc::vec![],
                ret: "void".into(),
                max_stack: 2,
                locals: alloc::vec![],
                code: alloc::vec![
                    CilOp::LdcI8(42),
                    CilOp::Call("[mscorlib]System.Console::WriteLine(int64)".into()),
                    CilOp::Ret,
                ],
                entry: true,
            }],
        };
        let il = a.to_il();
        assert!(il.contains(".assembly P {}"));
        assert!(il.contains(".entrypoint"));
        assert!(il.contains("ldc.i8 42"));
        assert!(il.contains("System.Console::WriteLine(int64)"));
    }
}
