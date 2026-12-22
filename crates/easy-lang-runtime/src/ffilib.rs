//! Generic native FFI via the host `libffi` (`dlopen("libffi.so.8")`): typed foreign calls
//! with arbitrary signatures (`Int32`/`Int64`/`Double`/`Pointer`/`Void` arguments and return)
//! and creation of real native callbacks (`ffi_closure_alloc`/`ffi_prep_closure_loc`) for
//! Dart `NativeCallable`-style interop (e.g. passing a Dart closure as a `qsort` comparator).
//! wasm builds return inert values (no host library).
use alloc::string::String;
use alloc::vec::Vec;

/// A foreign-call type tag.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FfiTy {
    Void,
    I8,
    U8,
    I16,
    U16,
    I32,
    U32,
    I64,
    U64,
    F32,
    F64,
    Ptr,
}

impl FfiTy {
    pub fn from_tag(s: &str) -> FfiTy {
        match s.trim() {
            "void" | "Void" => FfiTy::Void,
            "i8" | "Int8" | "int8_t" | "Char" | "char" => FfiTy::I8,
            "u8" | "Uint8" | "uint8_t" => FfiTy::U8,
            "i16" | "Int16" | "int16_t" => FfiTy::I16,
            "u16" | "Uint16" | "uint16_t" => FfiTy::U16,
            "i32" | "Int32" | "int32_t" | "int" => FfiTy::I32,
            "u32" | "Uint32" | "uint32_t" => FfiTy::U32,
            "i64" | "Int64" | "int64_t" | "Size" | "IntPtr" | "long" | "long long" => FfiTy::I64,
            "u64" | "Uint64" | "uint64_t" => FfiTy::U64,
            "f32" | "Float" | "float" => FfiTy::F32,
            "f64" | "Double" | "double" => FfiTy::F64,
            "ptr" | "Pointer" => FfiTy::Ptr,
            _ => FfiTy::I64,
        }
    }
    pub fn is_float(self) -> bool { matches!(self, FfiTy::F32 | FfiTy::F64) }
}

/// A parsed native signature `ret(args...)`. When `variadic` is true the parameters at
/// index >= `fixed` come from a Dart `VarArgs<(...)>` tuple and the call is prepared with
/// `ffi_prep_cif_var` (correct SysV variadic register classification).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FfiSig {
    pub ret: FfiTy,
    pub params: Vec<FfiTy>,
    pub variadic: bool,
    pub fixed: usize,
}

impl FfiSig {
    /// Parse a compact signature like `i32(i32,ptr)`, `f64(f64,f64)` or a variadic
    /// `i32(ptr,i64,ptr,...i32,i32)`.
    pub fn parse(s: &str) -> Option<FfiSig> {
        let s = s.trim();
        let lp = s.find('(')?;
        let rp = s.rfind(')')?;
        let ret = FfiTy::from_tag(&s[..lp]);
        let inner = &s[lp + 1..rp];
        let mut params = Vec::new();
        let mut variadic = false;
        let mut fixed = 0usize;
        for p in inner.split(',') {
            let mut p = p.trim();
            if p.is_empty() { continue; }
            if let Some(rest) = p.strip_prefix("...") {
                if !variadic { variadic = true; fixed = params.len(); }
                p = rest.trim();
                if p.is_empty() { continue; }
            }
            params.push(FfiTy::from_tag(p));
        }
        if !variadic { fixed = params.len(); }
        Some(FfiSig { ret, params, variadic, fixed })
    }
    pub fn compact(&self) -> String {
        let tag = |t: FfiTy| -> &'static str {
            match t {
                FfiTy::Void => "void", FfiTy::I8 => "i8", FfiTy::U8 => "u8", FfiTy::I16 => "i16",
                FfiTy::U16 => "u16", FfiTy::I32 => "i32", FfiTy::U32 => "u32", FfiTy::I64 => "i64",
                FfiTy::U64 => "u64", FfiTy::F32 => "f32", FfiTy::F64 => "f64", FfiTy::Ptr => "ptr",
            }
        };
        let ps: Vec<String> = self.params.iter().enumerate().map(|(i, t)| {
            if self.variadic && i == self.fixed { alloc::format!("...{}", tag(*t)) } else { String::from(tag(*t)) }
        }).collect();
        alloc::format!("{}({})", tag(self.ret), ps.join(","))
    }
}

/// A foreign-call argument value (untyped 64-bit slot or float).
#[derive(Clone, Copy, Debug)]
pub enum FfiArg {
    Int(i64),
    Float(f64),
}

/// A foreign-call return value.
#[derive(Clone, Copy, Debug)]
pub enum FfiRet {
    Int(i64),
    Float(f64),
    Void,
}

