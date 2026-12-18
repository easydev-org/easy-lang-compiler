//! `easy-lang-sdk` — write an easy-lang-frontends **language plugin** in Rust, compile to `wasm32`.
//!
//! A plugin implements [`Plugin`]; the SDK exports the C-free WASM plugin ABI the core calls
//! (see `src/wasm.rs` in the compiler): `easy_abi`, `easy_check`, `easy_lower`. **All data is
//! our own format** (source bytes in, shared mini-IR text out) over the module's linear memory
//! — no C structs, no host imports.
//!
//! ```ignore
//! use easy_lang_sdk::*;
//! struct MyLang;
//! impl Plugin for MyLang {
//!     fn check(&self, src: &str) -> Result<(), &'static str> {
//!         if src.trim().is_empty() { Err("empty") } else { Ok(()) }
//!     }
//!     fn lower(&self, src: &str) -> Result<String, &'static str> {
//!         // produce the shared mini-IR text (func main() { ... })
//!         Ok(format!("func main() {{ print({}) }}", src.trim()))
//!     }
//! }
//! easy_lang_plugin!(MyLang);   // exports easy_abi/easy_check/easy_lower
//! ```

#![cfg_attr(target_arch = "wasm32", no_std)]
// `alloc` is used by the `Plugin`/ABI surface on every target (Vec/String); on wasm it is no_std,
// on the host it re-exports std's alloc.
extern crate alloc;
#[cfg(target_arch = "wasm32")]
use alloc::string::String;
#[cfg(target_arch = "wasm32")]
#[panic_handler]
fn ph(_: &core::panic::PanicInfo) -> ! { loop {} }

// Minimal bump allocator for wasm plugins (no_std + alloc). Plugins live briefly (check/lower
// per compile), so a monotonic bump allocator is adequate; memory is reclaimed when the
// instance is dropped. 64 KiB arena after the reserved SRC/OUT regions.
#[cfg(target_arch = "wasm32")]
mod bump_alloc {
    use core::alloc::{GlobalAlloc, Layout};
    use core::cell::UnsafeCell;
    const HEAP_START: usize = 13 * 1024 * 1024; // above SRC(8MiB)/OUT(12MiB) reserves
    const PAGE: usize = 64 * 1024;
    struct Bump { next: UnsafeCell<usize> }
    unsafe impl Sync for Bump {}
    #[global_allocator]
    static A: Bump = Bump { next: UnsafeCell::new(HEAP_START) };
    impl Bump {
        /// Ensure linear memory has at least `need` bytes; grow a full page (or more) on demand.
        /// A plugin links the whole compiler frontend, so its allocations far exceed the default
        /// memory size — a fixed ceiling would fail mid-encode. We grow instead.
        #[inline]
        fn ensure(&self, need: usize) {
            let have = core::arch::wasm32::memory_size(0) * PAGE;
            if need > have {
                let grow = (need - have + PAGE - 1) / PAGE;
                let _ = core::arch::wasm32::memory_grow(0, grow);
            }
        }
    }
    unsafe impl GlobalAlloc for Bump {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            let n = *self.next.get();
            let align = layout.align().max(1);
            let start = (n + align - 1) & !(align - 1);
            let end = start + layout.size();
            self.ensure(end);
            // If growth still didn't cover it, fail cleanly (null) rather than corrupt memory.
            if end > core::arch::wasm32::memory_size(0) * PAGE { return core::ptr::null_mut(); }
            *self.next.get() = end;
            start as *mut u8
        }
        unsafe fn dealloc(&self, _ptr: *mut u8, _layout: Layout) { /* bump: no free */ }
    }
}

pub const PLUGIN_ABI: i32 = 4; // v4: added easy_targets() (language target declaration).

/// Output target bits for [`Plugin::targets`] / the `easy_targets()` ABI export.
pub const TARGET_NATIVE: u32 = 1 << 0;
pub const TARGET_WASM: u32 = 1 << 1;
pub const TARGET_JS: u32 = 1 << 2;
pub const TARGET_JVM: u32 = 1 << 3;
pub const TARGET_CLR: u32 = 1 << 4;
pub const TARGET_BEAM: u32 = 1 << 5;
/// Every target (the default when a language does not restrict itself).
pub const TARGET_ALL: u32 = TARGET_NATIVE | TARGET_WASM | TARGET_JS | TARGET_JVM | TARGET_CLR | TARGET_BEAM;
// Bump whenever the serialized `ssa::Program`/`Inst` schema changes, so a stale plugin fails LOUD
// (ABI mismatch) instead of a silent "Serde Deserialization Error".
pub const SRC_BASE: usize = 8 * 1024 * 1024;
pub const OUT_BASE: usize = 12 * 1024 * 1024;

