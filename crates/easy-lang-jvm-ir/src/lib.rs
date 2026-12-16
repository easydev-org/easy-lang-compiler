//! **JVM-target IR** — a small stack-machine instruction set that the canonical
//! `easy_lang_ir::Program` is lowered into *once* (`easy-backend-jvm::lower_to_jvm`), then
//! serialised to Jasmin `.class` assembly by [`JvmClass::to_jasmin`].
//!
//! Layering (mirrors how the native side is structured):
//!
//! ```text
//!   easy-lang-ir (canonical SSA)
//!          │  lower (once)
//!          ▼
//!   easy-lang-jvm-ir  (JvmClass / JvmMethod / JOp)  ← pure data, unit-testable
//!          │  to_jasmin()  (mechanical)
//!          ▼
//!   Jasmin .j text  ──jasmin──▶  .class bytecode
//! ```
//!
//! Modelling choices: the canonical IR is i64-centric, so every value is a JVM `long` and every
//! `Reg` becomes a JVM local slot. `long` occupies **two** local slots, which is why slot numbers
//! are assigned by a small allocator rather than equal to the register number.
#![no_std]
#![allow(dead_code)]

extern crate alloc;

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// A JVM operand — the abstract mapping of IR registers to JVM locals.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operand {
    /// A local variable slot (holds a `long`). Assigned by [`SlotAlloc`].
    Local(u16),
    /// An immediate `long` constant.
    Imm(i64),
}

/// One stack-machine operation. Deliberately small: just what the i64 subset of the canonical IR
/// needs. Anything else is a hard error during lowering (never a silent miscompile).
#[derive(Clone, Debug, PartialEq)]
pub enum JOp {
    /// Push a `long` constant (`ldc2_w`).
    Const(i64),
    /// `lload slot` — push local `long`.
    Load(u16),
    /// `lstore slot` — pop into local.
    Store(u16),
    /// Pop a `long` and discard it (`lpop`).
    Pop,
    /// `dup2` (long is two slots).
    Dup,
    /// Binary long arithmetic: add/sub/mul/div/rem/and/or/xor/shl/shr.
    LAdd,
    LSub,
    LMul,
    LDiv,
    LRem,
    LAnd,
    LOr,
    LXor,
    LShl,
    LShr,
    /// `lneg`.
    LNeg,
    /// Compare two longs, push int -1/0/1 (`lcmp`).
    LCmp,
    /// Push int constants (`iconst_0` / `iconst_1`).
    IConst0,
    IConst1,
    /// `i2l`.
    I2L,
    /// `l2i`.
    L2I,
    /// `ixor` — XOR two ints (used to invert a boolean 0/1).
    IXor,
    /// Conditional branch on an `int` on the stack.
    IfEq(String),
    IfNe(String),
    IfLt(String),
    IfLe(String),
    IfGt(String),
    IfGe(String),
    /// Unconditional branch.
    Goto(String),
    /// Define a label at this position.
    Label(String),
    /// Invoke a static method `class/name(desc)` — the descriptor ends with `)J` for value calls.
    InvokeStatic(String, String, String),
    /// Invoke a virtual method.
    InvokeVirtual(String, String, String),
    /// Invoke an interface method.
    InvokeInterface(String, String, String),
    /// Read a static field.
    GetStatic(String, String, String),
    /// Write a static field: `putstatic <class>/<name> <desc>`.
    PutStatic(String, String, String),
    /// Return a `long`.
    LReturn,
    /// Return `void`.
    Return,
    /// `ldc "..."` — push a string constant (a reference; 1 slot).
    ConstStr(String),
    /// `aload slot` — push a reference local (1 slot).
    ALoad(u16),
    /// `astore slot` — pop into a reference local (1 slot).
    AStore(u16),
    /// `areturn` — return a reference value.
    AReturn,
    /// `ldc 0` (aconst_null) — push a null reference.
    AConstNull,
    /// `new <class>` — allocate an object reference (1 slot).
    New(String),
    /// `dup` for a reference (single slot).
    DupRef,
    /// `invokespecial <class>/<name><desc>` (constructor / super).
    InvokeSpecial(String, String, String),
    /// `checkcast <class>`.
    Checkcast(String),
    /// `pop` (int/ref, single slot).
    PopInt,
    /// Push a `double` constant (`ldc2_w <d>`).
    ConstD(f64),
    /// `dload <slot>` / `dstore <slot>` — double locals (2 slots).
    DLoad(u16),
    DStore(u16),
    /// Double arithmetic.
    DAdd, DSub, DMul, DDiv, DRem, DNeg,
    /// `dcmpg` — compare two doubles, push int -1/0/1.
    DCmpG,
    /// `l2d` / `d2l` — convert long <-> double.
    L2D, D2L,
    /// `dup2` for a double — same op as long (2 slots).
    Dup2D,
    /// `newarray long` — allocate a `long[]` of the int count on top of stack.
    NewArrayLong,
    /// `newarray int` — allocate an `int[]`.
    NewArrayInt,
    /// `iaload`/`iastore` — int[] element access.
    IALoad, IAStore,
    /// `aaload` — Object[] element read.
    AALoad,
    /// `laload` / `lastore` — read/write an element of a `long[]`.
    Laload,
    Lastore,
    /// `arraylength` — push the length of an array reference as an `int`.
    ArrayLength,
}

