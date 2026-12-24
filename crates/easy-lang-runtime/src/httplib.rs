//! Minimal real-socket HTTP support for the Dart (`dart:io`) subset: a loopback `HttpServer`
//! (`TcpListener` + handler closure) and a synchronous `HttpClient` request performed over a real
//! `TcpStream` to the bound listener. Only non-wasm targets perform I/O; wasm builds return
//! inert stubs.
use alloc::string::{String, ToString};
use alloc::vec::Vec;

#[cfg(not(target_arch = "wasm32"))]
mod imp {
    extern crate std;
    use alloc::format;
    use alloc::string::{String, ToString};
    use alloc::vec::Vec;
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};

    #[derive(Clone, Debug)]
    pub struct UdpSocket(pub std::sync::Arc<std::net::UdpSocket>);
    impl UdpSocket {
        pub fn bind(port: i64) -> Option<UdpSocket> {
            let b = if port <= 0 { String::from("127.0.0.1:0") } else { alloc::format!("127.0.0.1:{}", port) };
            std::net::UdpSocket::bind(&b).ok().map(|s| UdpSocket(std::sync::Arc::new(s)))
        }
        pub fn local_port(&self) -> i64 { self.0.local_addr().map(|a| a.port() as i64).unwrap_or(0) }
        pub fn send_to(&self, data: &[u8], host: &str, port: i64) -> Result<(), String> {
            self.0.send_to(data, (host, port as u16)).map(|_| ()).map_err(|e| alloc::format!("{}", e))
        }
        pub fn recv_from(&self, timeout_ms: i64) -> Result<(Vec<u8>, String, i64), String> {
            if timeout_ms > 0 { let _ = self.0.set_read_timeout(Some(std::time::Duration::from_millis(timeout_ms as u64))); }
            let mut buf = [0u8; 65536];
            let (n, src) = self.0.recv_from(&mut buf).map_err(|e| alloc::format!("{}", e))?;
            Ok((buf[..n].to_vec(), src.ip().to_string(), src.port() as i64))
        }
    }

    /// `java.nio.channels.FileChannel` backing state: a real OS file handle + cursor.
    pub struct FileChan { pub file: std::fs::File, pub pos: u64, pub path: String }
    pub fn file_open(path: &str, read: bool, write: bool, create: bool, truncate: bool, append: bool) -> Option<FileChan> {
        let mut o = std::fs::OpenOptions::new();
        o.read(read || !write).write(write).create(create);
        if truncate { o.truncate(true); }
        if append { o.append(true); }
        let f = o.open(path).ok()?;
        Some(FileChan { file: f, pos: 0, path: String::from(path) })
    }
    impl FileChan {
        pub fn read(&mut self, max: usize) -> Vec<u8> {
            use std::io::{Read, Seek, SeekFrom};
            if self.file.seek(SeekFrom::Start(self.pos)).is_err() { return Vec::new(); }
            let mut buf = alloc::vec![0u8; max];
            match self.file.read(&mut buf) { Ok(n) => { self.pos += n as u64; buf.truncate(n); buf }, Err(_) => Vec::new() }
        }
        pub fn write(&mut self, data: &[u8]) -> usize {
            use std::io::{Seek, SeekFrom, Write};
            if self.file.seek(SeekFrom::Start(self.pos)).is_err() { return 0; }
            match self.file.write(data) { Ok(n) => { self.pos += n as u64; n }, Err(_) => 0 }
        }
        pub fn size(&mut self) -> i64 { self.file.metadata().map(|m| m.len() as i64).unwrap_or(0) }
        pub fn set_pos(&mut self, p: i64) -> i64 { self.pos = p.max(0) as u64; self.pos as i64 }
        pub fn truncate(&mut self, n: i64) -> bool { self.file.set_len(n.max(0) as u64).is_ok() }
        pub fn sync(&mut self) -> bool { self.file.sync_all().is_ok() }
    }

    pub struct Listener(pub std::sync::Arc<TcpListener>);
    pub struct Stream {
        pub sock: Option<TcpStream>,
        pub listener: Option<std::sync::Arc<TcpListener>>,
    }

    pub fn bind(port: i64) -> Option<(i64, Listener)> {
        let l = TcpListener::bind(("127.0.0.1", port as u16)).ok()?;
        let p = l.local_addr().ok()?.port() as i64;
        // Non-blocking accept: the interpreter pumps connections cooperatively.
        let _ = l.set_nonblocking(true);
        Some((p, Listener(std::sync::Arc::new(l))))
    }

    pub fn connect(host: &str, port: i64) -> Option<Stream> {
        TcpStream::connect((host, port as u16)).ok().map(|s| Stream { sock: Some(s), listener: None })
    }

    pub fn accept(l: &Listener) -> Option<Stream> {
        // Retry briefly so a connection whose handshake is still completing is picked up.
        for _ in 0..80 {
            match l.0.accept() {
                Ok((s, _)) => return Some(Stream { sock: Some(s), listener: None }),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(std::time::Duration::from_millis(2));
                }
                Err(_) => return None,
            }
        }
        None
    }

    pub fn send_all(s: &mut Stream, data: &[u8]) -> bool {
        match &mut s.sock { Some(sock) => sock.write_all(data).is_ok(), None => false }
    }

    pub fn close(s: &mut Stream) { s.sock = None; }

    /// Write `data` into a file at `pos` (used to flush a mapped `MappedByteBuffer` back to disk).
    pub fn file_write_at(path: &str, pos: i64, data: &[u8]) -> bool {
        use std::io::{Seek, SeekFrom, Write};
        if let Ok(mut f) = std::fs::OpenOptions::new().write(true).create(true).open(path) {
            if f.seek(SeekFrom::Start(pos as u64)).is_ok() { return f.write_all(data).is_ok(); }
        }
        false
    }

    /// Asynchronous file I/O: perform the read/write on a dedicated host OS thread and return
    /// `(bytes_transferred, data_read)` once the worker completes. Used by
    /// `AsynchronousFileChannel` (Future / CompletionHandler).
    pub fn async_file_io(path: &str, is_write: bool, pos: i64, data: &[u8], cap: usize) -> (i64, Vec<u8>) {
        let (tx, rx) = std::sync::mpsc::channel::<(i64, Vec<u8>)>();
        let path = String::from(path);
        let data = data.to_vec();
        let _ = std::thread::Builder::new().name(String::from("easy-async-io")).spawn(move || {
            let mut n: i64 = 0; let mut bytes = Vec::new();
            if let Ok(mut f) = std::fs::OpenOptions::new().read(!is_write).write(is_write).create(is_write).open(&path) {
                use std::io::{Read, Seek, SeekFrom, Write};
                if f.seek(SeekFrom::Start(pos as u64)).is_ok() {
                    if is_write { n = f.write(&data).unwrap_or(0) as i64; }
                    else { let mut buf = alloc::vec![0u8; cap]; n = f.read(&mut buf).unwrap_or(0) as i64; buf.truncate(n as usize); bytes = buf; }
                }
            }
            let _ = tx.send((n, bytes));
        });
        rx.recv().unwrap_or((0, Vec::new()))
    }

    /// Non-blocking readiness probe: true when at least one byte is available to read.
    pub fn stream_readable(s: &Stream) -> bool {
        let Some(sock) = s.sock.as_ref() else { return false };
        let _ = sock.set_nonblocking(true);
        let mut buf = [0u8; 1];
        let ok = match sock.peek(&mut buf) { Ok(n) => n > 0, Err(_) => false };
        let _ = sock.set_nonblocking(false);
        ok
    }

    /// Read whatever bytes are available within `timeout_ms` (blocking up to the timeout),
    /// returning the bytes read (empty on timeout or EOF).
    /// Read exactly `n` bytes (blocking), returning what was available on EOF.
    pub fn read_exact(s: &mut Stream, n: usize) -> Vec<u8> {
        let Some(sock) = s.sock.as_mut() else { return Vec::new() };
        let _ = sock.set_read_timeout(Some(std::time::Duration::from_millis(5000)));
        let mut out = alloc::vec![0u8; n];
        let mut got = 0usize;
        while got < n {
            match sock.read(&mut out[got..]) {
                Ok(0) => break,
                Ok(k) => got += k,
                Err(_) => break,
            }
        }
        out.truncate(got);
        out
    }

    pub fn read_available(s: &mut Stream, timeout_ms: u64) -> Vec<u8> {
        let Some(sock) = s.sock.as_mut() else { return Vec::new() };
        let _ = sock.set_read_timeout(Some(std::time::Duration::from_millis(timeout_ms)));
        let mut buf = [0u8; 4096];
        match sock.read(&mut buf) {
            Ok(n) if n > 0 => buf[..n].to_vec(),
            _ => Vec::new(),
        }
    }

    pub fn read_request(s: &mut Stream) -> Option<(String, String, Vec<(String, String)>, Vec<u8>)> {
        let sock = s.sock.as_mut()?;
        let mut buf: Vec<u8> = Vec::new();
        let mut tmp = [0u8; 4096];
        loop {
            let n = sock.read(&mut tmp).ok()?;
            if n == 0 { break; }
            buf.extend_from_slice(&tmp[..n]);
            if find_hdr_end(&buf).is_some() { break; }
            if buf.len() > 1 << 20 { break; }
        }
        let (head, body) = split_head_body(&buf);
        let head_s = String::from_utf8_lossy(head).into_owned();
        let mut lines = head_s.split("\r\n");
        let first = lines.next().unwrap_or("");
        let mut parts = first.split(' ');
        let method = parts.next().unwrap_or("GET").to_string();
        let target = parts.next().unwrap_or("/").to_string();
        let mut headers: Vec<(String, String)> = Vec::new();
        for l in lines {
            if let Some((k, v)) = l.split_once(':') {
                headers.push((k.trim().to_ascii_lowercase().to_string(), v.trim().to_string()));
            }
        }
        let want: usize = headers.iter().find(|(k, _)| k == "content-length").and_then(|(_, v)| v.parse().ok()).unwrap_or(0);
        let mut body = body.to_vec();
        while body.len() < want {
            let n = sock.read(&mut tmp).unwrap_or(0);
            if n == 0 { break; }
            body.extend_from_slice(&tmp[..n]);
        }
        Some((method, target, headers, body))
    }

    pub fn find_hdr_end(buf: &[u8]) -> Option<usize> {
        buf.windows(4).position(|w| w == b"\r\n\r\n").map(|p| p + 4)
    }

    pub fn split_head_body(buf: &[u8]) -> (&[u8], &[u8]) {
        match find_hdr_end(buf) {
            Some(p) => (&buf[..p - 4], &buf[p..]),
            None => (buf, &[]),
        }
    }

    /// Perform a live HTTPS request through the host `curl` client (system TLS stack, honouring
    /// `SSL_CERT_FILE` for custom trust roots). Returns the raw HTTP response bytes.
    pub fn https_fetch(method: &str, url: &str, req_headers: &[(String, String)], body: &[u8]) -> Option<Vec<u8>> {
        let mut cmd = std::process::Command::new("curl");
        cmd.args(["-sS", "-i", "--max-time", "15", "-X", method]);
        for (k, v) in req_headers {
            cmd.arg("-H").arg(format!("{}: {}", k, v));
        }
        if !body.is_empty() {
            let path = format!("/tmp/easy_https_body_{}_{}.bin", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0));
            if std::fs::write(&path, body).is_ok() {
                cmd.arg("--data-binary").arg(format!("@{}", path));
                let out = cmd.arg(url).output().ok();
                let _ = std::fs::remove_file(&path);
                return out.map(|o| o.stdout);
            }
        }
        cmd.arg(url);
        cmd.output().ok().map(|o| o.stdout)
    }

    pub fn read_response(s: &mut Stream) -> Option<(i64, Vec<(String, String)>, Vec<u8>)> {
        let sock = s.sock.as_mut()?;
        let mut buf: Vec<u8> = Vec::new();
        let mut tmp = [0u8; 4096];
        loop {
            let n = sock.read(&mut tmp).ok()?;
            if n == 0 { break; }
            buf.extend_from_slice(&tmp[..n]);
            if let Some(_pos) = find_hdr_end(&buf) {
                let (head, body) = split_head_body(&buf);
                let head_s = String::from_utf8_lossy(head).into_owned();
                let want: usize = head_s.lines().find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    if k.trim().eq_ignore_ascii_case("content-length") { v.trim().parse().ok() } else { None }
                }).unwrap_or(0);
                if body.len() >= want { break; }
            }
            if buf.len() > 4 << 20 { break; }
        }
        let (head, body) = split_head_body(&buf);
        let head_s = String::from_utf8_lossy(head).into_owned();
        let mut lines = head_s.split("\r\n");
        let first = lines.next().unwrap_or("");
        let status: i64 = first.split(' ').nth(1).and_then(|x| x.parse().ok()).unwrap_or(0);
        let mut headers: Vec<(String, String)> = Vec::new();
        for l in lines {
            if let Some((k, v)) = l.split_once(':') {
                headers.push((k.trim().to_ascii_lowercase().to_string(), v.trim().to_string()));
            }
        }
        Some((status, headers, body.to_vec()))
    }
}

