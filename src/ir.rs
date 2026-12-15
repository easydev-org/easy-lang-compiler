//! Compatibility shim: the builtin vocabulary `B` and `CORE_STDLIB` now live in the IR model
//! (`crate::ir_model`) so the IR crate is self-contained. Re-exported here so `crate::ir::B`
//! keeps resolving everywhere.

pub use crate::ir_model::{B, CORE_STDLIB};
