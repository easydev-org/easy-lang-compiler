//! Compatibility re-export: the shared provenance analysis now lives in `easy_lang_ir::provenance`
//! so the MIR lowering and every backend can use it.
pub use easy_lang_ir::provenance::*;