#[cfg(target_arch = "wasm32")]
mod imp {
    use alloc::string::String;
    use alloc::vec::Vec;
    pub struct FileChan { pub path: String }
    pub fn file_open(_path: &str, _r: bool, _w: bool, _c: bool, _t: bool, _a: bool) -> Option<FileChan> { None }
    impl FileChan {
        pub fn read(&mut self, _max: usize) -> Vec<u8> { Vec::new() }
        pub fn write(&mut self, _data: &[u8]) -> usize { 0 }
        pub fn size(&mut self) -> i64 { 0 }
        pub fn set_pos(&mut self, _p: i64) -> i64 { 0 }
        pub fn truncate(&mut self, _n: i64) -> bool { false }
        pub fn sync(&mut self) -> bool { false }
    }

    #[derive(Clone, Debug)]
    pub struct UdpSocket;
    impl UdpSocket {
        pub fn bind(_port: i64) -> Option<UdpSocket> { None }
        pub fn local_port(&self) -> i64 { 0 }
        pub fn send_to(&self, _data: &[u8], _host: &str, _port: i64) -> Result<(), String> { Err(String::from("udp unavailable on wasm")) }
        pub fn recv_from(&self, _timeout_ms: i64) -> Result<(Vec<u8>, String, i64), String> { Err(String::from("udp unavailable on wasm")) }
    }