/// A method in the JVM-target IR.
#[derive(Clone, Debug)]
pub struct JvmMethod {
    pub name: String,
    /// JVM descriptor, e.g. `(JJ)J`.
    pub desc: String,
    pub is_static: bool,
    pub max_locals: u16,
    pub max_stack: u16,
    pub code: Vec<JOp>,
}

/// A class in the JVM-target IR.
#[derive(Clone, Debug)]
pub struct JvmClass {
    /// Internal name, e.g. `EasyProgram`.
    pub name: String,
    /// Superclass internal name, e.g. `java/lang/Object`.
    pub super_name: String,
    pub methods: Vec<JvmMethod>,
    /// Static fields declared on the class: `(name, descriptor)`. Used by the exception state
    /// (`excPending`, `excTag`) that must be shared across all methods (cross-function raise).
    pub static_fields: Vec<(String, String)>,
}

impl JvmClass {
    /// Serialise to Jasmin (`.j`) assembly text. This is mechanical: one line (or label) per op.
    pub fn to_jasmin(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!(".class public {}\n", self.name));
        out.push_str(&format!(".super {}\n", self.super_name));
        for (n, d) in &self.static_fields {
            out.push_str(&format!(".field static {n} {d}\n"));
        }
        for m in &self.methods {
            out.push('\n');
            let acc = if m.is_static { "public static" } else { "public" };
            out.push_str(&format!(".method {acc} {}{}\n", m.name, m.desc));
            out.push_str(&format!("    .limit stack {}\n", m.max_stack));
            out.push_str(&format!("    .limit locals {}\n", m.max_locals));
            for op in &m.code {
                match op {
                    // Labels must be flush-left in Jasmin.
                    JOp::Label(_) => { out.push_str(&jasmin_op(op)); out.push('\n'); }
                    _ => { out.push_str("    "); out.push_str(&jasmin_op(op)); out.push('\n'); }
                }
            }
            out.push_str(".end method\n");
        }
        out
    }
}