/// Callback into the interpreter for a native closure: receives the closure handle and the
/// typed argument list, returns the result.
pub type ClosureTrampoline = fn(usize, &[FfiArg]) -> FfiRet;

#[cfg(not(target_arch = "wasm32"))]
mod imp {
    extern crate std;
    use super::{FfiArg, FfiRet, FfiSig, FfiTy, ClosureTrampoline};
    use alloc::string::String;
    use alloc::vec::Vec;
    use core::ffi::c_void;

    #[repr(C)]
    struct FfiType {
        size: usize,
        alignment: u16,
        ty: u16,
        elements: *mut *mut FfiType,
    }
    #[repr(C)]
    struct FfiCif {
        abi: u32,
        nargs: u32,
        arg_types: *mut *mut FfiType,
        rtype: *mut FfiType,
        bytes: u32,
        flags: u32,
    }
    type PrepCifFn = unsafe extern "C" fn(*mut FfiCif, u32, u32, *mut FfiType, *mut *mut FfiType) -> i32;
    type PrepCifVarFn = unsafe extern "C" fn(*mut FfiCif, u32, u32, u32, *mut FfiType, *mut *mut FfiType) -> i32;
    type CallFn = unsafe extern "C" fn(*mut FfiCif, *mut c_void, *mut c_void, *mut *mut c_void);
    type ClosureAllocFn = unsafe extern "C" fn(usize, *mut *mut c_void) -> *mut c_void;
    type PrepClosureFn = unsafe extern "C" fn(*mut c_void, *mut FfiCif, extern "C" fn(*mut FfiCif, *mut c_void, *mut *mut c_void, *mut c_void), *mut c_void, *mut c_void) -> i32;

    struct Lib {
        prep_cif: PrepCifFn,
        prep_cif_var: PrepCifVarFn,
        call: CallFn,
        closure_alloc: ClosureAllocFn,
        prep_closure: PrepClosureFn,
        t_void: *mut FfiType,
        t_i8: *mut FfiType, t_u8: *mut FfiType,
        t_i16: *mut FfiType, t_u16: *mut FfiType,
        t_i32: *mut FfiType, t_u32: *mut FfiType,
        t_i64: *mut FfiType, t_u64: *mut FfiType,
        t_f32: *mut FfiType, t_f64: *mut FfiType,
        t_ptr: *mut FfiType,
    }
    unsafe impl Send for Lib {}
    unsafe impl Sync for Lib {}

    extern "C" {
        fn dlopen(filename: *const u8, flags: i32) -> *mut c_void;
        fn dlsym(handle: *mut c_void, symbol: *const u8) -> *mut c_void;
    }
    const RTLD_NOW: i32 = 2;

    static mut LIB: Option<Lib> = None;