    pub struct Listener;
    pub struct Stream;
    pub fn bind(_port: i64) -> Option<(i64, Listener)> { None }
    pub fn connect(_host: &str, _port: i64) -> Option<Stream> { None }
    pub fn accept(_l: &Listener) -> Option<Stream> { None }
    pub fn send_all(_s: &mut Stream, _d: &[u8]) -> bool { false }
    pub fn close(_s: &mut Stream) {}
    pub fn stream_readable(_s: &Stream) -> bool { false }
    pub fn async_file_io(_path: &str, _is_write: bool, _pos: i64, _data: &[u8], _cap: usize) -> (i64, Vec<u8>) { (0, Vec::new()) }
    pub fn file_write_at(_path: &str, _pos: i64, _data: &[u8]) -> bool { false }
    pub fn read_available(_s: &mut Stream, _timeout_ms: u64) -> Vec<u8> { Vec::new() }
    pub fn read_exact(_s: &mut Stream, _n: usize) -> Vec<u8> { Vec::new() }
    pub fn read_request(_s: &mut Stream) -> Option<(String, String, Vec<(String, String)>, Vec<u8>)> { None }
    pub fn read_response(_s: &mut Stream) -> Option<(i64, Vec<(String, String)>, Vec<u8>)> { None }
    pub fn https_fetch(_m: &str, _u: &str, _h: &[(String, String)], _b: &[u8]) -> Option<Vec<u8>> { None }
}