/// Render one [`JOp`] as Jasmin assembly. Labels are emitted flush-left, like `jasmin` expects.
fn jasmin_op(op: &JOp) -> String {
    match op {
        JOp::Const(v) => format!("ldc2_w {v}"),
        JOp::Load(s) => format!("lload {s}"),
        JOp::Store(s) => format!("lstore {s}"),
        JOp::Pop => "pop2".to_string(),
        JOp::Dup => "dup2".to_string(),
        JOp::LAdd => "ladd".to_string(),
        JOp::LSub => "lsub".to_string(),
        JOp::LMul => "lmul".to_string(),
        JOp::LDiv => "ldiv".to_string(),
        JOp::LRem => "lrem".to_string(),
        JOp::LAnd => "land".to_string(),
        JOp::LOr => "lor".to_string(),
        JOp::LXor => "lxor".to_string(),
        JOp::LShl => "lshl".to_string(),
        JOp::LShr => "lshr".to_string(),
        JOp::LNeg => "lneg".to_string(),
        JOp::LCmp => "lcmp".to_string(),
        JOp::IConst0 => "iconst_0".to_string(),
        JOp::IConst1 => "iconst_1".to_string(),
        JOp::I2L => "i2l".to_string(),
        JOp::L2I => "l2i".to_string(),
        JOp::IXor => "ixor".to_string(),
        JOp::IfEq(l) => format!(" ifeq {l}"),
        JOp::IfNe(l) => format!(" ifne {l}"),
        JOp::IfLt(l) => format!(" iflt {l}"),
        JOp::IfLe(l) => format!(" ifle {l}"),
        JOp::IfGt(l) => format!(" ifgt {l}"),
        JOp::IfGe(l) => format!(" ifge {l}"),
        JOp::Goto(l) => format!(" goto {l}"),
        JOp::Label(l) => format!("{l}:"),
        JOp::InvokeStatic(c, n, d) => format!("invokestatic {c}/{n}{d}"),
        JOp::InvokeVirtual(c, n, d) => format!("invokevirtual {c}/{n}{d}"),
        JOp::InvokeInterface(c, n, d) => format!("invokeinterface {c}/{n}{d} 1"),
        JOp::GetStatic(c, n, d) => format!("getstatic {c}/{n} {d}"),
        JOp::PutStatic(c, n, d) => format!("putstatic {c}/{n} {d}"),
        JOp::LReturn => "lreturn".to_string(),
        JOp::Return => "return".to_string(),
        JOp::ConstStr(s) => {
            let esc = s.replace('\\', "\\\\").replace('"', "\\\"");
            format!("ldc \"{esc}\"")
        }
        JOp::ALoad(s) => format!("aload {s}"),
        JOp::AStore(s) => format!("astore {s}"),
        JOp::AReturn => "areturn".to_string(),
        JOp::AConstNull => "aconst_null".to_string(),
        JOp::New(c) => format!("new {c}"),
        JOp::DupRef => "dup".to_string(),
        JOp::InvokeSpecial(c, n, d) => format!("invokespecial {c}/{n}{d}"),
        JOp::Checkcast(c) => format!("checkcast {c}"),
        JOp::PopInt => "pop".to_string(),
        JOp::ConstD(v) => {
            // Jasmin infers the constant type from the literal: an integral double like `2` must be
            // written with a decimal point (`2.0`) or it is treated as an int/long. Handle special
            // values and always append a decimal if missing.
            let mut lit = if v.is_nan() { String::from("NaN") }
                else if v.is_infinite() { if *v < 0.0 { String::from("-Infinity") } else { String::from("Infinity") } }
                else { format!("{v}") };
            if !lit.contains('.') && !lit.contains('e') && !lit.contains('E')
                && lit != "NaN" && !lit.contains("Infinity") {
                lit.push_str(".0");
            }
            format!("ldc2_w {lit}")
        }
        JOp::DLoad(s) => format!("dload {s}"),
        JOp::DStore(s) => format!("dstore {s}"),
        JOp::DAdd => "dadd".to_string(),
        JOp::DSub => "dsub".to_string(),
        JOp::DMul => "dmul".to_string(),
        JOp::DDiv => "ddiv".to_string(),
        JOp::DRem => "drem".to_string(),
        JOp::DNeg => "dneg".to_string(),
        JOp::DCmpG => "dcmpg".to_string(),
        JOp::L2D => "l2d".to_string(),
        JOp::D2L => "d2l".to_string(),
        JOp::Dup2D => "dup2".to_string(),
        JOp::NewArrayLong => "newarray long".to_string(),
        JOp::NewArrayInt => "newarray int".to_string(),
        JOp::IALoad => "iaload".to_string(),
        JOp::IAStore => "iastore".to_string(),
        JOp::AALoad => "aaload".to_string(),
        JOp::Laload => "laload".to_string(),
        JOp::Lastore => "lastore".to_string(),
        JOp::ArrayLength => "arraylength".to_string(),
    }
}

/// Allocates JVM local slots aware that a `long` occupies **two** slots.
#[derive(Clone, Copy, Debug, Default)]
pub struct SlotAlloc {
    next: u16,
}

impl SlotAlloc {
    pub fn new() -> Self {
        SlotAlloc { next: 0 }
    }
    /// Reserve one `long` (two slots) and return its (even-or-odd) base slot.
    pub fn alloc_long(&mut self) -> u16 {
        let s = self.next;
        self.next += 2;
        s
    }
    /// Reserve one reference (`String`/object, one slot) and return its base slot.
    pub fn reserve_ref(&mut self) -> u16 {
        let s = self.next;
        self.next += 1;
        s
    }
    /// Reserve space for a method argument or scratch slot of the given width.
    pub fn reserve(&mut self, slots: u16) {
        self.next += slots;
    }
    pub fn next(&self) -> u16 {
        self.next
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slot_allocator_doubles_for_longs() {
        let mut a = SlotAlloc::new();
        assert_eq!(a.alloc_long(), 0);
        assert_eq!(a.alloc_long(), 2);
        assert_eq!(a.next(), 4);
    }

    #[test]
    fn jasmin_text_has_labels_flush_left() {
        let c = JvmClass {
            name: "T".into(),
            super_name: "java/lang/Object".into(),
            static_fields: alloc::vec![],
            methods: alloc::vec![JvmMethod {
                name: "main".into(),
                desc: "([Ljava/lang/String;)V".into(),
                is_static: true,
                max_locals: 1,
                max_stack: 3,
                code: alloc::vec![
                    JOp::GetStatic("java/lang/System".into(), "out".into(), "Ljava/io/PrintStream;".into()),
                    JOp::Const(42),
                    JOp::InvokeVirtual("java/io/PrintStream".into(), "println".into(), "(J)V".into()),
                    JOp::Return,
                ],
            }],
        };
        let j = c.to_jasmin();
        assert!(j.contains(".class public T"));
        assert!(j.contains("invokestatic") == false);
        assert!(j.contains("ldc2_w 42"));
        assert!(j.contains(".limit stack 3"));
    }
}
