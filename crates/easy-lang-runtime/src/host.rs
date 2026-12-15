//! Host services trait (network/timers an embedding provides). Pure: no language deps, so
//! both the interpreter (`ssa`) and the Opal runtime can depend on it without pulling a frontend.

use alloc::string::String;

/// Host services an embedding provides (the interpreted language's "stdlib host").
pub trait Host {
    fn net_connect(&mut self, port: i64) -> i64;
    fn net_send(&mut self, fd: i64, msg: &str) -> i64;
    fn net_recv_line(&mut self, fd: i64) -> String;
    fn net_close(&mut self, fd: i64) -> i64;
    /// NON-BLOCKING: return Some(line) if a full line is ready, None if not yet.
    fn net_try_recv_line(&mut self, fd: i64) -> Option<String>;
}
pub struct NoHost;
impl Host for NoHost {
    fn net_connect(&mut self, _p: i64) -> i64 { -1 }
    fn net_send(&mut self, _f: i64, _m: &str) -> i64 { -1 }
    fn net_recv_line(&mut self, _f: i64) -> String { String::new() }
    fn net_close(&mut self, _f: i64) -> i64 { -1 }
    fn net_try_recv_line(&mut self, _f: i64) -> Option<String> { None }
}