pub use imp::*;

/// Parse raw HTTP response bytes (status line, headers, body) from a complete response buffer.
pub fn parse_response(buf: &[u8]) -> Option<(i64, Vec<(String, String)>, Vec<u8>)> {
    let end = buf.windows(4).position(|w| w == b"\r\n\r\n")?;
    let head = alloc::string::String::from_utf8_lossy(&buf[..end]).into_owned();
    let body = buf[end + 4..].to_vec();
    let mut lines = head.split("\r\n");
    let first = lines.next().unwrap_or("");
    let status: i64 = first.split(' ').nth(1).and_then(|x| x.parse().ok()).unwrap_or(0);
    let mut headers: Vec<(String, String)> = Vec::new();
    for l in lines {
        if let Some((k, v)) = l.split_once(':') {
            headers.push((k.trim().to_ascii_lowercase().to_string(), v.trim().to_string()));
        }
    }
    Some((status, headers, body))
}

/// Build an HTTP/1.1 request head.
pub fn request_head(method: &str, path: &str, host: &str, port: i64) -> String {
    alloc::format!("{} {} HTTP/1.1\r\nHost: {}:{}\r\nConnection: close\r\n\r\n", method, path, host, port)
}

/// Build an HTTP/1.1 response for a status code and body.
pub fn response_bytes(status: i64, body: &str) -> alloc::vec::Vec<u8> {
    let mut out = alloc::format!("HTTP/1.1 {} {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", status, status_text(status), body.len());
    out.push_str(body);
    out.into_bytes()
}

