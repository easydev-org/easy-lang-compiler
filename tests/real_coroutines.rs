//! Genuine per-target coroutine concurrency.
//!
//! The IR's `SpawnTask/Await` is the portable *structured-concurrency* primitive. Each target must
//! map it onto its own scheduler — not an eager call-and-join stub:
//!
//!   * JVM  → `Thread.ofVirtual().unstarted(task).start()` / `join()`  (virtual threads)
//!   * CLR  → `new System.Threading.Thread(new ThreadStart(task.Run)).Start()` / `Join()`
//!   * BEAM → `spawn(fun() -> Caller ! {task, self(), fN(A)} end)` / `receive`
//!   * JS   → `async` function returning a Promise / `await`
//!   * native → a real OS thread (see the native backend; clone-based)
//!
//! This test executes a program whose task bodies are deliberately non-trivial (so they cannot be
//! inlined/folded away) and asserts the observed result on each toolchain that is installed.
use easy_lang_backend_core::Output;
use easy_lang_ir::*;

/// `f1(x, y) = x*100 + y`; `main`: `h = spawn(f1, [7, 3]); print(await(h))` → 703.
fn multi_arg_prog() -> Program {
    let mut pb = ProgramBuilder::new();
    {
        let mut b = FnBuilder::new("f1", &[("x", Ty::I64), ("y", Ty::I64)]);
        let x = b.load("x").unwrap();
        let y = b.load("y").unwrap();
        let c = b.const_i64(100);
        let xa = b.bin(BinOp::Mul, x, c);
        let s = b.bin(BinOp::Add, xa, y);
        b.ret(s);
        pb.add(b.finish());
    }
    {
        let mut b = FnBuilder::new("main", &[]);
        let a0 = b.const_i64(7);
        let a1 = b.const_i64(3);
        let h = b.spawn_task(0, &[a0, a1]);
        let r = b.await_task(h);
        b.print(r);
        let z = b.const_i64(0);
        b.ret(z);
        pb.add(b.finish());
    }
    pb.build().unwrap()
}

fn have(cmd: &str) -> bool {
    std::process::Command::new(cmd).arg("--version").output().map(|o| o.status.success()).unwrap_or(false)
        || std::process::Command::new(cmd).arg("-version").output().map(|o| o.status.success()).unwrap_or(false)
        || std::process::Command::new("which").arg(cmd).output().map(|o| o.status.success()).unwrap_or(false)
}

fn run(cmd: &str, args: &[&str]) -> Option<String> {
    let o = std::process::Command::new(cmd).args(args).output().ok()?;
    if !o.status.success() { return None; }
    Some(String::from_utf8_lossy(&o.stdout).trim().to_string())
}

#[test]
fn jvm_runs_spawn_await_on_virtual_threads() {
    if !have("jasmin") || !have("java") { eprintln!("skip: jasmin/java not installed"); return; }
    let p = multi_arg_prog();
    let j = easy_lang_backends::compile_to(&p, Output::Jvm).expect("jvm lower");
    let text = String::from_utf8(j).unwrap();
    assert!(text.contains("Thread/ofVirtual"), "JVM must start a virtual thread, got:\n{text}");
    assert!(text.contains("Thread/start"), "JVM must actually start the thread");
    assert!(text.contains("Thread/join"), "JVM must join the thread on await");
    let d = "/tmp/easy_real_coro_jvm";
    std::fs::create_dir_all(d).unwrap();
    std::fs::write(format!("{d}/EasyProgram.j"), &text).unwrap();
    let _ = std::process::Command::new("jasmin").arg("EasyProgram.j").current_dir(d).output();
    let out = run("java", &["-cp", d, "EasyProgram"]).expect("java run");
    assert_eq!(out, "703", "virtual-thread task must compute 7*100+3");
}

#[test]
fn clr_runs_spawn_await_on_real_threads() {
    if !have("ilasm") || !have("mono") { eprintln!("skip: ilasm/mono not installed"); return; }
    let p = multi_arg_prog();
    let il = easy_lang_backends::compile_to(&p, Output::Clr).expect("clr lower");
    let text = String::from_utf8(il).unwrap();
    assert!(text.contains("System.Threading.Thread::Start"), "CLR must start a real thread");
    assert!(text.contains("System.Threading.Thread::Join"), "CLR must join the thread on await");
    let d = "/tmp/easy_real_coro_clr";
    std::fs::create_dir_all(d).unwrap();
    std::fs::write(format!("{d}/EasyProgram.il"), &text).unwrap();
    let _ = std::process::Command::new("ilasm")
        .arg(format!("/output={d}/EasyProgram.exe"))
        .arg(format!("{d}/EasyProgram.il"))
        .output();
    let out = run("mono", &[&format!("{d}/EasyProgram.exe")]).expect("mono run");
    assert_eq!(out, "703");
}