    fn load() -> Option<&'static Lib> {
        unsafe {
            if LIB.is_none() {
                let mut h = core::ptr::null_mut();
                for name in [&b"libffi.so.8\0"[..], &b"libffi.so\0"[..]] {
                    h = dlopen(name.as_ptr(), RTLD_NOW);
                    if !h.is_null() { break; }
                }
                if h.is_null() { return None; }
                unsafe fn sym(h: *mut c_void, n: &[u8]) -> *mut c_void { dlsym(h, n.as_ptr()) }
                let g = |n: &[u8]| -> *mut c_void { unsafe { sym(h, n) } };
                macro_rules! f { ($n:literal) => { core::mem::transmute(g(concat!($n, "\0").as_bytes())) }; }
                macro_rules! ty { ($n:literal) => { g(concat!($n, "\0").as_bytes()) as *mut FfiType }; }
                let lib = Lib {
                    prep_cif: f!("ffi_prep_cif"),
                    prep_cif_var: f!("ffi_prep_cif_var"),
                    call: f!("ffi_call"),
                    closure_alloc: f!("ffi_closure_alloc"),
                    prep_closure: f!("ffi_prep_closure_loc"),
                    t_void: ty!("ffi_type_void"),
                    t_i8: ty!("ffi_type_sint8"), t_u8: ty!("ffi_type_uint8"),
                    t_i16: ty!("ffi_type_sint16"), t_u16: ty!("ffi_type_uint16"),
                    t_i32: ty!("ffi_type_sint32"), t_u32: ty!("ffi_type_uint32"),
                    t_i64: ty!("ffi_type_sint64"), t_u64: ty!("ffi_type_uint64"),
                    t_f32: ty!("ffi_type_float"), t_f64: ty!("ffi_type_double"),
                    t_ptr: ty!("ffi_type_pointer"),
                };
                LIB = Some(lib);
            }
            LIB.as_ref()
        }
    }

    fn ty_ptr(lib: &Lib, t: FfiTy) -> *mut FfiType {
        match t {
            FfiTy::Void => lib.t_void,
            FfiTy::I8 => lib.t_i8, FfiTy::U8 => lib.t_u8,
            FfiTy::I16 => lib.t_i16, FfiTy::U16 => lib.t_u16,
            FfiTy::I32 => lib.t_i32, FfiTy::U32 => lib.t_u32,
            FfiTy::I64 => lib.t_i64, FfiTy::U64 => lib.t_u64,
            FfiTy::F32 => lib.t_f32, FfiTy::F64 => lib.t_f64,
            FfiTy::Ptr => lib.t_ptr,
        }
    }

    /// Build a `ffi_cif` for `sig`. Returns None if libffi is unavailable or preparation fails.
    fn make_cif(lib: &Lib, sig: &FfiSig) -> Option<(*mut FfiCif, Vec<*mut FfiType>)> {
        let mut atypes: Vec<*mut FfiType> = sig.params.iter().map(|t| ty_ptr(lib, *t)).collect();
        let mut cif: alloc::boxed::Box<FfiCif> = unsafe { alloc::boxed::Box::new(core::mem::zeroed()) };
        // FFI_DEFAULT_ABI = 2 (FFI_UNIX64) on x86_64 SysV; libffi checks the ABI value.
        let abi: u32 = 2;
        let rc = if sig.variadic && sig.fixed < sig.params.len() {
            unsafe { (lib.prep_cif_var)(&mut *cif, abi, sig.fixed as u32, atypes.len() as u32, ty_ptr(lib, sig.ret), atypes.as_mut_ptr()) }
        } else {
            unsafe { (lib.prep_cif)(&mut *cif, abi, atypes.len() as u32, ty_ptr(lib, sig.ret), atypes.as_mut_ptr()) }
        };
        if rc != 0 { return None; }
        let p = alloc::boxed::Box::into_raw(cif);
        Some((p, atypes))
    }

    /// Call a native function pointer with the given signature and arguments.
    pub fn call(addr: usize, sig: &FfiSig, args: &[FfiArg]) -> Option<FfiRet> {
        if addr == 0 { return None; }
        let lib = load()?;
        if args.len() != sig.params.len() { return None; }
        let (cif, _at) = make_cif(lib, sig)?;
        // argument storage: one 8-byte slot per parameter
        let mut slots: Vec<u64> = alloc::vec![0u64; args.len()];
        let mut ptrs: Vec<*mut c_void> = Vec::with_capacity(args.len());
        for (i, (a, t)) in args.iter().zip(sig.params.iter()).enumerate() {
            let slot = &mut slots[i] as *mut u64 as *mut c_void;
            unsafe {
                match (a, t) {
                    (FfiArg::Float(f), FfiTy::F32) => *(slot as *mut f32) = *f as f32,
                    (FfiArg::Float(f), _) => *(slot as *mut f64) = *f,
                    (FfiArg::Int(v), FfiTy::I32) | (FfiArg::Int(v), FfiTy::U32) => *(slot as *mut i32) = *v as i32,
                    (FfiArg::Int(v), FfiTy::I16) | (FfiArg::Int(v), FfiTy::U16) => *(slot as *mut i16) = *v as i16,
                    (FfiArg::Int(v), FfiTy::I8) | (FfiArg::Int(v), FfiTy::U8) => *(slot as *mut i8) = *v as i8,
                    (FfiArg::Int(v), _) => *(slot as *mut i64) = *v,
                }
            }
            ptrs.push(slot);
        }
        let mut rval: u64 = 0;
        let rptr = &mut rval as *mut u64 as *mut c_void;
        unsafe { (lib.call)(cif, addr as *mut c_void, rptr, ptrs.as_mut_ptr()); }
        unsafe { drop(alloc::boxed::Box::from_raw(cif)); }
        let ret = match sig.ret {
            FfiTy::Void => FfiRet::Void,
            FfiTy::F32 => FfiRet::Float(unsafe { *(rptr as *const f32) } as f64),
            FfiTy::F64 => FfiRet::Float(unsafe { *(rptr as *const f64) }),
            FfiTy::I8 => FfiRet::Int(unsafe { *(rptr as *const i8) } as i64),
            FfiTy::U8 => FfiRet::Int(unsafe { *(rptr as *const u8) } as i64),
            FfiTy::I16 => FfiRet::Int(unsafe { *(rptr as *const i16) } as i64),
            FfiTy::U16 => FfiRet::Int(unsafe { *(rptr as *const u16) } as i64),
            FfiTy::I32 => FfiRet::Int(unsafe { *(rptr as *const i32) } as i64),
            FfiTy::U32 => FfiRet::Int(unsafe { *(rptr as *const u32) } as i64),
            _ => FfiRet::Int(unsafe { *(rptr as *const i64) }),
        };
        Some(ret)
    }

    // The active interpreter callback context while a native call is in progress. The
    // interpreter is single-threaded; a native callback can only fire synchronously inside
    // `call` above, so a plain static is sufficient.
    static mut CB: Option<ClosureTrampoline> = None;

    extern "C" fn trampoline(_cif: *mut FfiCif, ret: *mut c_void, args: *mut *mut c_void, user_data: *mut c_void) {
        let cb = unsafe { CB };
        let Some(f) = cb else { return; };
        let handle = user_data as usize;
        // Read the argument count/types from the cif libffi prepared.
        let (nargs, arg_types) = unsafe {
            if _cif.is_null() { (0usize, core::ptr::null_mut()) } else { ((*_cif).nargs as usize, (*_cif).arg_types) }
        };
        let mut vals: Vec<FfiArg> = Vec::with_capacity(nargs);
        for i in 0..nargs {
            let p = unsafe { *args.add(i) };
            let t = unsafe { *arg_types.add(i) };
            // ffi_type kind is encoded in the low bits of the static `type` field.
            let ty = unsafe { (*t).ty };
            vals.push(unsafe {
                match ty {
                    2 => FfiArg::Float(*(p as *const f32) as f64),   // FFI_TYPE_FLOAT
                    3 => FfiArg::Float(*(p as *const f64)),          // FFI_TYPE_DOUBLE
                    5 => FfiArg::Int(*(p as *const u8) as i64),      // UINT8
                    6 => FfiArg::Int(*(p as *const i8) as i64),      // SINT8
                    7 => FfiArg::Int(*(p as *const u16) as i64),     // UINT16
                    8 => FfiArg::Int(*(p as *const i16) as i64),     // SINT16
                    9 => FfiArg::Int(*(p as *const u32) as i64),     // UINT32
                    10 => FfiArg::Int(*(p as *const i32) as i64),    // SINT32
                    _ => FfiArg::Int(*(p as *const i64)),            // SINT64 / POINTER
                }
            });
        }
        let r = f(handle, &vals);
        unsafe {
            if !ret.is_null() {
                // The return type is encoded by the closure's cif.
                let rt = (*(*_cif).rtype).ty;
                match (r, rt) {
                    (FfiRet::Float(v), 2) => *(ret as *mut f32) = v as f32,
                    (FfiRet::Float(v), 3) => *(ret as *mut f64) = v,
                    (FfiRet::Float(v), _) => *(ret as *mut i64) = v as i64,
                    (FfiRet::Int(v), 2) => *(ret as *mut f32) = v as f32,
                    (FfiRet::Int(v), 3) => *(ret as *mut f64) = v as f64,
                    (FfiRet::Int(v), 10) => *(ret as *mut i32) = v as i32,
                    (FfiRet::Int(v), 9) => *(ret as *mut u32) = v as u32,
                    (FfiRet::Int(v), _) => *(ret as *mut i64) = v,
                    (FfiRet::Void, _) => {}
                }
            }
        }
    }

    /// Create a real native function pointer that calls back into the interpreter closure
    /// `handle`. Returns `(code_ptr, closure_handle)`.
    pub fn closure_new(sig: &FfiSig, handle: usize) -> Option<usize> {
        let lib = load()?;
        let (cif, at) = make_cif(lib, sig)?;
        // Keep the cif + arg type array alive for the lifetime of the closure.
        core::mem::forget(at);
        let mut code: *mut c_void = core::ptr::null_mut();
        let cl = unsafe { (lib.closure_alloc)(56, &mut code) };
        if cl.is_null() || code.is_null() { return None; }
        let rc = unsafe { (lib.prep_closure)(cl, cif, trampoline, handle as *mut c_void, code) };
        if rc != 0 { return None; }
        Some(code as usize)
    }

    pub fn set_trampoline(f: Option<ClosureTrampoline>) { unsafe { CB = f; } }
}

#[cfg(target_arch = "wasm32")]
mod imp {
    use super::{FfiArg, FfiRet, FfiSig, ClosureTrampoline};
    pub fn call(_addr: usize, _sig: &FfiSig, _args: &[FfiArg]) -> Option<FfiRet> { None }
    pub fn closure_new(_sig: &FfiSig, _handle: usize) -> Option<usize> { None }
    pub fn set_trampoline(_f: Option<ClosureTrampoline>) {}
}

pub use imp::{call, closure_new, set_trampoline};

/// Convenience: parse a compact signature and call.
pub fn call_sig(addr: usize, sig_str: &str, args: &[FfiArg]) -> Option<FfiRet> {
    let sig = FfiSig::parse(sig_str)?;
    call(addr, &sig, args)
}

/// Render a `FfiRet` for diagnostics (unused).
pub fn ret_desc(r: FfiRet) -> String {
    match r { FfiRet::Int(i) => alloc::format!("{}", i), FfiRet::Float(f) => alloc::format!("{}", f), FfiRet::Void => String::from("void") }
}
