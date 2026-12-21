//! JVM class-file **generic signature** extraction (JVMS 4.7.9.1).
//!
//! The bytecode `descriptor` is erased (`Stream`, `Collector`, `Object`), but the class-file
//! `Signature` attribute keeps the full generic type: type parameters, wildcards (`? super T`,
//! `? extends R`), and nested parameterized types. This crate parses `.class` bytes into a small
//! generic type model that the frontend semantic layer (and LSP) can use for type inference, e.g.
//! `Stream.map` = `<R> Stream<R> map(Function<? super T, ? extends R>)`.
#![forbid(unsafe_code)]

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TypeRef {
    Primitive(char),
    Void,
    /// `java.util.stream.Stream<R>`: internal name with dots, type arguments.
    Class { name: String, args: Vec<TypeArg> },
    TypeVar(String),
    Array(Box<TypeRef>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TypeArg {
    Type(TypeRef),
    /// `? extends X`
    Extends(TypeRef),
    /// `? super X`
    Super(TypeRef),
    /// `?`
    Unbounded,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TypeParam {
    pub name: String,
    pub bounds: Vec<TypeRef>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MethodSig {
    pub name: String,
    pub descriptor: String,
    pub static_method: bool,
    pub abstract_method: bool,
    pub type_params: Vec<TypeParam>,
    pub params: Vec<TypeRef>,
    pub ret: TypeRef,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClassSig {
    /// Internal name with dots, e.g. `java.util.stream.Stream`.
    pub name: String,
    pub type_params: Vec<TypeParam>,
    pub super_class: Option<TypeRef>,
    pub interfaces: Vec<TypeRef>,
    pub methods: Vec<MethodSig>,
    pub fields: Vec<(String, String, TypeRef)>,
}

// ---------------------------------------------------------------------------------------------
// Class-file reader
// ---------------------------------------------------------------------------------------------
struct Reader<'a> {
    b: &'a [u8],
    p: usize,
}
impl<'a> Reader<'a> {
    fn new(b: &'a [u8]) -> Self {
        Reader { b, p: 0 }
    }
    fn u1(&mut self) -> Result<u8, String> {
        let v = *self.b.get(self.p).ok_or("eof")?;
        self.p += 1;
        Ok(v)
    }
    fn u2(&mut self) -> Result<u16, String> {
        Ok(((self.u1()? as u16) << 8) | self.u1()? as u16)
    }
    fn u4(&mut self) -> Result<u32, String> {
        Ok(((self.u2()? as u32) << 16) | self.u2()? as u32)
    }
    fn bytes(&mut self, n: usize) -> Result<&'a [u8], String> {
        let end = self.p.checked_add(n).ok_or("overflow")?;
        let s = self.b.get(self.p..end).ok_or("eof")?;
        self.p = end;
        Ok(s)
    }
}

fn parse_cp_strings(r: &mut Reader) -> Result<(Vec<String>, Vec<u16>), String> {
    let n = r.u2()? as usize;
    let mut utf8: Vec<String> = vec![String::new(); n];
    let mut class_name_idx: Vec<u16> = vec![0; n];
    let mut i = 1usize;
    while i < n {
        let tag = r.u1()?;
        match tag {
            1 => {
                let len = r.u2()? as usize;
                let s = r.bytes(len)?;
                utf8[i] = String::from_utf8_lossy(s).into_owned();
            }
            7 => {
                class_name_idx[i] = r.u2()?;
            }
            3 | 4 => {
                r.bytes(4)?;
            }
            5 | 6 => {
                r.bytes(8)?;
                i += 1;
            }
            8 | 16 | 19 | 20 => {
                r.bytes(2)?;
            }
            9 | 10 | 11 | 12 | 17 | 18 => {
                r.bytes(4)?;
            }
            15 => {
                r.bytes(3)?;
            }
            _ => return Err(format!("bad constant pool tag {tag}")),
        }
        i += 1;
    }
    Ok((utf8, class_name_idx))
}

// ---------------------------------------------------------------------------------------------
// Signature grammar (JVMS 4.7.9.1)
// ---------------------------------------------------------------------------------------------
struct SigParser<'a> {
    s: &'a [u8],
    p: usize,
}
impl<'a> SigParser<'a> {
    fn new(s: &'a str) -> Self {
        SigParser { s: s.as_bytes(), p: 0 }
    }
    fn peek(&self) -> Option<u8> {
        self.s.get(self.p).copied()
    }
    fn bump(&mut self) -> Option<u8> {
        let c = self.peek()?;
        self.p += 1;
        Some(c)
    }
    fn eat(&mut self, c: u8) -> Result<(), String> {
        if self.bump() == Some(c) {
            Ok(())
        } else {
            Err(format!("expected '{}' at byte {}", c as char, self.p))
        }
    }
    fn ident(&mut self) -> Result<String, String> {
        let start = self.p;
        while let Some(c) = self.peek() {
            if matches!(c, b'/' | b';' | b'<' | b'>' | b':' | b'.' | b'[') {
                break;
            }
            self.p += 1;
        }
        if self.p == start {
            return Err(format!("empty identifier at byte {}", self.p));
        }
        Ok(String::from_utf8_lossy(&self.s[start..self.p]).into_owned())
    }
    fn type_params(&mut self) -> Result<Vec<TypeParam>, String> {
        let mut out = Vec::new();
        if self.peek() != Some(b'<') {
            return Ok(out);
        }
        self.bump();
        while self.peek() != Some(b'>') {
            let name = self.ident()?;
            self.eat(b':')?;
            let mut bounds = Vec::new();
            if self.peek() != Some(b':') {
                bounds.push(self.field_type()?);
            }
            while self.peek() == Some(b':') {
                self.bump();
                bounds.push(self.field_type()?);
            }
            out.push(TypeParam { name, bounds });
        }
        self.eat(b'>')?;
        Ok(out)
    }
    fn field_type(&mut self) -> Result<TypeRef, String> {
        match self.peek() {
            Some(b'L') => self.class_type(),
            Some(b'T') => {
                self.bump();
                let n = self.ident()?;
                self.eat(b';')?;
                Ok(TypeRef::TypeVar(n))
            }
            Some(b'[') => {
                self.bump();
                Ok(TypeRef::Array(Box::new(self.field_type()?)))
            }
            Some(c) if b"BCDFIJSZ".contains(&c) => {
                self.bump();
                Ok(TypeRef::Primitive(c as char))
            }
            other => Err(format!("bad field type {:?} at byte {}", other.map(|x| x as char), self.p)),
        }
    }
    fn class_name(&mut self) -> Result<String, String> {
        // Read a qualified class name up to one of `<`, `;`, `.`; `/` segments become `.`.
        let start = self.p;
        while let Some(c) = self.peek() {
            if matches!(c, b'<' | b';' | b'.') {
                break;
            }
            self.p += 1;
        }
        if self.p == start {
            return Err(format!("empty class name at byte {}", self.p));
        }
        Ok(String::from_utf8_lossy(&self.s[start..self.p]).replace('/', "."))
    }
    fn class_type(&mut self) -> Result<TypeRef, String> {
        self.eat(b'L')?;
        let name = self.class_name()?;
        let mut args = Vec::new();
        if self.peek() == Some(b'<') {
            self.bump();
            while self.peek() != Some(b'>') {
                args.push(match self.peek() {
                    Some(b'*') => {
                        self.bump();
                        TypeArg::Unbounded
                    }
                    Some(b'+') => {
                        self.bump();
                        TypeArg::Extends(self.field_type()?)
                    }
                    Some(b'-') => {
                        self.bump();
                        TypeArg::Super(self.field_type()?)
                    }
                    _ => TypeArg::Type(self.field_type()?),
                });
            }
            self.eat(b'>')?;
        }
        // Nested generic owner: `LOuter<TT;>.Inner<TU;>;` — keep the outer args on the inner name.
        if self.peek() == Some(b'.') && !args.is_empty() {
            let outer_suffix = format!("<{}>", fmt_args(&args));
            self.bump();
            let mut i = 0usize;
            let head = &self.s[self.p..];
            while i < head.len() && !matches!(head[i], b';' | b'<' | b'.') {
                i += 1;
            }
            let seg = String::from_utf8_lossy(&head[..i]).into_owned();
            self.p += i;
            let combined = format!("{}{}${}", name, outer_suffix, seg);
            let mut inner_args = Vec::new();
            if self.peek() == Some(b'<') {
                self.bump();
                while self.peek() != Some(b'>') {
                    inner_args.push(match self.peek() {
                        Some(b'*') => {
                            self.bump();
                            TypeArg::Unbounded
                        }
                        Some(b'+') => {
                            self.bump();
                            TypeArg::Extends(self.field_type()?)
                        }
                        Some(b'-') => {
                            self.bump();
                            TypeArg::Super(self.field_type()?)
                        }
                        _ => TypeArg::Type(self.field_type()?),
                    });
                }
                self.eat(b'>')?;
            }
            self.eat(b';')?;
            return Ok(TypeRef::Class { name: combined, args: inner_args });
        }
        self.eat(b';')?;
        Ok(TypeRef::Class { name, args })
    }
    fn method(&mut self) -> Result<(Vec<TypeParam>, Vec<TypeRef>, TypeRef), String> {
        let tps = self.type_params()?;
        self.eat(b'(')?;
        let mut params = Vec::new();
        while self.peek() != Some(b')') {
            params.push(self.field_type()?);
        }
        self.eat(b')')?;
        let ret = if self.peek() == Some(b'V') {
            self.bump();
            TypeRef::Void
        } else {
            self.field_type()?
        };
        Ok((tps, params, ret))
    }
}

/// Human-readable rendering (used in tests and host-side debug output).
fn fmt_args(args: &[TypeArg]) -> String {
    args.iter().map(fmt_arg).collect::<Vec<_>>().join(",")
}
fn fmt_arg(a: &TypeArg) -> String {
    match a {
        TypeArg::Type(t) => fmt_type(t),
        TypeArg::Extends(t) => format!("? extends {}", fmt_type(t)),
        TypeArg::Super(t) => format!("? super {}", fmt_type(t)),
        TypeArg::Unbounded => String::from("?"),
    }
}
pub fn fmt_type(t: &TypeRef) -> String {
    match t {
        TypeRef::Primitive(c) => match c {
            'Z' => String::from("boolean"),
            'B' => String::from("byte"),
            'C' => String::from("char"),
            'S' => String::from("short"),
            'I' => String::from("int"),
            'J' => String::from("long"),
            'F' => String::from("float"),
            'D' => String::from("double"),
            other => other.to_string(),
        },
        TypeRef::Void => String::from("void"),
        TypeRef::TypeVar(n) => n.clone(),
        TypeRef::Array(e) => format!("{}[]", fmt_type(e)),
        TypeRef::Class { name, args } => {
            if args.is_empty() {
                name.clone()
            } else {
                format!("{}<{}>", name, fmt_args(args))
            }
        }
    }
}

/// Parse a method generic signature string.
pub fn parse_method_signature(sig: &str) -> Result<(Vec<TypeParam>, Vec<TypeRef>, TypeRef), String> {
    let mut p = SigParser::new(sig);
    let r = p.method()?;
    if p.p != p.s.len() {
        return Err(format!("trailing signature bytes at byte {}", p.p));
    }
    Ok(r)
}

/// Parse a class generic signature string: `<T:...>SuperClass;Interface;...`
pub fn parse_class_signature(sig: &str) -> Result<(Vec<TypeParam>, Option<TypeRef>, Vec<TypeRef>), String> {
    let mut p = SigParser::new(sig);
    let tps = p.type_params()?;
    let sup = if p.p < p.s.len() { Some(p.field_type()?) } else { None };
    let mut ifaces = Vec::new();
    while p.p < p.s.len() {
        ifaces.push(p.field_type()?);
    }
    Ok((tps, sup, ifaces))
}

// ---------------------------------------------------------------------------------------------
// Descriptor fallback (when an element has no Signature attribute)
// ---------------------------------------------------------------------------------------------
fn desc_one(b: &[u8], p: &mut usize) -> TypeRef {
    match b.get(*p).copied().unwrap_or(b'V') {
        b'V' => {
            *p += 1;
            TypeRef::Void
        }
        c if b"BCDFIJSZ".contains(&c) => {
            *p += 1;
            TypeRef::Primitive(c as char)
        }
        b'L' => {
            *p += 1;
            let s = *p;
            while *p < b.len() && b[*p] != b';' {
                *p += 1;
            }
            let n = String::from_utf8_lossy(&b[s..*p]).replace('/', ".");
            if *p < b.len() {
                *p += 1;
            }
            TypeRef::Class { name: n, args: Vec::new() }
        }
        b'[' => {
            *p += 1;
            TypeRef::Array(Box::new(desc_one(b, p)))
        }
        _ => {
            *p += 1;
            TypeRef::Void
        }
    }
}
pub fn desc_params(d: &str) -> Vec<TypeRef> {
    let Some(lp) = d.find('(') else { return Vec::new() };
    let Some(rp) = d.rfind(')') else { return Vec::new() };
    let b = d[lp + 1..rp].as_bytes();
    let mut p = 0usize;
    let mut out = Vec::new();
    while p < b.len() {
        out.push(desc_one(b, &mut p));
    }
    out
}
pub fn desc_ret(d: &str) -> TypeRef {
    let Some(rp) = d.rfind(')') else { return TypeRef::Void };
    let b = d[rp + 1..].as_bytes();
    let mut p = 0usize;
    desc_one(b, &mut p)
}

// ---------------------------------------------------------------------------------------------
// Class file extraction
// ---------------------------------------------------------------------------------------------
fn attr_vec(attrs: &[(String, Vec<u8>)], name: &str) -> Option<Vec<u8>> {
    attrs.iter().find(|(n, _)| n == name).map(|(_, v)| v.clone())
}

/// Extract generic signatures from a `.class` file's bytes.
pub fn extract(bytes: &[u8]) -> Result<ClassSig, String> {
    let mut r = Reader::new(bytes);
    if r.u4()? != 0xCAFEBABE {
        return Err(String::from("not a class file (bad magic)"));
    }
    let _minor = r.u2()?;
    let _major = r.u2()?;
    let (utf8, class_idx) = parse_cp_strings(&mut r)?;
    let ustr = |i: u16| -> String { utf8.get(i as usize).cloned().unwrap_or_default() };
    let cname = |i: u16| -> String {
        let ni = class_idx.get(i as usize).copied().unwrap_or(0);
        ustr(ni).replace('/', ".")
    };
    let read_attrs = |r: &mut Reader, ustr: &dyn Fn(u16) -> String| -> Result<Vec<(String, Vec<u8>)>, String> {
        let n = r.u2()? as usize;
        let mut out = Vec::with_capacity(n);
        for _ in 0..n {
            let name = ustr(r.u2()?);
            let len = r.u4()? as usize;
            let ab = r.bytes(len)?.to_vec();
            out.push((name, ab));
        }
        Ok(out)
    };
    let _access = r.u2()?;
    let this_idx = r.u2()?;
    let super_idx = r.u2()?;
    let name = cname(this_idx);
    let super_raw = if super_idx != 0 { cname(super_idx) } else { String::new() };
    let iface_n = r.u2()? as usize;
    let mut iface_raw = Vec::new();
    for _ in 0..iface_n {
        iface_raw.push(cname(r.u2()?));
    }
    // fields
    let field_n = r.u2()? as usize;
    let mut fields = Vec::new();
    for _ in 0..field_n {
        let _acc = r.u2()?;
        let fname = ustr(r.u2()?);
        let fdesc = ustr(r.u2()?);
        let attrs = read_attrs(&mut r, &ustr)?;
        let ty = match attr_vec(&attrs, "Signature") {
            Some(v) if v.len() >= 2 => {
                let si = u16::from_be_bytes([v[0], v[1]]);
                let sig = ustr(si);
                let mut p = SigParser::new(&sig);
                p.field_type().unwrap_or_else(|_| desc_one(fdesc.as_bytes(), &mut 0))
            }
            _ => desc_one(fdesc.as_bytes(), &mut 0),
        };
        fields.push((fname, fdesc, ty));
    }
    // methods
    let method_n = r.u2()? as usize;
    let mut methods = Vec::new();
    for _ in 0..method_n {
        let acc = r.u2()?;
        let mname = ustr(r.u2()?);
        let mdesc = ustr(r.u2()?);
        let attrs = read_attrs(&mut r, &ustr)?;
        let (tps, params, ret) = match attr_vec(&attrs, "Signature") {
            Some(v) if v.len() >= 2 => {
                let si = u16::from_be_bytes([v[0], v[1]]);
                let sig = ustr(si);
                parse_method_signature(&sig)?
            }
            _ => (Vec::new(), desc_params(&mdesc), desc_ret(&mdesc)),
        };
        methods.push(MethodSig {
            name: mname,
            descriptor: mdesc,
            static_method: acc & 0x0008 != 0,
            abstract_method: acc & 0x0400 != 0,
            type_params: tps,
            params,
            ret,
        });
    }
    // class attributes
    let attrs = read_attrs(&mut r, &ustr)?;
    let mut type_params = Vec::new();
    let mut super_class = if super_raw.is_empty() || super_raw == "java.lang.Object" {
        None
    } else {
        Some(TypeRef::Class { name: super_raw.clone(), args: Vec::new() })
    };
    let mut interfaces: Vec<TypeRef> = iface_raw
        .iter()
        .map(|n| TypeRef::Class { name: n.clone(), args: Vec::new() })
        .collect();
    if let Some(v) = attr_vec(&attrs, "Signature") {
        if v.len() >= 2 {
            let si = u16::from_be_bytes([v[0], v[1]]);
            let sig = ustr(si);
            if let Ok((tps, sup, ifs)) = parse_class_signature(&sig) {
                type_params = tps;
                if let Some(s) = sup {
                    if super_raw != "java.lang.Object" {
                        super_class = Some(s);
                    }
                }
                if !ifs.is_empty() {
                    interfaces = ifs;
                }
            }
        }
    }
    Ok(ClassSig { name, type_params, super_class, interfaces, methods, fields })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn to_table_format() {
        let sig = ClassSig {
            name: String::from("demo.Box"),
            type_params: vec![TypeParam { name: String::from("T"), bounds: vec![] }],
            super_class: Some(TypeRef::Class { name: String::from("java.lang.Object"), args: vec![] }),
            interfaces: vec![TypeRef::Class { name: String::from("java.lang.Comparable"), args: vec![TypeArg::Type(TypeRef::TypeVar(String::from("T")))] }],
            methods: vec![MethodSig {
                name: String::from("map"),
                descriptor: String::from("(Ljava/util/function/Function;)Ljava/util/stream/Stream;"),
                static_method: false,
                abstract_method: false,
                type_params: vec![TypeParam { name: String::from("R"), bounds: vec![] }],
                params: vec![TypeRef::Class { name: String::from("java.util.function.Function"), args: vec![TypeArg::Super(TypeRef::TypeVar(String::from("T"))), TypeArg::Extends(TypeRef::TypeVar(String::from("R")))] }],
                ret: TypeRef::Class { name: String::from("java.util.stream.Stream"), args: vec![TypeArg::Type(TypeRef::TypeVar(String::from("R")))] },
            }],
            fields: vec![],
        };
        let t = to_table(&sig);
        assert!(t.contains("C demo.Box<T> -> java.lang.Object"));
        assert!(t.contains("I demo.Box java.lang.Comparable<T>"));
        assert!(t.contains("M demo.Box 00 map<R>(java.util.function.Function<? super T,? extends R>) -> java.util.stream.Stream<R>"), "table was: {t}");
    }

    #[test]
    fn stream_collect_signature() {
        let (tps, ps, r) = parse_method_signature(
            "<R:Ljava/lang/Object;A:Ljava/lang/Object;>(Ljava/util/stream/Collector<-TT;TA;TR;>;)TR;",
        )
        .unwrap();
        assert_eq!(tps.len(), 2);
        assert_eq!(tps[0].name, "R");
        assert_eq!(
            ps[0],
            TypeRef::Class {
                name: String::from("java.util.stream.Collector"),
                args: vec![
                    TypeArg::Super(TypeRef::TypeVar(String::from("T"))),
                    TypeArg::Type(TypeRef::TypeVar(String::from("A"))),
                    TypeArg::Type(TypeRef::TypeVar(String::from("R"))),
                ],
            }
        );
        assert_eq!(r, TypeRef::TypeVar(String::from("R")));
    }

    #[test]
    fn stream_map_signature() {
        let (tps, ps, r) = parse_method_signature(
            "<R:Ljava/lang/Object;>(Ljava/util/function/Function<-TT;+TR;>;)Ljava/util/stream/Stream<TR;>;",
        )
        .unwrap();
        assert_eq!(tps[0].name, "R");
        assert_eq!(fmt_type(&ps[0]), "java.util.function.Function<? super T,? extends R>");
        assert_eq!(fmt_type(&r), "java.util.stream.Stream<R>");
    }

    #[test]
    fn wildcard_unbounded_and_class_signature() {
        let (tps, sup, ifs) = parse_class_signature(
            "<T:Ljava/lang/Object;>Ljava/lang/Object;Ljava/lang/Comparable<TT;>;",
        )
        .unwrap();
        assert_eq!(tps.len(), 1);
        assert!(sup.is_some());
        assert_eq!(ifs.len(), 1);
        let (_t, _p, r) = parse_method_signature(
            "<T:Ljava/lang/Object;>()Ljava/util/stream/Collector<TT;*Ljava/util/List<TT;>;>;",
        )
        .unwrap();
        assert_eq!(fmt_type(&r), "java.util.stream.Collector<T,?,java.util.List<T>>");
    }

    #[test]
    fn extract_from_jdk_class_if_available() {
        // Run against a real JDK class file when the environment has one (not required in CI).
        let candidates = [
            "/tmp/jimg/java.base/java/util/stream/Stream.class",
            "/usr/lib/jvm/java-21-openjdk-amd64/jmods/java.base.jmod",
        ];
        let _ = candidates;
        if let Ok(b) = std::fs::read("/tmp/jimg/java.base/java/util/stream/Stream.class") {
            let sig = extract(&b).unwrap();
            assert_eq!(sig.name, "java.util.stream.Stream");
            assert_eq!(sig.type_params[0].name, "T");
            let map = sig.methods.iter().find(|m| m.name == "map").expect("map");
            assert_eq!(map.type_params[0].name, "R");
            assert_eq!(fmt_type(&map.ret), "java.util.stream.Stream<R>");
            let collect = sig.methods.iter().find(|m| m.name == "collect").expect("collect");
            assert_eq!(fmt_type(&collect.ret), "R");
            let filter = sig.methods.iter().find(|m| m.name == "filter").expect("filter");
            assert_eq!(fmt_type(&filter.params[0]), "java.util.function.Predicate<? super T>");
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Text table emission (consumed by `demos_core::semantic::TypeTable::parse` in wasm)
// ---------------------------------------------------------------------------------------------
/// Render a `ClassSig` + its class-level type params in the text table line format:
///   `C <name><T,...> -> <super-type-or-->`
///   `I <class> <iface-type>`
///   `F <class> <field> <type>`
///   `M <class> 0|1 <name><T,...>(<p1>,<p2>) -> <ret>`
fn alloc_fmt_flags(st: bool, ab: bool) -> String {
    format!("{}{}", if st { '1' } else { '0' }, if ab { '1' } else { '0' })
}

pub fn to_table(sig: &ClassSig) -> String {
    use std::fmt::Write;
    let mut out = String::new();
    let head = if sig.type_params.is_empty() {
        sig.name.clone()
    } else {
        format!("{}<{}>", sig.name, sig.type_params.iter().map(|t| t.name.clone()).collect::<Vec<_>>().join(","))
    };
    let sup = sig.super_class.as_ref().map(fmt_type).unwrap_or_else(|| String::from("-"));
    let _ = writeln!(out, "C {} -> {}", head, sup);
    for i in &sig.interfaces {
        let _ = writeln!(out, "I {} {}", sig.name, fmt_type(i));
    }
    for (fnm, _desc, ty) in &sig.fields {
        let _ = writeln!(out, "F {} {} {}", sig.name, fnm, fmt_type(ty));
    }
    for m in &sig.methods {
        let mhead = if m.type_params.is_empty() {
            m.name.clone()
        } else {
            format!("{}<{}>", m.name, m.type_params.iter().map(|t| t.name.clone()).collect::<Vec<_>>().join(","))
        };
        let params = m.params.iter().map(fmt_type).collect::<Vec<_>>().join(", ");
        let flags = alloc_fmt_flags(m.static_method, m.abstract_method);
        let _ = writeln!(out, "M {} {} {}({}) -> {}", sig.name, flags, mhead, params, fmt_type(&m.ret));
    }
    out
}

/// Extract a table for a list of `.class` files.
pub fn table_for_classes(files: &[Vec<u8>]) -> String {
    let mut out = String::new();
    for b in files {
        if let Ok(sig) = extract(b) {
            out.push_str(&to_table(&sig));
        }
    }
    out
}