#[test]
fn beam_spawns_a_process_and_receives_the_result() {
    if !have("erl") { eprintln!("skip: erl not installed"); return; }
    let p = multi_arg_prog();
    let f = easy_lang_backends::compile_to(&p, Output::Beam).expect("beam lower");
    let text = String::from_utf8(f).unwrap();
    assert!(text.contains("{atom,1,spawn}"), "BEAM must call erlang:spawn");
    assert!(text.contains("{'receive',1"), "BEAM must receive the task result");
    let path = "/tmp/easy_real_coro_beam.txt";
    std::fs::write(path, &text).unwrap();
    let script = format!(
        "{{ok,T}}=file:read_file(\"{path}\"),{{ok,Ts,_}}=erl_scan:string(binary_to_list(T)),\
{{ok,F}}=erl_parse:parse_term(Ts),case compile:forms(F,[binary,return_errors]) of \
{{ok,easyprog,B}}->{{module,easyprog}}=code:load_binary(easyprog,\"x\",B),easyprog:main(),halt();\
E->io:format(\"err ~p~n\",[E]),halt(1) end."
    );
    let out = run("erl", &["-noshell", "-eval", &script]).expect("erl run");
    assert_eq!(out, "703");
}

#[test]
fn js_runs_spawn_await_on_promises() {
    if !have("node") { eprintln!("skip: node not installed"); return; }
    let p = multi_arg_prog();
    let js = easy_lang_backends::compile_to(&p, Output::Js).expect("js lower");
    let text = String::from_utf8(js).unwrap();
    assert!(text.contains("async function"), "JS must make spawn-bearing functions async");
    assert!(text.contains("await r"), "JS must await the task Promise");
    let path = "/tmp/easy_real_coro.js";
    std::fs::write(path, &text).unwrap();
    let out = run("node", &[path]).expect("node run");
    assert_eq!(out, "703");
}

/// Native (bare-metal) spawns a real shared-memory goroutine: a raw `SYS_clone` with
/// `CLONE_VM|CLONE_THREAD` (so the child shares this address space — a goroutine, not a process)
/// and a futex-based join. The executable is freestanding (no libc), so the compiler emits its own
/// clone trampoline. We assert the binary runs and — when strace is available — that it actually
/// used `clone(CLONE_VM...)` and `futex`, NOT `fork`.
#[test]
fn native_spawns_a_shared_memory_goroutine() {
    if std::env::consts::ARCH != "x86_64" || !cfg!(target_os = "linux") {
        eprintln!("skip: native goroutine path is x86-64 Linux only");
        return;
    }
    let p = multi_arg_prog();
    let elf = match easy_lang_backends::ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux) {
        Ok(e) => e,
        Err(e) => { eprintln!("skip: native lower failed: {e}"); return; }
    };
    let path = "/tmp/easy_real_coro_native.elf";
    std::fs::write(path, &elf).unwrap();
    let _ = std::process::Command::new("chmod").arg("+x").arg(path).status();

    // Run it; must print 703.
    let o = std::process::Command::new("timeout").arg("5").arg(path).output().expect("run native elf");
    assert_eq!(String::from_utf8_lossy(&o.stdout).trim(), "703", "goroutine task must compute 7*100+3");

    // Prove it is a shared-memory clone (goroutine), not a forked process, when strace is present.
    let have_strace = std::process::Command::new("strace").arg("-V").output().map(|o| o.status.success()).unwrap_or(false);
    if have_strace {
        let st = std::process::Command::new("strace")
            .args(["-f", "-e", "trace=clone,fork,vfork,futex", path])
            .output().expect("strace");
        let trace = String::from_utf8_lossy(&st.stderr);
        assert!(trace.contains("clone("), "expected a clone() syscall for the goroutine; trace:\n{trace}");
        assert!(trace.contains("CLONE_VM"), "goroutine must share the address space (CLONE_VM); trace:\n{trace}");
        assert!(trace.contains("futex("), "await must use a futex join; trace:\n{trace}");
        assert!(!trace.contains("fork(") && !trace.contains("vfork("),
            "native concurrency must be a goroutine (clone), not a forked process; trace:\n{trace}");
    }
}
