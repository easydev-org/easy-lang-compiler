//! Cross-language ABI/IDL crate: the canonical, frozen data model shared by every frontend,
//! backend, the runtime, and the boundary/marshalling layer. Standalone `no_std` crate (deps only
//! `serde`). The root crate re-exports each module (`crate::abi`, `crate::types`, …) unchanged.
#![no_std]
#![allow(dead_code)]

extern crate alloc;

pub mod types;
pub mod abi;
pub mod schema;
pub mod marshal;
pub mod stub;
pub mod interop;
pub mod ddl;
pub mod proto;
pub mod net_idl;
pub mod json;
pub mod http;
pub mod netserver;
pub mod lang0000_ty;