/// What a language plugin provides. `check` rejects invalid programs; `lower` produces the
/// shared mini-IR text (the same format the core compiles to `ir::Program`).
pub trait Plugin {
    fn check(&self, src: &str) -> Result<(), &'static str>;
    /// Produce the shared mini-IR **text** (the simple form, compiled by the host).
    fn lower(&self, src: &str) -> Result<&'static str, &'static str>;
    /// OPTIONAL: produce a **serialized `ssa::Program`** (postcard bytes). When a plugin implements
    /// this (returns Some), the host uses it directly instead of re-parsing IR text — this is how
    /// a full frontend (e.g. one of the five core languages) ships as a wasm plugin without needing
    /// a `Program -> text` renderer. Default: None (use `lower`).
    fn lower_program(&self, _src: &str) -> Option<alloc::vec::Vec<u8>> { None }
    /// The output targets this language supports (a bitmask of `TARGET_*`). A language whose
    /// semantics is tied to one platform (e.g. jamo = JVM, chamo = CLR) restricts it; the host
    /// rejects compilation to any other target. Default: all targets.
    fn targets(&self) -> u32 { TARGET_ALL }
}

/// The generated ABI helpers need a `String`-like buffer; in `no_std`/wasm we keep a fixed
/// output arena in linear memory at `OUT_BASE` and copy the lowered text there.
pub mod abi {
    /// Read `len` bytes of source from linear memory at SRC_BASE as `&str` (borrowed).
    #[cfg(target_arch = "wasm32")]
    pub fn source(len: usize) -> &'static str {
        unsafe { core::str::from_utf8_unchecked(core::slice::from_raw_parts(super::SRC_BASE as *const u8, len)) }
    }
    #[cfg(not(target_arch = "wasm32"))]
    pub fn source(_len: usize) -> &'static str { "" }
    /// Copy `text` into the output arena at OUT_BASE and return its length.
    #[cfg(target_arch = "wasm32")]
    pub fn emit(text: &str) -> i32 {
        let bytes = text.as_bytes();
        unsafe { let dst = super::OUT_BASE as *mut u8; core::ptr::copy_nonoverlapping(bytes.as_ptr(), dst, bytes.len()); }
        bytes.len() as i32
    }
    #[cfg(not(target_arch = "wasm32"))]
    pub fn emit(text: &str) -> i32 { text.len() as i32 }
    pub fn reject() -> i32 { 1 }
    /// Copy raw bytes into OUT_BASE and return the length (for `easy_lower_program`).
    #[cfg(target_arch = "wasm32")]
    pub fn emit_bytes(bytes: &[u8]) -> i32 {
        unsafe { let dst = super::OUT_BASE as *mut u8; core::ptr::copy_nonoverlapping(bytes.as_ptr(), dst, bytes.len()); }
        bytes.len() as i32
    }
    #[cfg(not(target_arch = "wasm32"))]
    pub fn emit_bytes(bytes: &[u8]) -> i32 { bytes.len() as i32 }
}

/// Export the WASM plugin ABI for `$plugin`.
#[macro_export]
macro_rules! easy_lang_plugin {
    ($plugin:expr) => {
        #[no_mangle]
        pub extern "C" fn easy_abi() -> i32 { $crate::PLUGIN_ABI }
        #[no_mangle]
        pub extern "C" fn easy_check(len: i32) -> i32 {
            let p = $plugin;
            let src = $crate::abi::source(len.max(0) as usize);
            match $crate::Plugin::check(&p, src) { Ok(()) => 0, Err(_) => $crate::abi::reject() }
        }
        #[no_mangle]
        pub extern "C" fn easy_lower(len: i32) -> i32 {
            let p = $plugin;
            let src = $crate::abi::source(len.max(0) as usize);
            match $crate::Plugin::lower(&p, src) { Ok(text) => $crate::abi::emit(text), Err(_) => -1 }
        }
        /// 0 = this plugin does not provide a serialized Program; >0 = its byte length at OUT_BASE.
        #[no_mangle]
        pub extern "C" fn easy_lower_program(len: i32) -> i32 {
            let p = $plugin;
            let src = $crate::abi::source(len.max(0) as usize);
            match $crate::Plugin::lower_program(&p, src) { Some(bytes) => $crate::abi::emit_bytes(&bytes), None => 0 }
        }
        /// Bitmask of the output targets this plugin's language supports (`TARGET_*`).
        #[no_mangle]
        pub extern "C" fn easy_targets() -> i32 {
            let p = $plugin;
            $crate::Plugin::targets(&p) as i32
        }
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    struct CalcLike;
    impl Plugin for CalcLike {
        fn check(&self, src: &str) -> Result<(), &'static str> {
            if src.trim().is_empty() { Err("empty program") } else { Ok(()) }
        }
        fn lower(&self, _src: &str) -> Result<&'static str, &'static str> {
            Ok("func main() { print(40 + 2) }")
        }
    }

    #[test]
    fn plugin_trait_works() {
        let p = CalcLike;
        assert!(p.check("").is_err());
        assert!(p.check("40 + 2").is_ok());
        assert_eq!(p.lower("40 + 2").unwrap(), "func main() { print(40 + 2) }");
    }

    #[test]
    fn abi_constants() {
        assert_eq!(PLUGIN_ABI, 4);
        assert!(OUT_BASE > SRC_BASE);
    }
}