// ---------------------------------------------------------------------------------------------
// dart:ffi — dynamic library symbol lookup (real host `dlopen`/`dlsym`).
// ---------------------------------------------------------------------------------------------
#[cfg(not(target_arch = "wasm32"))]
mod ffi_impl {
    extern crate std;
    use alloc::string::String;
    extern "C" {
        fn dlopen(filename: *const u8, flags: i32) -> *mut core::ffi::c_void;
        fn dlsym(handle: *mut core::ffi::c_void, symbol: *const u8) -> *mut core::ffi::c_void;
        fn dlerror() -> *const u8;
    }
    const RTLD_NOW: i32 = 2;
    pub struct Lib(pub *mut core::ffi::c_void);
    pub fn open(name: &str) -> Option<Lib> {
        let h = if name.is_empty() {
            // `DynamicLibrary.process()`: global symbol table of the running process.
            unsafe { dlopen(core::ptr::null(), RTLD_NOW) }
        } else {
            let mut c = name.as_bytes().to_vec();
            c.push(0);
            unsafe { dlopen(c.as_ptr(), RTLD_NOW) }
        };
        if h.is_null() { None } else { Some(Lib(h)) }
    }
    pub fn lookup(lib: &Lib, sym: &str) -> Option<usize> {
        let mut c = sym.as_bytes().to_vec();
        c.push(0);
        let p = unsafe { dlsym(lib.0, c.as_ptr()) };
        if p.is_null() {
            let _ = unsafe { dlerror() };
            None
        } else {
            Some(p as usize)
        }
    }
    pub fn call_i64_1(addr: usize, a: i64) -> i64 {
        let f: extern "C" fn(i64) -> i64 = unsafe { core::mem::transmute(addr) };
        f(a)
    }
    pub fn call_i64_2(addr: usize, a: i64, b: i64) -> i64 {
        let f: extern "C" fn(i64, i64) -> i64 = unsafe { core::mem::transmute(addr) };
        f(a, b)
    }
    pub fn call_f64_1(addr: usize, a: f64) -> f64 {
        let f: extern "C" fn(f64) -> f64 = unsafe { core::mem::transmute(addr) };
        f(a)
    }
    pub fn call_f64_2(addr: usize, a: f64, b: f64) -> f64 {
        let f: extern "C" fn(f64, f64) -> f64 = unsafe { core::mem::transmute(addr) };
        f(a, b)
    }
    pub fn call_i32_2(addr: usize, a: i64, b: i64) -> i64 {
        let f: extern "C" fn(i32, i32) -> i32 = unsafe { core::mem::transmute(addr) };
        f(a as i32, b as i32) as i64
    }
    /// Allocate `n` zeroed bytes (process-owned, kept alive in a global table for the run).
    pub fn mem_alloc(n: usize) -> usize {
        let mut v = alloc::vec![0u8; n.max(1)];
        let p = v.as_mut_ptr() as usize;
        core::mem::forget(v);
        p
    }
    pub fn mem_free(_p: usize) {}
    pub fn mem_read(p: usize, off: usize) -> u8 {
        if p == 0 { return 0; }
        unsafe { *((p + off) as *const u8) }
    }
    pub fn mem_write(p: usize, off: usize, b: u8) {
        if p == 0 { return; }
        unsafe { *((p + off) as *mut u8) = b; }
    }
    pub fn mem_read_n(p: usize, off: usize, width: usize) -> i64 {
        if p == 0 { return 0; }
        let w = width.clamp(1, 8);
        let mut acc: u64 = 0;
        for i in 0..w {
            acc |= (mem_read(p, off + i) as u64) << (8 * i);
        }
        if w < 8 && (acc >> (8 * w - 1)) & 1 == 1 {
            // sign-extend
            let sign = !0u64 << (8 * w);
            (acc | sign) as i64
        } else {
            acc as i64
        }
    }
    pub fn mem_write_n(p: usize, off: usize, val: i64, width: usize) {
        if p == 0 { return; }
        let w = width.clamp(1, 8);
        let u = val as u64;
        for i in 0..w {
            mem_write(p, off + i, ((u >> (8 * i)) & 0xff) as u8);
        }
    }
    pub fn mem_read_f(p: usize, off: usize, width: usize) -> f64 {
        if p == 0 { return 0.0; }
        let mut bytes = [0u8; 8];
        let w = if width == 4 { 4 } else { 8 };
        for i in 0..w { bytes[i] = mem_read(p, off + i); }
        if w == 4 { f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as f64 }
        else { f64::from_le_bytes(bytes) }
    }
    pub fn mem_write_f(p: usize, off: usize, val: f64, width: usize) {
        if p == 0 { return; }
        if width == 4 {
            let bytes = (val as f32).to_le_bytes();
            for i in 0..4 { mem_write(p, off + i, bytes[i]); }
        } else {
            let bytes = val.to_le_bytes();
            for i in 0..8 { mem_write(p, off + i, bytes[i]); }
        }
    }
    pub fn call_void_1(addr: usize, a: i64) {
        if addr == 0 { return; }
        let f: extern "C" fn(i64) = unsafe { core::mem::transmute(addr) };
        f(a);
    }
    pub fn call_ptr_1(addr: usize, a: i64) -> i64 {
        if addr == 0 { return 0; }
        let f: extern "C" fn(i64) -> usize = unsafe { core::mem::transmute(addr) };
        f(a) as i64
    }
    pub fn call_i32_1(addr: usize, a: i64) -> i64 {
        let f: extern "C" fn(i32) -> i32 = unsafe { core::mem::transmute(addr) };
        f(a as i32) as i64
    }
}

