//! Ruven (lang0002) as a wasm language plugin: `lower_program` returns the serialized
//! `ssa::Program` produced by the real `lang0002::lower_ssa` frontend — the host compiles it.
#![cfg_attr(target_arch = "wasm32", no_std)]
extern crate alloc;
use easy_lang_sdk::{easy_lang_plugin, Plugin};

struct Ruven;
impl Plugin for Ruven {
    fn check(&self, src: &str) -> Result<(), &'static str> {
        easy_lang_frontends::lang0002::lower_ssa(src).map(|_| ()).map_err(|_| "ruven: rejected")
    }
    fn lower(&self, _src: &str) -> Result<&'static str, &'static str> {
        Err("this plugin only provides lower_program")
    }
    fn lower_program(&self, src: &str) -> Option<alloc::vec::Vec<u8>> {
        let prog = easy_lang_frontends::lang0002::lower_ssa(src).ok()?;
        prog.encode().ok()
    }
}
easy_lang_plugin!(Ruven);