#[cfg(target_arch = "wasm32")]
mod ffi_impl {
    use alloc::string::String;
    pub struct Lib;
    pub fn open(_name: &str) -> Option<Lib> { None }
    pub fn lookup(_lib: &Lib, _sym: &str) -> Option<usize> { None }
    pub fn call_i64_1(_addr: usize, _a: i64) -> i64 { 0 }
    pub fn call_i64_2(_addr: usize, _a: i64, _b: i64) -> i64 { 0 }
    pub fn call_f64_1(_addr: usize, _a: f64) -> f64 { 0.0 }
    pub fn call_f64_2(_addr: usize, _a: f64, _b: f64) -> f64 { 0.0 }
    pub fn call_i32_2(_addr: usize, _a: i64, _b: i64) -> i64 { 0 }
    pub fn call_i32_1(_addr: usize, _a: i64) -> i64 { 0 }
    pub fn mem_alloc(_n: usize) -> usize { 0 }
    pub fn mem_free(_p: usize) {}
    pub fn mem_read(_p: usize, _off: usize) -> u8 { 0 }
    pub fn mem_write(_p: usize, _off: usize, _b: u8) {}
    pub fn mem_read_n(_p: usize, _off: usize, _w: usize) -> i64 { 0 }
    pub fn mem_write_n(_p: usize, _off: usize, _v: i64, _w: usize) {}
    pub fn mem_read_f(_p: usize, _off: usize, _w: usize) -> f64 { 0.0 }
    pub fn mem_write_f(_p: usize, _off: usize, _v: f64, _w: usize) {}
    pub fn call_void_1(_addr: usize, _a: i64) {}
    pub fn call_ptr_1(_addr: usize, _a: i64) -> i64 { 0 }
}

pub use ffi_impl::*;

pub fn status_text(status: i64) -> &'static str {
    match status {
        200 => "OK", 201 => "Created", 204 => "No Content", 301 => "Moved Permanently",
        302 => "Found", 400 => "Bad Request", 403 => "Forbidden", 404 => "Not Found",
        405 => "Method Not Allowed", 500 => "Internal Server Error", 503 => "Service Unavailable",
        _ => "OK",
    }
}
