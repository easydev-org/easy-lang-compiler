//! `easyc` — the easy compiler driver (host binary).
//!
//! Modes:
//!   easyc <input.fl> [-o out.elf]                 compile to easyos ELF
//!   easyc <input.fl> --check-schema <schema>      type-check against a schema
//!                                                    (multi-language interop demo:
//!                                                     types defined once in the
//!                                                     schema, imported here)

/// Build a language-independent `LibraryAbi` for a source file, dispatching by the file's
/// language (family-name extension, legacy alias accepted). Any frontend can add a case here.
fn library_abi_for_file(file: &str, src: &str) -> Result<easy_lang_frontends::library::LibraryAbi, String> {
    use easy_lang_frontends::plugin::{lang_from_ext, display_name};
    let ext = std::path::Path::new(file).extension().and_then(|e| e.to_str()).unwrap_or("");
    let abi = match lang_from_ext(ext) {
        Some("lang0001") => easy_lang_frontends::library::library_abi_from_surface(
            &easy_lang_frontends::lang0001::abi_surface(src).map_err(|e| format!("{}: {}", display_name("lang0001"), e))?),
        Some("lang0002") => easy_lang_frontends::library::library_abi_from_surface(
            &easy_lang_frontends::lang0002::abi_surface(src).map_err(|e| format!("{}: {}", display_name("lang0002"), e))?),
        Some("lang0003") => easy_lang_frontends::library::library_abi_from_surface(
            &easy_lang_frontends::lang0003::abi_surface(src).map_err(|e| format!("{}: {}", display_name("lang0003"), e))?),
        Some("lang0004") => easy_lang_frontends::library::library_abi_from_surface(
            &easy_lang_frontends::lang0004::abi_surface(src).map_err(|e| format!("{}: {}", display_name("lang0004"), e))?),
        _ => {
            let prog = easy_lang_frontends::frontend::parse(src)?;
            easy_lang_frontends::library::library_abi(&prog)
        }
    };
    Ok(abi)
}

fn main() {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    if argv.is_empty() || argv[0] == "--help" || argv[0] == "-h" { print_help(&argv); return; }
    // --surface-layout <ddl|proto|schema> <file> <type>: parse with the given
    // surface language and print the typed ABI layout (proves they share the IR).
    if argv[0] == "--surface-layout" { cmd_surface_layout(&argv); return; }

    // --abi-check-ownership <file.fl>: every export returning a heap buffer must have a paired free.
    if argv[0] == "--abi-check-ownership" {
        let file = match argv.get(1) { Some(f) => f, None => { eprintln!("usage: easyc --abi-check-ownership <lib.fl>"); std::process::exit(2); } };
        let src = std::fs::read_to_string(file).unwrap_or_else(|e| { eprintln!("read: {}", e); std::process::exit(1); });
        let abi = library_abi_for_file(file, &src).unwrap_or_else(|e| { eprintln!("{}", e); std::process::exit(1); });
        let leaks = abi.check_ownership();
        if leaks.is_empty() {
            println!("OK: all owned-buffer exports have a paired free");
        } else {
            eprintln!("LEAK: exports hand out owned resources (heap buffers and/or handles) with no paired free/release export: {}", leaks.join(", "));
            std::process::exit(6);
        }
        return;
    }

    // --abi-check-sizes <descriptor> <file.fl>: compare a descriptor's advertised @sizes
    // against the current layout of the library source -> detect struct-layout drift before link.
    if argv[0] == "--abi-check-sizes" { cmd_abi_check_sizes(&argv); return; }

    // --abi-check <descriptor> <host-major>: verify a library descriptor's ABI version is
    // compatible with the host's (same data-layout MAJOR). Prints OK / rejects.
    if argv[0] == "--abi-check" { cmd_abi_check(&argv); return; }

    // --lib-abi <file.fl> [name]: print the typed-ABI descriptor of exported fns.
    if argv[0] == "--lib-abi" {
        let file = match argv.get(1) { Some(f) => f, None => { eprintln!("usage: easyc --lib-abi <file.fl> [name]"); std::process::exit(2); } };
        let name = argv.get(2).cloned().unwrap_or_else(|| "lib".to_string());
        let src = std::fs::read_to_string(file).unwrap_or_else(|e| { eprintln!("read: {}", e); std::process::exit(1); });
        // Language-independent ABI: pick the frontend by extension. Flint (`.fl`) and Jade (`.jad`)
        // both feed the SAME descriptor generator via an `AbiSurface`; any family language can add a
        // case here by producing an AbiSurface from its own types.
        let abi = library_abi_for_file(file, &src).unwrap_or_else(|e| { eprintln!("{}", e); std::process::exit(1); });
        print!("{}", abi.render(&name));
        return;
    }

    // --layout <schema> <type>: print the schema-derived typed ABI layout.
    if argv[0] == "--layout" { cmd_layout(&argv); return; }

    // --manifest <schema>: emit the language-neutral interface manifest (WIT-style).
    if argv[0] == "--manifest" {
        let sp = match argv.get(1) { Some(a) => a, None => { eprintln!("usage: easyc --manifest <schema>"); std::process::exit(2); } };
        let src = std::fs::read_to_string(sp).unwrap_or_else(|e| { eprintln!("read: {}", e); std::process::exit(1) });
        let env = easy_lang_frontends::schema::parse(&src).unwrap_or_else(|e| { eprintln!("schema: {}", e); std::process::exit(1) });
        print!("{}", easy_lang_frontends::manifest::full_manifest(&env));
        return;
    }

    // --check-calls <schema> <iface>: type-check `recv.method(args)` calls.
    if argv[0] == "--check-calls" { cmd_check_calls(&argv); return; }

    // --gen-stubs <schema> <interface>: print the generated stub surface.
    if argv[0] == "--gen-stubs" { cmd_gen_stubs(&argv); return; }

    // --check-conformance <schema>: enforce the family invariants (Result-not-throw,
    // strong typed boundary, async/generics expressible). docs/family-charter.md §7.
    if argv[0] == "--check-conformance" {
        let sp = match argv.get(1) { Some(a) => a, None => { eprintln!("usage: easyc --check-conformance <schema>"); std::process::exit(2); } };
        let src = std::fs::read_to_string(sp).unwrap_or_else(|e| { eprintln!("read: {}", e); std::process::exit(1); });
        let env = match easy_lang_frontends::schema::parse(&src) {
            Ok(env) => env, Err(e) => { eprintln!("schema: {}", e); std::process::exit(1); }
        };
        match easy_lang_frontends::conformance::check_env(&env) {
            Ok(()) => println!("OK: {} type(s) conform (Result-not-throw, strong typed boundary, async/generics expressible)", env.names().count()),
            Err(vs) => { for v in &vs { eprintln!("conformance error: {:?}", v); } std::process::exit(1); }
        }
        return;
    }

    // --gen-handlers <file.proto> <service> [lang]: emit a handler scaffold for a
    // network IDL service (dev fills in; runtime dispatch needs no codegen).
    if argv[0] == "--gen-handlers" { cmd_gen_handlers(&argv); return; }

    // --net-idl <file.proto>: parse the network IDL and describe the services.
    if argv[0] == "--net-idl" { cmd_net_idl(&argv); return; }

    // --gorn <file.bas> [-o out] [--target linux]: compile Basalt (Go-like) by
    // lowering to Flint + the runtime prelude, then the shared backend. The runtime
    // is compiled INTO the produced binary (no interpreter, no dynamic lib).
    if argv[0] == "--gorn" { cmd_gorn(&argv); return; }
    // --gorn-jit <file.bas>: run the IR-compatible Basalt subset on the SHARED int63
    // JIT (the same engine the compiled frontends use), instead of the Flint AOT path.
    if argv[0] == "--gorn-jit" { cmd_gorn_jit(&argv); return; }

    // --gorn-faleth <file.bas>: print the lowered Flint (inspect the lowering).
    if argv[0] == "--gorn-faleth" {
        let file = match argv.get(1) { Some(f) => f, None => { eprintln!("usage: easyc --gorn-faleth <file.bas>"); std::process::exit(2); } };
        let src = std::fs::read_to_string(file).unwrap_or_else(|e| { eprintln!("read: {}", e); std::process::exit(1); });
        match easy_lang_frontends::lang0004::to_flint(&src) { Ok(f) => print!("{}", f), Err(e) => { eprintln!("lang0004: {}", e); std::process::exit(1); } }
        return;
    }



    // --run <lang> <file>: compile `<file>` in language `<lang>` (gorn5/kael5/
    // dorn5) and run it on the shared runtime (interpreter over Nodule services).
    if argv[0] == "--run" { cmd_run(&argv); return; }

    // --ssa <lang> <file>: run a language through the canonical SSA pipeline (lower_ssa ->
    // ssa::Interp). This is the unified path every migrated language shares.
    // --run-typed <langNNNN> <file>: run a language on its TYPED evaluator (e.g. the ARC
    // `live=` beacon for lang0003, which the SSA interpreter does not emit).
    if argv[0] == "--run-typed" {
        let lang_raw = argv.get(1).cloned().unwrap_or_default();
        let lang = easy_lang_frontends::plugin::resolve_lang(&lang_raw).map(|s| s.to_string()).unwrap_or(lang_raw);
        let file = match argv.get(2) { Some(f) => f.clone(), None => { eprintln!("usage: easyc --run-typed <langNNNN> <file>"); std::process::exit(2); } };
        let src = std::fs::read_to_string(&file).unwrap_or_else(|e| { eprintln!("read: {}", e); std::process::exit(1); });
        match easy_lang_frontends::plugin::builtin_by_name(&lang) {
            Some(pl) => match pl.run_typed(&src) { Ok(lines) => { for l in lines { println!("{}", l); } std::process::exit(0); } Err(e) => { eprintln!("{}: {}", lang, e); std::process::exit(1); } },
            None => { eprintln!("unknown language: {}", lang); std::process::exit(2); }
        }
    }
    if argv[0] == "--ssa" { cmd_ssa(&argv); return; }

    // --wasm <lang> <file> [-o out.wasm]: lower a program to the shared stack IR, then
    // compile it with the pluggable WASM backend (no cranelift) into a portable `.wasm`
    // module. Proves the IR is backend-independent (same IR as the native path).
    if argv[0] == "--wasm" { cmd_wasm(&argv); return; }
    if argv[0] == "--js" { cmd_js(&argv); return; }
    if argv[0] == "--emit" { cmd_emit(&argv); return; }
    if argv[0] == "--target-report" { cmd_emit_report(&argv); return; }

    // --earthvm-demo: the EXTERNAL heavy VM hosting multiple language frontends as a
    // service (connect-once, run-many), distinct from the embedded Nodule.
    // --earthvm-all: ONE heavy VM hosting the compiled languages (gorn5/kael5/
    // dorn5) AND the script VM (Opal) on a SINGLE shared runtime (one Nodule,
    // per-domain heaps). Proves "one runtime, many languages" end to end.
    // --gc-stats: run a multi-language workload on one shared runtime and print each
    // domain's GC counters (live/alloc/freed/gc-runs/policy) — unified observability.
    if argv[0] == "--gc-stats" {
        let mut g = easy_lang_frontends::earthvm::default_earthvm(5_000_000);
        let gd = g.submit("lang0005", "go", "print(6 * 7)").unwrap();
        let od = g.submit_opal("py", "let xs = [1,2,3,4,5]\nlet i = 0\nwhile i < 50 { let t = [i]\ni = i + 1 }\nprint(len(xs))").unwrap();
        g.run().unwrap();
        let _ = (gd, od);
        println!("GC stats (one runtime, {} domains):", g.rt.count());
        for (name, st) in g.rt.all_stats() { println!("  {:6} {}", name, st.line()); }
        return;
    }

    // --plugins: list the loaded language plugins (the Language-trait registry) with their
    // runtime profile, proving each language is a self-contained unit the core drives.
    if argv[0] == "--plugins" { cmd_plugins(&argv); return; }

    // --plugin-run <name> <file>: run via any registered plugin (builtin or WASM): check ->
    // lower to shared IR -> run on the shared interpreter. Proves the plugin ABI end to end.
    if argv[0] == "--plugin-run" { cmd_plugin_run(&argv); return; }

    // --demo-esm <name> <entry.js>: link a multi-file ES module graph from disk (jsomo), lower and
    // run it. Resolves relative imports, named/default/namespace bindings, re-exports and cycles.
    if argv[0] == "--demo-esm" {
        let name = argv.get(1).cloned().unwrap_or_else(|| String::from("jsomo"));
        let entry = match argv.get(2) { Some(f) => std::path::PathBuf::from(f), None => { eprintln!("usage: easyc --demo-esm <lang> <entry.js>"); std::process::exit(2); } };
        let linked = link_esm_entry(&entry).unwrap_or_else(|e| { eprintln!("{}", e); std::process::exit(1); });
        let prog = if let Some(lang) = easy_lang_frontends::plugin::builtin_by_name(&name) {
            match lang.lower_ssa(&linked) {
                Ok(p) => p,
                Err(e) => { eprintln!("lower: {}", e); std::process::exit(1); }
            }
        } else {
            let wasm_path = wasm_file(&name);
            let bytes = std::fs::read(&wasm_path).unwrap_or_else(|e| { eprintln!("language `{}` not built in and wasm unreadable ({}): {}", name, wasm_path, e); std::process::exit(2); });
            let plugin = easy_lang_frontends::wasm::WasmLangPlugin::load(&bytes, &name, "js", easy_lang_frontends::managed::GcPolicy::MarkSweep).unwrap_or_else(|e| { eprintln!("load wasm: {}", e); std::process::exit(2); });
            let l = easy_lang_frontends::plugin::Language::lower_ssa(&plugin, &linked).unwrap_or_else(|e| { eprintln!("lower: {}", e); std::process::exit(1); });
            l
        };
        match easy_lang_frontends::ssa::Interp::run_program(&prog) {
            Ok(lines) => { for l in lines { println!("{}", l); } }
            Err(e) => { eprintln!("runtime: {}", e); std::process::exit(1); }
        }
        return;
    }

    // --demo-cppmod <entry.cpp>: link a multi-file C++20 module/header-unit graph from disk
    // (cimo), lower and run it. Resolves `import name;` (name.cppm + name.cpp implementation
    // unit) and `import "header.hpp";` (header unit), then flattens the graph into one source.
    if argv[0] == "--demo-cppmod" {
        let entry = match argv.get(1) { Some(f) => std::path::PathBuf::from(f), None => { eprintln!("usage: easyc --demo-cppmod <entry.cpp>"); std::process::exit(2); } };
        let linked = link_cppmod_entry(&entry).unwrap_or_else(|e| { eprintln!("{}", e); std::process::exit(1); });
        let wasm_path = wasm_file("cimo");
        let bytes = std::fs::read(&wasm_path).unwrap_or_else(|e| { eprintln!("cimo.wasm unreadable ({}): {}", wasm_path, e); std::process::exit(2); });
        let plugin = easy_lang_frontends::wasm::WasmLangPlugin::load(&bytes, "cimo", "ci", easy_lang_frontends::managed::GcPolicy::MarkSweep).unwrap_or_else(|e| { eprintln!("load wasm: {}", e); std::process::exit(2); });
        let prog = easy_lang_frontends::plugin::Language::lower_ssa(&plugin, &linked).unwrap_or_else(|e| { eprintln!("lower: {}", e); std::process::exit(1); });
        match easy_lang_frontends::ssa::Interp::run_program(&prog) {
            Ok(lines) => { for l in lines { println!("{}", l); } }
            Err(e) => { eprintln!("runtime: {}", e); std::process::exit(1); }
        }
        return;
    }

    // --demo-cppmod-build <unit.cppm|header.hpp>: compile a C++20 module interface or header
    // unit into a precompiled BMI under `<dir>/gcm.cache/` (cimo separate compilation).
    if argv[0] == "--demo-cppmod-build" {
        let entry = match argv.get(1) { Some(f) => std::path::PathBuf::from(f), None => { eprintln!("usage: easyc --demo-cppmod-build <unit.cppm|header.hpp>"); std::process::exit(2); } };
        match build_cppmod_bmi(&entry) { Ok(p) => println!("{}", p), Err(e) => { eprintln!("{}", e); std::process::exit(1); } }
        return;
    }

    // --plugin-new <name>: scaffold a new WASM language plugin (SDK template + manifest) under
    // plugins/<name>/. Gives authors a ready-to-build starting point.
    if argv[0] == "--plugin-new" { cmd_plugin_new(&argv); return; }

    if argv[0] == "--earthvm-all" { cmd_earthvm_all(&argv); return; }

    if argv[0] == "--earthvm-demo" {
        let mut g = easy_lang_frontends::earthvm::default_earthvm(1_000_000);
        println!("EarthVm hosts: {:?}", g.languages());
        // submit ALL jobs, then run once (the VM sees them together; messaging works)
        let doms = g.submit_domains(&[
            ("lang0005", "go", "recv got\nprint(got + 1)"),
            ("lang0005", "kt", "send 41 to 0\nprintln(100 - 1)"),
            ("lang0005", "dart", "write(2 + 3)"),
        ]).unwrap();
        println!("gorn5 (recv 41 +1): {:?}", g.output(doms[0]));
        println!("kael5 (100-1): {:?}", g.output(doms[1]));
        println!("dorn5 (2+3): {:?}", g.output(doms[2]));
        return;
    }

    // --interp-demo: three language frontends running on the interpreter over the
    // shared runtime services (this is EarthVm's dev-mode execution engine; Nodule
    // itself has no interpreter — only heaps/GC/mailbox).
    if argv[0] == "--interp-demo" { cmd_interp_demo(&argv); return; }

    // --opal-on-runtime <file.op>: run an Opal program as a domain on the shared
    // Nodule runtime (output into a Nodule domain buffer, RefcountCycle policy).
    if argv[0] == "--opal-on-runtime" {
        let file = match argv.get(1) { Some(f) => f, None => { eprintln!("usage: easyc --opal-on-runtime <file.op>"); std::process::exit(2); } };
        let src = std::fs::read_to_string(file).unwrap_or_else(|e| { eprintln!("read: {}", e); std::process::exit(1); });
        match easy_lang_frontends::opal::run_on_nodule(&src, 50_000_000) {
            Ok((nod, d)) => { for line in nod.output(d) { println!("{}", line); } maybe_print_gc_stats(&nod); std::process::exit(0); }
            Err(e) => { eprintln!("opal error: {:?}", e); std::process::exit(1); }
        }
    }

    // --opal <file.op>: run an Opal (Python-like, bytecode-interpreted) script.
    if argv[0] == "--opal" { cmd_opal(&argv); return; }
    // --kael <file.kael> [--import lib] [-o out] [--target linux]: compile a Kael (Kotlin-like) program
    // to a native ELF, optionally linking exported functions from other core languages (their SSA is
    // linked in via `Program::link`, so a Kael app can call a Faleth/Ruven/... `export fn`).
    // --kael / --ruven / --sylth <file> [--import lib] [-o out] [--target linux]: compile a core
    // application/ownership language to a native ELF, linking exported functions from other core
    // languages (their SSA is linked via `Program::link`). These share one code path.
    if matches!(argv[0].as_str(), "--kael" | "--ruven" | "--sylth") { cmd_core_lang(&argv); return; }

    // --kael <file.jad>: run Jade with its real static type checker + Result/? semantics.
    if argv[0] == "--kael" {
        let file = match argv.get(1) { Some(f) => f, None => { eprintln!("usage: easyc --kael <file.jad>"); std::process::exit(2); } };
        let src = std::fs::read_to_string(file).unwrap_or_else(|e| { eprintln!("read: {}", e); std::process::exit(1); });
        match easy_lang_frontends::lang0001::run(&src) {
            Ok(lines) => { for l in lines { println!("{}", l); } std::process::exit(0); }
            Err(e) => { eprintln!("kael error: {}", e); std::process::exit(1); }
        }
    }
    // --ruven <file.gra>: Graphite is a COMPILED systems language (Rust-like). We run its
    // ownership checker, then lower to the shared backend and emit+run a native ELF.
    if argv[0] == "--ruven" {
        let file = match argv.get(1) { Some(f) => f, None => { eprintln!("usage: easyc --ruven <file.gra>"); std::process::exit(2); } };
        let src = std::fs::read_to_string(file).unwrap_or_else(|e| { eprintln!("read: {}", e); std::process::exit(1); });
        let elf = match easy_lang_frontends::lang0002::compile(&src, easy_elf::Target::Linux) {
            Ok(b) => b,
            Err(e) => { eprintln!("ruven error: {}", e); std::process::exit(1); }
        };
        let path = format!("/tmp/easyc_graphite_{}.elf", elf.len());
        std::fs::write(&path, &elf).unwrap();
        std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
        eprintln!("[aot] {} bytes native (ruven -> Flint backend)", elf.len());
        let st = std::process::Command::new(&path).status().unwrap();
        let _ = std::fs::remove_file(&path);
        std::process::exit(st.code().unwrap_or(0) & 0xff);
    }
    // --ruven-faleth <file.gra>: show the lowered Flint (ownership-checked) source.
    if argv[0] == "--ruven-faleth" {
        let file = match argv.get(1) { Some(f) => f, None => { eprintln!("usage: easyc --ruven-faleth <file.gra>"); std::process::exit(2); } };
        let src = std::fs::read_to_string(file).unwrap_or_else(|e| { eprintln!("read: {}", e); std::process::exit(1); });
        match easy_lang_frontends::lang0002::to_flint(&src) {
            Ok(f) => { print!("{}", f); std::process::exit(0); }
            Err(e) => { eprintln!("ruven error: {}", e); std::process::exit(1); }
        }
    }
    // --sylth <file.qtz>: run Quartz with its real ARC (refcount + deinit + value types).
    if argv[0] == "--sylth" {
        let file = match argv.get(1) { Some(f) => f, None => { eprintln!("usage: easyc --sylth <file.qtz>"); std::process::exit(2); } };
        let src = std::fs::read_to_string(file).unwrap_or_else(|e| { eprintln!("read: {}", e); std::process::exit(1); });
        match easy_lang_frontends::lang0003::run(&src) {
            Ok(lines) => { for l in lines { println!("{}", l); } std::process::exit(0); }
            Err(e) => { eprintln!("sylth error: {}", e); std::process::exit(1); }
        }
    }
    // --diamond <file.dia>: run Diamond (type classes + lazy evaluation).
    if argv[0] == "--diamond" { run_script_lang(&argv, "--diamond", "diamond", "dia"); }
    // --amber <file.amb>: run Amber (event loop + microtasks + generational GC).
    if argv[0] == "--amber" { run_script_lang(&argv, "--amber", "amber", "amb"); }
    // --fluorite <file.flu>: run Fluorite (algebraic effects + handlers + resume).
    if argv[0] == "--fluorite" { run_script_lang(&argv, "--fluorite", "fluorite", "flu"); }
    // --onyx <file.onyx>: run Onyx (isolate actors + supervision + selective receive).
    if argv[0] == "--onyx" { run_script_lang(&argv, "--onyx", "onyx", "onyx"); }
    // --tourmaline <file.tou>: run Tourmaline (n-dim arrays + broadcast + multiple dispatch).
    if argv[0] == "--tourmaline" { run_script_lang(&argv, "--tourmaline", "tourmaline", "tou"); }
    // --slate <file.slt>: run Slate (persistent immutable structures + STM transactions).
    if argv[0] == "--slate" { run_script_lang(&argv, "--slate", "slate", "slt"); }
    // --mica <file.mic>: run Mica (structural + gradual typing).
    if argv[0] == "--mica" { run_script_lang(&argv, "--mica", "mica", "mic"); }
    // --spinel <file.spn>: run Spinel (implicit/`given` type-class resolution).
    if argv[0] == "--spinel" { run_script_lang(&argv, "--spinel", "spinel", "spn"); }
    // --obsidian <file.obs>: run Obsidian (Hindley-Milner inference + modules/functors).
    if argv[0] == "--obsidian" { run_script_lang(&argv, "--obsidian", "obsidian", "obs"); }
    // --opal-bc <file.op>: print the Opal bytecode (disassembly).
    if argv[0] == "--opal-bc" {
        let file = match argv.get(1) { Some(f) => f, None => { eprintln!("usage: easyc --opal-bc <file.op>"); std::process::exit(2); } };
        let src = std::fs::read_to_string(file).unwrap_or_else(|e| { eprintln!("read: {}", e); std::process::exit(1); });
        match easy_lang_frontends::opal::compile_to_bytecode(&src) {
            Ok((code, n)) => { for (i, ins) in code.iter().enumerate() { println!("{:4} {:?}", i, ins); } println!("({} slots)", n); }
            Err(e) => { eprintln!("opal error: {:?}", e); std::process::exit(1); }
        }
        return;
    }

    // --json-roundtrip <schema> <type>: demonstrate the SHARED, schema-driven JSON
    // codec (one implementation serves every language and every schema type).
    if argv[0] == "--json-roundtrip" { cmd_json_roundtrip(&argv); return; }

    // --check-version <deprecations-file> <at-version> [present-item,...]:
    // enforce the family version/deprecation policy (docs/family-charter.md §4).
    if argv[0] == "--check-version" { cmd_check_version(&argv); return; }

    // --module-abi <file.fl> [name] [lang]: emit the LANGUAGE-NEUTRAL module IR
    // text (interface) that other easy-family languages import.
    if argv[0] == "--module-abi" {
        let file = match argv.get(1) { Some(f) => f, None => { eprintln!("usage: easyc --module-abi <file.fl> [name] [lang]"); std::process::exit(2); } };
        let name = argv.get(2).cloned().unwrap_or_else(|| "module".to_string());
        let lang = argv.get(3).cloned().unwrap_or_else(|| "lang0000".to_string());
        let src = std::fs::read_to_string(file).unwrap_or_else(|e| { eprintln!("read: {}", e); std::process::exit(1); });
        match easy_lang_frontends::module_ir_text(&name, &src, &lang) {
            Ok(t) => print!("{}", t),
            Err(e) => { eprintln!("module error: {}", e); std::process::exit(1); }
        }
        return;
    }

    let input = &argv[0];
    let mut output: Option<String> = None;
    let mut imports: Vec<String> = Vec::new();
    let mut check_schema: Option<String> = None;
    let mut schema_path: Option<String> = None;
    let mut target = easy_elf::Target::Easyos;
    let mut emit_abi_version = false;
    let mut i = 1;
    while i < argv.len() {
        match argv[i].as_str() {
            "-o" => { output = argv.get(i + 1).cloned(); i += 2; }
            "--check-schema" => { check_schema = argv.get(i + 1).cloned(); i += 2; }
            "--schema" => { schema_path = argv.get(i + 1).cloned(); i += 2; }
            "--import" => {
                let p = argv.get(i + 1).cloned().unwrap_or_default();
                imports.push(p); i += 2;
            }
            "--target" => {
                target = match argv.get(i + 1).map(|s| s.as_str()) {
                    Some("linux") => easy_elf::Target::Linux,
                    Some("easyos") | None => easy_elf::Target::Easyos,
                    Some(other) => { eprintln!("unknown target: {}", other); std::process::exit(2); }
                };
                i += 2;
            }
            "--emit-abi-version" => { emit_abi_version = true; i += 1; }
            other => { eprintln!("unknown arg: {}", other); std::process::exit(2); }
        }
    }

    let src = match std::fs::read_to_string(input) {
        Ok(s) => s,
        Err(e) => { eprintln!("read error: {}", e); std::process::exit(1); }
    };

    // Dispatch non-Faleth sources by extension: lower them to Faleth (their canonical on-ramp), then
    // run the shared backend. This lets any core language compile via the plain `easyc <file>` form.
    let ext = std::path::Path::new(input).extension().and_then(|e| e.to_str()).unwrap_or("");
    // SSA-based core languages (Kael/Ruven/Sylth): compile directly to SSA, link imported modules by
    // extension, and emit one ELF — so the plain `easyc <file> [--import lib]` form works for them.
    let ssa_lang = match easy_lang_frontends::plugin::lang_from_ext(ext) {
        Some(l @ ("lang0001" | "lang0002" | "lang0003" | "lang0004")) => Some(l),
        _ => None,
    };
    if let Some(lang) = ssa_lang {
        let mut app = match lang {
            "lang0002" => easy_lang_frontends::lang0002::lower_ssa(&src),
            "lang0003" => easy_lang_frontends::lang0003::lower_ssa(&src),
            "lang0004" => easy_lang_frontends::lang0004::to_ssa(&src),
            _ => easy_lang_frontends::lang0001::lower_ssa(&src),
        }.unwrap_or_else(|e| { eprintln!("{}: {}", easy_lang_frontends::plugin::display_name(lang), e); std::process::exit(1); });
        for ip in &imports {
            let msrc = std::fs::read_to_string(ip).unwrap_or_else(|e| { eprintln!("import read ({}): {}", ip, e); std::process::exit(1); });
            let mext = std::path::Path::new(ip).extension().and_then(|e| e.to_str()).unwrap_or("");
            let lib = match easy_lang_frontends::plugin::lang_from_ext(mext) {
                Some("lang0004") => easy_lang_frontends::lang0004::to_ssa(&msrc),
                Some("lang0002") => easy_lang_frontends::lang0002::lower_ssa(&msrc),
                Some("lang0003") => easy_lang_frontends::lang0003::lower_ssa(&msrc),
                Some("lang0001") => easy_lang_frontends::lang0001::lower_ssa(&msrc),
                _ => easy_lang_frontends::lang0000_ssa::lower_ssa(&msrc),
            }.unwrap_or_else(|e| { eprintln!("import lower ({}): {}", ip, e); std::process::exit(1); });
            app.link("", lib).unwrap_or_else(|e| { eprintln!("link ({}): {}", ip, e); std::process::exit(1); });
        }
        let elf = easy_lang_frontends::ssa_native::compile_program_elf_for(&app, target).unwrap_or_else(|e| { eprintln!("compile: {}", e); std::process::exit(1); });
        let stem = std::path::Path::new(input).file_stem().and_then(|s| s.to_str()).unwrap_or(input);
        let out = output.clone().unwrap_or_else(|| format!("{}.elf", stem));
        std::fs::write(&out, &elf).unwrap_or_else(|e| { eprintln!("write: {}", e); std::process::exit(1); });
        println!("compiled {} -> {} ({} bytes)", input, out, elf.len());
        std::process::exit(0);
    }

    let src = match easy_lang_frontends::plugin::lang_from_ext(ext) {
        Some("lang0004") => match easy_lang_frontends::lang0004::to_flint(&src) { Ok(f) => f, Err(e) => { eprintln!("{}: {}", easy_lang_frontends::plugin::display_name("lang0004"), e); std::process::exit(1); } },
        _ => src,
    };

    // Multi-language interop: import a schema's shared types and type-check.
    if let Some(sp) = check_schema {
        let schema_src = match std::fs::read_to_string(&sp) {
            Ok(s) => s,
            Err(e) => { eprintln!("schema read error: {}", e); std::process::exit(1); }
        };
        let env = match easy_lang_frontends::schema::parse(&schema_src) {
            Ok(env) => env,
            Err(e) => { eprintln!("schema error: {}", e); std::process::exit(1); }
        };
        match easy_lang_frontends::interop::check_program(&src, &env) {
            Ok(lets) => {
                println!("OK: {} annotation(s) type-check against {} ({} schema type(s)):",
                         lets.len(), sp, env.names().count());
                for l in &lets {
                    println!("  let {}: {}", l.name, easy_lang_frontends::types::type_name(&l.ty));
                }
            }
            Err(e) => { eprintln!("type error: {}", e); std::process::exit(1); }
        }
        return;
    }

    // Normal compile.
    // `--emit-abi-version`: append a canonical `abi_version() -> i64` carrying the packed data-layout
    // version, so the compiled binary self-describes its ABI (a host calls it to read the version).
    let src = if emit_abi_version {
        let mut s2 = src.clone();
        s2.push('\n');
        s2.push_str(&easy_lang_frontends::library::abi_version_fn_src());
        s2
    } else { src };
    let output = output.unwrap_or_else(|| {
        let stem = input.strip_suffix(".fl").unwrap_or(input);
        format!("{}.elf", stem)
    });
    let result = if let Some(sp) = schema_path.clone() {
        let schema_src = match std::fs::read_to_string(&sp) {
            Ok(s) => s, Err(e) => { eprintln!("schema read error: {}", e); std::process::exit(1); }
        };
        match easy_lang_frontends::schema::parse(&schema_src) {
            Ok(env) => easy_lang_frontends::compile_source_with_schema(&src, &env, target),
            Err(e) => { eprintln!("schema error: {}", e); std::process::exit(1); }
        }
    } else if imports.is_empty() {
        easy_lang_frontends::compile_source_for(&src, target)
    } else {
        let mut sources = Vec::new();
        for path in &imports {
            match std::fs::read_to_string(path) {
                Ok(s2) => {
                    let name = std::path::Path::new(path)
                        .file_stem().and_then(|s| s.to_str()).unwrap_or("module").to_string();
                    sources.push((name, s2));
                }
                Err(e) => { eprintln!("import read error ({}): {}", path, e); std::process::exit(1); }
            }
        }
        easy_lang_frontends::compile_source_with_modules(&src, &sources, target)
    };
    match result {
        Ok(elf) => {
            if let Err(e) = std::fs::write(&output, &elf) {
                eprintln!("write error: {}", e);
                std::process::exit(1);
            }
            println!("compiled {} -> {} ({} bytes)", input, output, elf.len());
        }
        Err(e) => { eprintln!("compile error: {}", e); std::process::exit(1); }
    }
}
/// CLI: --gorn
fn cmd_gorn(argv: &[String]) {
        let file = match argv.get(1) { Some(f) => f, None => { eprintln!("usage: easyc --gorn <file.bas> [-o out] [--target linux]"); std::process::exit(2); } };
        let src = std::fs::read_to_string(file).unwrap_or_else(|e| { eprintln!("read: {}", e); std::process::exit(1); });
        let mut out: Option<String> = None;
        let mut target = easy_elf::Target::Easyos;
        let mut imports: Vec<String> = Vec::new();
        let mut j = 2;
        while j < argv.len() {
            match argv[j].as_str() {
                "-o" => { out = argv.get(j + 1).cloned(); j += 2; }
                "--import" => { imports.push(argv.get(j + 1).cloned().unwrap_or_default()); j += 2; }
                "--target" => { target = if argv.get(j + 1).map(|s| s == "linux").unwrap_or(false) { easy_elf::Target::Linux } else { easy_elf::Target::Easyos }; j += 2; }
                other => { eprintln!("unknown arg: {}", other); std::process::exit(2); }
            }
        }
        let faleth_src = match easy_lang_frontends::lang0004::to_flint(&src) { Ok(f) => f, Err(e) => { eprintln!("lang0004: {}", e); std::process::exit(1); } };
        let out = out.unwrap_or_else(|| format!("{}.elf", file.strip_suffix(".bas").unwrap_or(file)));
        let result = if imports.is_empty() {
            easy_lang_frontends::compile_source_for(&faleth_src, target)
        } else {
            let mut sources = Vec::new();
            for ip in &imports {
                match std::fs::read_to_string(ip) {
                    Ok(s2) => { let name = std::path::Path::new(ip).file_stem().and_then(|s| s.to_str()).unwrap_or("m").to_string(); sources.push((name, s2)); }
                    Err(e) => { eprintln!("import read ({}): {}", ip, e); std::process::exit(1); }
                }
            }
            easy_lang_frontends::compile_source_with_modules(&faleth_src, &sources, target)
        };
        match result {
            Ok(elf) => { if let Err(e) = std::fs::write(&out, &elf) { eprintln!("write: {}", e); std::process::exit(1); } println!("compiled {} -> {} ({} bytes, runtime included)", file, out, elf.len()); }
            Err(e) => { eprintln!("compile error: {}", e); std::process::exit(1); }
        }
}

/// CLI: --ssa
fn cmd_ssa(argv: &[String]) {
        // Languages are named by their magic family name (case-insensitive); the old short ids are
        // still accepted as aliases so existing scripts keep working.
        let raw = argv.get(1).cloned().unwrap_or_default();
        let lang = easy_lang_frontends::plugin::resolve_lang(&raw).unwrap_or_else(|| { eprintln!("--ssa: unknown language `{}` — core names: Faleth|Kael|Ruven|Sylth|Gorn (+ frozen probe names)", raw); std::process::exit(2); }).to_string();
        let file = match argv.get(2) { Some(f) => f.clone(), None => { eprintln!("usage: easyc --ssa <name> <file>"); std::process::exit(2); } };
        let src = std::fs::read_to_string(&file).unwrap_or_else(|e| { eprintln!("read: {}", e); std::process::exit(1); });
        // Enable legacy probes when a (non-core) probe name/alias is requested.
        let prog = match easy_lang_frontends::plugin::builtin_by_name(lang.as_str()) {
            Some(pl) => pl.lower_ssa(&src).map_err(|e| format!("{}", e)),
            None => { eprintln!("--ssa: unknown language `{}`", raw); std::process::exit(2); }
        };
        let mut prog = match prog { Ok(p) => p, Err(e) => { eprintln!("{}: {}", easy_lang_frontends::plugin::lang_label(&lang), e); std::process::exit(1); } };
        // --import <file.fl> ... : link Flint-written modules into this program at the SSA
        // level (generic "any language reuses the Flint stdlib"). name = file stem.
        for j in 3..argv.len() {
            if argv[j].as_str() == "--import" {
                if let Some(imp) = argv.get(j + 1) {
                    let msrc = match std::fs::read_to_string(imp) { Ok(x) => x, Err(e) => { eprintln!("import read ({}): {}", imp, e); std::process::exit(1); } };
                    let name = std::path::Path::new(imp).file_stem().and_then(|s| s.to_str()).unwrap_or("m").to_string();
                    let module = match easy_lang_frontends::lang0000_ssa::lower_ssa(&msrc) { Ok(p) => p, Err(e) => { eprintln!("import lower ({}): {}", imp, e); std::process::exit(1); } };
                    if let Err(e) = prog.link(&format!("{}_", name), module) { eprintln!("link ({}): {}", imp, e); std::process::exit(1); }
                }
            }
        }
        let ran = if lang == "lang0011" {
            easy_lang_frontends::ssa::Interp::run_event_loop(&prog)
        } else {
            easy_lang_frontends::ssa::Interp::run_program_full(&prog)
        };
        match ran {
            Ok(it) => {
                // Show the magic-ore display name alongside the stable id (e.g. "Emberhore Flint (faleth)").
                eprintln!("[{}]", easy_lang_frontends::plugin::display_name(lang.as_str()));
                for l in &it.output { println!("{}", l); }
                if lang == "lang0003" { println!("live={}", it.live_objects()); }
                if lang == "lang0011" { println!("young={} old={}", it.young_live(), it.old_live()); }
                std::process::exit(0);
            }
            Err(e) => { eprintln!("runtime: {}", e); std::process::exit(1); }
        }
    }

/// CLI: --plugin-run
fn cmd_plugin_run(argv: &[String]) {
        let name = argv.get(1).cloned().unwrap_or_default();
        let file = match argv.get(2) { Some(f) => f.clone(), None => { eprintln!("usage: easyc --plugin-run <name> <file>"); std::process::exit(2); } };
        let src = std::fs::read_to_string(&file).unwrap_or_else(|e| { eprintln!("read: {}", e); std::process::exit(1); });
        // Build registry from plugins/ (manifests + wasm bytes) if present.
        let mut reg = easy_lang_frontends::plugin::Registry::new();
        let mut loaded_from_disk = false;
        if let Ok(rd) = std::fs::read_dir("plugins") {
            let mut files = Vec::new();
            for ent in rd.flatten() {
                let p = ent.path().join("plugin.toml");
                if let Ok(text) = std::fs::read_to_string(&p) { files.push((p.to_string_lossy().into_owned(), text)); }
            }
            if !files.is_empty() {
                if let Ok(h) = easy_lang_frontends::plugin::PluginHost::from_manifests(&files) {
                    let mut wasm = Vec::new();
                    for m in &h.manifests { if m.entry.ends_with(".wasm") { if let Ok(b) = std::fs::read(format!("plugins/{}/{}", m.name, m.entry)) { wasm.push((m.name.clone(), b)); } } }
                    h.register_all(&mut reg, &wasm);
                    loaded_from_disk = true;
                }
            }
        }
        if !loaded_from_disk { let g = easy_lang_frontends::earthvm::default_earthvm(1_000_000); for n in g.plugins.names() { if let Some(p) = easy_lang_frontends::plugin::builtin_by_name(&n) { reg.add(p); } } }
        // Prefer a built core-language wasm plugin for this name, if one exists. A present-but-
        // invalid .wasm is a hard error (don't silently fall back to the builtin).
        for (id, bytes) in &discover_core_wasm_plugins() {
            if *id == name {
                let ext = easy_lang_frontends::plugin::ident_of(id);
                match easy_lang_frontends::wasm::WasmLangPlugin::load(bytes, id, ext, easy_lang_frontends::managed::GcPolicy::MarkSweep) {
                    Ok(p) => { reg.add(Box::new(p)); }
                    Err(e) => { eprintln!("wasm plugin `{}` failed to load: {}", id, e); std::process::exit(1); }
                }
            }
        }
        let plugin = match reg.get(&name) { Some(p) => p, None => { eprintln!("no plugin `{}`", name); std::process::exit(2); } };
        if let Err(e) = plugin.check(&src) { eprintln!("{} rejected: {}", name, e); std::process::exit(1); }
        // Prefer the canonical SSA pipeline; fall back to the legacy stack IR, then run_typed.
        if let Ok(ssa) = plugin.lower_ssa(&src) {
            match easy_lang_frontends::ssa::Interp::run_program(&ssa) {
                Ok(lines) => { eprintln!("[plugin {} -> ssa]", name); for l in lines { println!("{}", l); } std::process::exit(0); }
                Err(e) => { eprintln!("runtime: {}", e); std::process::exit(1); }
            }
        }
        // No SSA lowering: typed plugins fall back to their own evaluator.
        match plugin.run_typed(&src) {
            Ok(lines) => { for l in lines { println!("{}", l); } std::process::exit(0); }
            Err(e) => { eprintln!("{}: {}", name, e); std::process::exit(1); }
        }
    }

/// CLI: --wasm
fn cmd_wasm(argv: &[String]) {
        let lang_raw = argv.get(1).cloned().unwrap_or_default();
        let lang = easy_lang_frontends::plugin::resolve_lang(&lang_raw).map(|s| s.to_string()).unwrap_or(lang_raw);
        let file = match argv.get(2) { Some(f) => f.clone(), None => { eprintln!("usage: easyc --wasm <lang> <file> [-o out.wasm]"); std::process::exit(2); } };
        let src = std::fs::read_to_string(&file).unwrap_or_else(|e| { eprintln!("read: {}", e); std::process::exit(1); });
        let ssa: Result<easy_lang_frontends::ssa::Program, String> = match easy_lang_frontends::plugin::builtin_by_name(lang.as_str()) {
            Some(pl) => pl.lower_ssa(&src).map_err(|e| format!("{}", e)),
            None => { eprintln!("unknown language: {}", lang); std::process::exit(2); }
        };
        let prog = match ssa { Ok(p) => p, Err(e) => { eprintln!("compile error: {}", e); std::process::exit(1); } };
        let bytes = match easy_lang_frontends::compile_to(&prog, easy_lang_frontends::target::Output::Wasm) {
            Ok(b) => b,
            Err(e) => { eprintln!("wasm backend: {}", e); std::process::exit(1); }
        };
        let out = if let Some(pos) = argv.iter().position(|a| a == "-o") {
            argv.get(pos + 1).cloned().unwrap_or_else(|| "out.wasm".to_string())
        } else { "out.wasm".to_string() };
        if let Err(e) = std::fs::write(&out, &bytes) { eprintln!("write {}: {}", out, e); std::process::exit(1); }
        eprintln!("[wasm] wrote {} ({} bytes)", out, bytes.len());
        std::process::exit(0);
    }

fn cmd_js(argv: &[String]) {
        let lang_raw = argv.get(1).cloned().unwrap_or_default();
        let lang = easy_lang_frontends::plugin::resolve_lang(&lang_raw).map(|s| s.to_string()).unwrap_or(lang_raw);
        let file = match argv.get(2) { Some(f) => f.clone(), None => { eprintln!("usage: easyc --js <lang> <file> [-o out.js]"); std::process::exit(2); } };
        let src = std::fs::read_to_string(&file).unwrap_or_else(|e| { eprintln!("read: {}", e); std::process::exit(1); });
        let ssa: Result<easy_lang_frontends::ssa::Program, String> = match easy_lang_frontends::plugin::builtin_by_name(lang.as_str()) {
            Some(pl) => pl.lower_ssa(&src).map_err(|e| format!("{}", e)),
            None => { eprintln!("unknown language: {}", lang); std::process::exit(2); }
        };
        let prog = match ssa { Ok(p) => p, Err(e) => { eprintln!("compile error: {}", e); std::process::exit(1); } };
        let bytes = match easy_lang_frontends::compile_to(&prog, easy_lang_frontends::target::Output::Js) {
            Ok(b) => b,
            Err(e) => { eprintln!("js backend: {}", e); std::process::exit(1); }
        };
        let out = if let Some(pos) = argv.iter().position(|a| a == "-o") {
            argv.get(pos + 1).cloned().unwrap_or_else(|| "out.js".to_string())
        } else { "out.js".to_string() };
        if let Err(e) = std::fs::write(&out, &bytes) { eprintln!("write {}: {}", out, e); std::process::exit(1); }
        eprintln!("[js] wrote {} ({} bytes)", out, bytes.len());
        std::process::exit(0);
    }

/// Parse a CLI target name (`native|wasm|js|jvm|clr|beam`) into an [`Output`].
fn parse_output(name: &str) -> Option<easy_lang_frontends::target::Output> {
    use easy_lang_frontends::target::Output;
    Some(match name {
        "native" | "elf" => Output::Native,
        "wasm" => Output::Wasm,
        "js" => Output::Js,
        "jvm" | "class" => Output::Jvm,
        "clr" | "il" => Output::Clr,
        "beam" | "erl" => Output::Beam,
        _ => return None,
    })
}

/// Default file extension for an output (used when `-o` is omitted).
fn output_ext(o: easy_lang_frontends::target::Output) -> &'static str {
    use easy_lang_frontends::target::Output;
    match o {
        Output::Native => "elf",
        Output::Wasm => "wasm",
        Output::Js => "js",
        Output::Jvm => "j",
        Output::Clr => "il",
        Output::Beam => "beam_ast",
    }
}

/// CLI: --emit <lang> <file> <native|wasm|js|jvm|clr|beam> [-o out]
///
/// The single, target-agnostic emit command. It lowers the language to the shared SSA IR and asks
/// the backend registry for that output — so every registered target (including the managed VMs)
/// is reachable from the command line, not just native/wasm/js.
fn cmd_emit(argv: &[String]) {
    let usage = "usage: easyc --emit <lang> <file> <native|wasm|js|jvm|clr|beam> [-o out]";
    let lang_raw = argv.get(1).cloned().unwrap_or_default();
    let lang = easy_lang_frontends::plugin::resolve_lang(&lang_raw).map(|s| s.to_string()).unwrap_or(lang_raw);
    let file = match argv.get(2) { Some(f) => f.clone(), None => { eprintln!("{}", usage); std::process::exit(2); } };
    let out_name = match argv.get(3) { Some(o) => o.clone(), None => { eprintln!("{}", usage); std::process::exit(2); } };
    let want = match parse_output(&out_name) { Some(o) => o, None => { eprintln!("unknown output `{}` (want native|wasm|js|jvm|clr|beam)", out_name); std::process::exit(2); } };
    let src = std::fs::read_to_string(&file).unwrap_or_else(|e| { eprintln!("read: {}", e); std::process::exit(1); });
    let pl = match easy_lang_frontends::plugin::builtin_by_name(lang.as_str()) {
        Some(pl) => pl,
        None => { eprintln!("unknown language: {}", lang); std::process::exit(2); }
    };
    let prog = match pl.lower_ssa(&src) {
        Ok(p) => p,
        Err(e) => { eprintln!("compile error lowering {}: {}", lang, e); std::process::exit(1); }
    };
    let bytes = match easy_lang_frontends::compile_to_for_language(&*pl, &prog, want) {
        Ok(b) => b,
        Err(e) => { eprintln!("{} backend: {}", out_name, e); std::process::exit(1); }
    };
    let out = if let Some(pos) = argv.iter().position(|a| a == "-o") {
        argv.get(pos + 1).cloned().unwrap_or_else(|| format!("out.{}", output_ext(want)))
    } else {
        format!("out.{}", output_ext(want))
    };
    if let Err(e) = std::fs::write(&out, &bytes) { eprintln!("write {}: {}", out, e); std::process::exit(1); }
    eprintln!("[{}] wrote {} ({} bytes)", out_name, out, bytes.len());
    std::process::exit(0);
}

/// CLI: --target-report <lang> <file> [native|wasm|js|jvm|clr|beam]
///
/// With no target: report which registered targets accept the program (the *capability* answer).
/// With a target: explain precisely why it is (not) accepted, using the same `why_not` diagnostic
/// the compiler's gate uses — so a missing-feature list and a fine-grained instruction rejection
/// are both surfaced.
fn cmd_emit_report(argv: &[String]) {
    let usage = "usage: easyc --target-report <lang> <file> [native|wasm|js|jvm|clr|beam]";
    let lang_raw = argv.get(1).cloned().unwrap_or_default();
    let lang = easy_lang_frontends::plugin::resolve_lang(&lang_raw).map(|s| s.to_string()).unwrap_or(lang_raw);
    let file = match argv.get(2) { Some(f) => f.clone(), None => { eprintln!("{}", usage); std::process::exit(2); } };
    let src = std::fs::read_to_string(&file).unwrap_or_else(|e| { eprintln!("read: {}", e); std::process::exit(1); });
    let prog = match easy_lang_frontends::plugin::builtin_by_name(lang.as_str()).and_then(|pl| pl.lower_ssa(&src).ok()) {
        Some(p) => p,
        None => { eprintln!("compile error lowering {}", lang); std::process::exit(1); }
    };
    let set = easy_lang_frontends::ssa_backends_default();
    let feats = easy_lang_frontends::target::program_features(&prog);
    println!("program uses: {:?}", feats.iter().map(|f| f.name()).collect::<Vec<_>>());

    if let Some(out_name) = argv.get(3) {
        let want = match parse_output(out_name) { Some(o) => o, None => { eprintln!("unknown output `{}` (want native|wasm|js|jvm|clr|beam)", out_name); std::process::exit(2); } };
        // language target declaration gate
        if let Some(pl) = easy_lang_frontends::plugin::builtin_by_name(lang.as_str()) {
            let tw = match want {
                easy_lang_frontends::target::Output::Native => easy_lang_frontends::plugin::Target::Native,
                easy_lang_frontends::target::Output::Wasm => easy_lang_frontends::plugin::Target::Wasm,
                easy_lang_frontends::target::Output::Js => easy_lang_frontends::plugin::Target::Js,
                easy_lang_frontends::target::Output::Jvm => easy_lang_frontends::plugin::Target::Jvm,
                easy_lang_frontends::target::Output::Clr => easy_lang_frontends::plugin::Target::Clr,
                easy_lang_frontends::target::Output::Beam => easy_lang_frontends::plugin::Target::Beam,
            };
            if !pl.supported_outputs().contains(&tw) {
                let names: Vec<&str> = pl.supported_outputs().iter().map(|t| t.name()).collect();
                println!("RESULT: BLOCKED — language `{}` does not support target `{}` (supports: {})", lang, tw.name(), names.join(", "));
                std::process::exit(3);
            }
        }
        let be = match set.by_output(want) {
            Some(b) => b,
            None => { eprintln!("no backend registered for {:?}", want); std::process::exit(1); }
        };
        println!("target: {:?} ({})", want, be.id());
        match easy_lang_frontends::target::why_not(be, &prog) {
            None => println!("RESULT: OK — this program is entirely within the {:?} capabilities", want),
            Some(why) => { println!("RESULT: BLOCKED — {}", why); std::process::exit(3); }
        }
    } else {
        use easy_lang_frontends::target::Output;
        let mut any = false;
        for o in [Output::Native, Output::Jvm, Output::Clr, Output::Beam, Output::Wasm, Output::Js] {
            if let Some(be) = set.by_output(o) {
                let ok = easy_lang_frontends::target::why_not(be, &prog).is_none();
                if ok { any = true; }
                println!("  {:<7} {:<24} {}", format!("{:?}", o), be.id(), if ok { "OK" } else { "blocked" });
            }
        }
        if !any { std::process::exit(3); }
    }
    std::process::exit(0);
}

/// CLI: --run
fn cmd_run(argv: &[String]) {
        // --run executes a language on the shared runtime.
        // them for this path (normal compile/ssa of core languages is unaffected).
        // Accept a family name (case-insensitive) or the legacy short id.
        let raw = argv.get(1).cloned().unwrap_or_default();
        let lang = easy_lang_frontends::plugin::resolve_lang(&raw).unwrap_or_else(|| { eprintln!("--run: unknown language `{}` — core names: Faleth|Kael|Ruven|Sylth|Gorn", raw); std::process::exit(2); }).to_string();
        eprintln!("[{}]", easy_lang_frontends::plugin::display_name(&lang));
        let file = match argv.get(2) { Some(f) => f.clone(), None => { eprintln!("usage: easyc --run <name> <file>"); std::process::exit(2); } };
        let src = std::fs::read_to_string(&file).unwrap_or_else(|e| { eprintln!("read: {}", e); std::process::exit(1); });
        // EVERY language lowers directly to SSA via its canonical frontend (no stack IR,
        // no per-language conversion). Opal falls back to its runtime only for the
        // generator/async/network subset that has no SSA model.
        let ssa = match easy_lang_frontends::plugin::builtin_by_name(lang.as_str()) {
            Some(p) => match p.lower_ssa(&src) { Ok(prog) => prog, Err(e) => { eprintln!("compile error: {}", e); std::process::exit(1); } },
            None => { eprintln!("unknown language: {}", lang); std::process::exit(2); }
        };
        match easy_lang_frontends::ssa::Interp::run_program(&ssa) {
            Ok(lines) => { eprintln!("[aot] (ssa)"); for l in lines { println!("{}", l); } std::process::exit(0); }
            Err(e) => { eprintln!("runtime error: {}", e); std::process::exit(1); }
        }
    }

/// CLI: --opal
fn cmd_opal(argv: &[String]) {
        let file = match argv.get(1) { Some(f) => f, None => { eprintln!("usage: easyc --opal <file.op>"); std::process::exit(2); } };
        let src = std::fs::read_to_string(file).unwrap_or_else(|e| { eprintln!("read: {}", e); std::process::exit(1); });
        // Unified SSA pipeline: lower the Opal bytecode DIRECTLY to SSA and run on the SSA
        // interpreter. The scalar / control-flow / container subset covers ordinary scripts;
        // generators / async / network (which need suspendable continuations + a TCP host)
        // make `to_ssa` return `Err`, and we fall back to Opal's own runtime below.
        if let Ok(ssa) = easy_lang_frontends::opal::to_ssa(&src) {
            if let Ok(lines) = easy_lang_frontends::ssa::Interp::run_program(&ssa) {
                eprintln!("[aot] (ssa)");
                for line in lines { println!("{}", line); }
                if std::env::var_os("EASYC_GC_STATS").is_some() {
                    eprintln!("[gc] opal ssa: collected (shared runtime)");
                }
                std::process::exit(0);
            }
        }
        // Container/network programs: Opal runs them on its own runtime (shared Nodule heap
        // + TCP host). Non-network programs already ran on the SSA pipeline above.
        let mut host = TcpHost;
        match easy_lang_frontends::opal::run_with_host_nodule(&src, 50_000_000, &mut host) {
            Ok((o, nod, _d)) => { for line in &o.stdout { println!("{}", line); } maybe_print_gc_stats(&nod); std::process::exit((o.exit & 0xff) as i32); }
            Err(e) => { eprintln!("opal error: {:?}", e); std::process::exit(1); }
        }
    }

/// CLI: --abi-check
fn cmd_abi_check(argv: &[String]) {
        // host version argument is "MAJOR" or "MAJOR.MINOR" (default minor = 0).
        let (path, host_major, host_minor) = match (argv.get(1), argv.get(2)) {
            (Some(a), Some(v)) => {
                let (maj, min) = match v.split_once('.') {
                    Some((a, b)) => (a.parse::<u32>().ok(), b.parse::<u32>().ok()),
                    None => (v.parse::<u32>().ok(), Some(0)),
                };
                match (maj, min) {
                    (Some(maj), Some(min)) => (a, maj, min),
                    _ => { eprintln!("usage: easyc --abi-check <descriptor.txt> <host-major[.minor]>"); std::process::exit(2); }
                }
            }
            _ => { eprintln!("usage: easyc --abi-check <descriptor.txt> <host-major[.minor]>"); std::process::exit(2); }
        };
        let desc = std::fs::read_to_string(path).unwrap_or_else(|e| { eprintln!("read: {}", e); std::process::exit(1); });
        let (lib_major, lib_minor) = match easy_lang_frontends::library::parse_descriptor_version(&desc) {
            Some(v) => v,
            None => { eprintln!("REJECT: descriptor has no abi_version line"); std::process::exit(4); }
        };
        // Build a host view of the library's ABI version and run the same rule the runtime uses.
        let mut abi_view = easy_lang_frontends::library::library_abi(&easy_lang_frontends::frontend::Program { funcs: Vec::new(), structs: Vec::new(), entry_off: 0 });
        abi_view.major = lib_major; abi_view.minor = lib_minor;
        match abi_view.check_compatible(host_major, host_minor) {
            Ok(()) => println!("OK: library abi {}.{} compatible with host {}.{}", lib_major, lib_minor, host_major, host_minor),
            Err(e) => { eprintln!("REJECT: {:?}", e); std::process::exit(3); }
        }
}

/// CLI: --layout
fn cmd_layout(argv: &[String]) {
        let (sp, tn) = match (argv.get(1), argv.get(2)) {
            (Some(a), Some(b)) => (a, b),
            _ => { eprintln!("usage: easyc --layout <schema> <type>"); std::process::exit(2); }
        };
        let src = std::fs::read_to_string(sp).unwrap_or_else(|e| { eprintln!("read: {}", e); std::process::exit(1) });
        let env = easy_lang_frontends::schema::parse(&src).unwrap_or_else(|e| { eprintln!("schema: {}", e); std::process::exit(1) });
        if let Some(easy_lang_frontends::types::TypeDef::Struct { fields, .. }) = env.get(tn) {
            match easy_lang_frontends::abi::struct_layout(&env, tn, &mut Vec::new()) {
                Ok(sl) => {
                    println!("struct {}  size={} align={}", tn, sl.layout.size, sl.layout.align);
                    for (f, off, t) in &sl.fields {
                        println!("  +{:<3} {}: {}", off, f, easy_lang_frontends::types::type_name(t));
                    }
                }
                Err(e) => { eprintln!("layout error: {:?}", e); std::process::exit(1); }
            }
            let _ = fields;
        } else {
            // non-struct: just print size/align
            match easy_lang_frontends::abi::layout_of(&env, &easy_lang_frontends::types::Type::Named(tn.to_string())) {
                Ok(l) => println!("{tn}  size={} align={}", l.size, l.align),
                Err(e) => { eprintln!("layout error: {:?}", e); std::process::exit(1); }
            }
        }
}

/// CLI: --check-calls
fn cmd_check_calls(argv: &[String]) {
        let (sp, iname, file) = match (argv.get(1), argv.get(2), argv.get(3)) {
            (Some(a), Some(b), Some(c)) => (a, b, c),
            _ => { eprintln!("usage: easyc --check-calls <schema> <iface> <file.fl>"); std::process::exit(2); }
        };
        let schema_src = std::fs::read_to_string(sp).unwrap_or_else(|e| { eprintln!("read: {}", e); std::process::exit(1) });
        let env = easy_lang_frontends::schema::parse(&schema_src).unwrap_or_else(|e| { eprintln!("schema: {}", e); std::process::exit(1) });
        let prog = std::fs::read_to_string(file).unwrap_or_else(|e| { eprintln!("read: {}", e); std::process::exit(1) });
        // derive bindings from `let <name>: <Iface>` let-annotations matching iface
        let binds: Vec<(String, String)> = easy_lang_frontends::interop::scan_lets(&prog)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|l| match l.ty { easy_lang_frontends::types::Type::Named(n) if &n == iname => Some((l.name, n)), _ => None })
            .collect();
        match easy_lang_frontends::callcheck::check_calls(&env, &binds, &prog) {
            Ok(calls) => {
                println!("OK: {} call(s) type-checked against interface {}", calls.len(), iname);
                for c in &calls { println!("  {}.{}({} arg(s))", c.recv, c.method, c.args.len()); }
            }
            Err(e) => { eprintln!("call type error: {:?}", e); std::process::exit(1); }
        }
}

/// CLI: --gen-stubs
fn cmd_gen_stubs(argv: &[String]) {
        let (sp, iname) = match (argv.get(1), argv.get(2)) {
            (Some(a), Some(b)) => (a, b),
            _ => { eprintln!("usage: easyc --gen-stubs <schema> <interface>"); std::process::exit(2); }
        };
        let schema_src = std::fs::read_to_string(sp).unwrap_or_else(|e| { eprintln!("read: {}", e); std::process::exit(1) });
        let env = easy_lang_frontends::schema::parse(&schema_src).unwrap_or_else(|e| { eprintln!("schema: {}", e); std::process::exit(1) });
        match easy_lang_frontends::stub::Interface::new(&env, iname) {
            Ok(i) => {
                println!("// generated client+server stubs for interface `{}` ({} methods)", iname, i.methods.len());
                for (id, m) in i.methods.iter().enumerate() {
                    let params: Vec<String> = m.params.iter().map(|(n,t)| format!("{}: {}", n, easy_lang_frontends::types::type_name(t))).collect();
                    let ret = m.ret.as_ref().map(|t| easy_lang_frontends::types::type_name(t)).unwrap_or_else(|| "()".into());
                    println!("//   {id}: {}({}) -> {}", m.name, params.join(", "), ret);
                }
                println!("// client: iface.client_encode(method_id, args) -> bytes; send over transport");
                println!("// server: serve_one(&iface, &mut handler, req) -> reply bytes");
            }
            Err(e) => { eprintln!("stub error: {:?}", e); std::process::exit(1); }
        }
}

/// CLI: --plugins
/// Discover built core-language wasm plugins under `sdk/<id>-plugin/target/.../*.wasm`.
/// Returns `(id, bytes)` for each that exists. This is how the CLI uses the "frontend in wasm"
/// builds without them being part of the built-in registry.
/// Host-side ES module loader: read `entry` and recursively resolve relative imports from disk
/// (`./x.js`, `../y.js`, extensionless `./x` -> `.js`/`.mjs`), returning flattened source.
fn link_esm_entry(entry: &std::path::Path) -> Result<String, String> {
    let entry_src = std::fs::read_to_string(entry).map_err(|e| format!("esm: read {}: {}", entry.display(), e))?;
    let base_dir = entry.parent().unwrap_or_else(|| std::path::Path::new(".")).to_path_buf();
    let entry_path = entry.canonicalize().map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|_| entry.to_string_lossy().into_owned());
    let mut loader = move |importer: &str, spec: &str| -> Option<(String, String)> {
        let importer_dir = std::path::Path::new(importer).parent().unwrap_or_else(|| std::path::Path::new(".")).to_path_buf();
        let dir = if spec.starts_with("./") || spec.starts_with("../") { importer_dir } else { base_dir.clone() };
        let mut cand = dir.join(spec);
        if !cand.exists() {
            let js = dir.join(format!("{}.js", spec));
            let mjs = dir.join(format!("{}.mjs", spec));
            if js.exists() { cand = js; } else if mjs.exists() { cand = mjs; } else { return None; }
        }
        let canon = cand.canonicalize().ok()?;
        let src = std::fs::read_to_string(&canon).ok()?;
        Some((canon.to_string_lossy().into_owned(), src))
    };
    let linked = easy_lang_frontends::esm::link_esm(&entry_path, &entry_src, &mut loader)?;
    Ok(linked.source)
}

/// Host-side C++ module loader: read `entry` and resolve `import name;` (name.cppm / name.cpp)
/// and `import "header.hpp";` relative to the importing file.
/// Locate a built language plugin `.wasm` (split frontend repos first, legacy demos repo fallback).
fn wasm_file(name: &str) -> String {
    let p = format!("/root/easy-lang-frontend-{}/target/wasm32-unknown-unknown/release/{}.wasm", name, name);
    if std::path::Path::new(&p).exists() { return p; }
    format!("/root/easy-lang-frontend-demos/target/wasm32-unknown-unknown/release/{}.wasm", name)
}

fn link_cppmod_entry(entry: &std::path::Path) -> Result<String, String> {
    let entry_src = std::fs::read_to_string(entry).map_err(|e| format!("cppmod: read {}: {}", entry.display(), e))?;
    let base_dir = entry.parent().unwrap_or_else(|| std::path::Path::new(".")).to_path_buf();
    let entry_path = entry.canonicalize().map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|_| entry.to_string_lossy().into_owned());
    let loader_dir = base_dir.clone();
    let mut loader = move |importer: &str, spec: &str| -> Option<(String, String)> {
        let importer_dir = std::path::Path::new(importer).parent().unwrap_or_else(|| std::path::Path::new(".")).to_path_buf();
        let dir = if spec.starts_with("./") || spec.starts_with("../") { importer_dir } else { loader_dir.clone() };
        let mut cand = dir.join(spec);
        if !cand.exists() { cand = loader_dir.join(spec); }
        if !cand.exists() { return None; }
        let canon = cand.canonicalize().ok()?;
        let src = std::fs::read_to_string(&canon).ok()?;
        Some((canon.to_string_lossy().into_owned(), src))
    };
    // Precompiled BMI cache: `<entry dir>/gcm.cache/<key>.bmi` (text of the flattened unit).
    let cache_dir = base_dir.join("gcm.cache");
    let cdir = cache_dir.clone();
    let mut cache = move |get: Option<&str>, put: Option<(&str, &str)>| -> Option<String> {
        let path_of = |key: &str| cdir.join(format!("{}.bmi", key.replace(':', "_").replace('/', "_")));
        if let Some(k) = get { return std::fs::read_to_string(path_of(k)).ok(); }
        if let Some((k, text)) = put { let _ = std::fs::create_dir_all(&cdir); let _ = std::fs::write(path_of(k), text); }
        None
    };
    let linked = easy_lang_frontends::cppmod::link_cpp_modules_cached(&entry_path, &entry_src, &mut loader, &mut cache)?;
    Ok(linked.source)
}

/// Compile a single C++20 module interface unit (`name.cppm`) or header unit (`hdr.hpp`) into a
/// precompiled BMI text under `<dir>/gcm.cache/` (mirrors `g++ -fmodules-ts -c` / `-fmodule-header`).
fn build_cppmod_bmi(entry: &std::path::Path) -> Result<String, String> {
    let src = std::fs::read_to_string(entry).map_err(|e| format!("cppmod: read {}: {}", entry.display(), e))?;
    let dir = entry.parent().unwrap_or_else(|| std::path::Path::new(".")).to_path_buf();
    let name = entry.file_name().and_then(|n| n.to_str()).unwrap_or("").to_string();
    // A partition interface unit declares `module name:part;` -> BMI key `module:name:part`
    // (matching `link_cpp_modules_cached`), otherwise key by file stem (`module:name`).
    let mut decl_mod: Option<String> = None;
    for line in src.lines() {
        let t = line.trim();
        let t = t.strip_prefix("export ").unwrap_or(t);
        if let Some(r) = t.strip_prefix("module ") {
            let m = r.trim_end().trim_end_matches(';').trim();
            if !m.is_empty() && (m.contains(':') || !name.contains('-')) { decl_mod = Some(m.to_string()); break; }
        }
    }
    let key = if name.ends_with(".cppm") {
        match decl_mod {
            Some(m) => format!("module:{}", m),
            None => format!("module:{}", name.trim_end_matches(".cppm")),
        }
    } else {
        format!("header:{}", name)
    };
    let cache_dir = dir.join("gcm.cache");
    std::fs::create_dir_all(&cache_dir).map_err(|e| format!("cppmod: mkdir: {}", e))?;
    let path = cache_dir.join(format!("{}.bmi", key.replace(':', "_").replace('/', "_")));
    // Store the unit with its imported dependencies flattened (like a real BMI, which carries
    // its exported module/partition references), so a later link can reuse the BMI after the
    // `.cppm` sources are deleted. Fall back to the raw source when dependency linking fails
    // (e.g. an implementation unit is not yet available).
    let stem = name.trim_end_matches(".cppm").trim_end_matches(".hpp").trim_end_matches(".h");
    let entry_path = entry.canonicalize().map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|_| entry.to_string_lossy().into_owned());
    let loader_dir = dir.clone();
    let mut loader = move |importer: &str, spec: &str| -> Option<(String, String)> {
        let importer_dir = std::path::Path::new(importer).parent().unwrap_or_else(|| std::path::Path::new(".")).to_path_buf();
        let d = if spec.starts_with("./") || spec.starts_with("../") { importer_dir } else { loader_dir.clone() };
        let mut cand = d.join(spec);
        if !cand.exists() { cand = loader_dir.join(spec); }
        if !cand.exists() { return None; }
        let canon = cand.canonicalize().ok()?;
        let s = std::fs::read_to_string(&canon).ok()?;
        Some((canon.to_string_lossy().into_owned(), s))
    };
    // The unit is an interface unit when it declares `export module` (partition included).
    let is_iface = src.lines().any(|l| l.trim_start().starts_with("export module "));
    let stored = if is_iface {
        match easy_lang_frontends::cppmod::link_cpp_modules(&entry_path, &src, &mut loader) {
            Ok(l) => l.source,
            Err(_) => easy_lang_frontends::cppmod::LinkUnitFlat::flatten(&src),
        }
    } else {
        easy_lang_frontends::cppmod::LinkUnitFlat::flatten(&src)
    };
    let _ = stem;
    std::fs::write(&path, &stored).map_err(|e| format!("cppmod: write BMI: {}", e))?;
    Ok(path.to_string_lossy().into_owned())
}

fn discover_core_wasm_plugins() -> Vec<(String, Vec<u8>)> {
    let mut out = Vec::new();
    for id in easy_lang_frontends::plugin::CORE_LANGUAGES {
        for profile in ["release", "debug"] {
            let crate_name = format!("{}_plugin.wasm", id);
            let path = format!("sdk/{}-plugin/target/wasm32-unknown-unknown/{}/{}", id, profile, crate_name);
            if let Ok(b) = std::fs::read(&path) { out.push((id.to_string(), b)); break; }
        }
    }
    out
}

fn cmd_plugins(argv: &[String]) {
        // Build the registry from the on-disk manifests if present (proves "install = drop a
        // manifest in plugins/"), else fall back to the built-in registry.
        let mut host = None;
        if let Ok(rd) = std::fs::read_dir("plugins") {
            let mut files: Vec<(String, String)> = Vec::new();
            for ent in rd.flatten() {
                let p = ent.path().join("plugin.toml");
                if let Ok(text) = std::fs::read_to_string(&p) { files.push((p.to_string_lossy().into_owned(), text)); }
            }
            if !files.is_empty() {
                match easy_lang_frontends::plugin::PluginHost::from_manifests(&files) {
                    Ok(h) => host = Some(h),
                    Err(e) => eprintln!("manifest error: {}", e),
                }
            }
        }
        // Built core-language wasm plugins (sdk/<id>-plugin). If present, prefer them: each
        // core language then runs as a real wasm module (frontend-in-wasm), not the builtin.
        let core_wasm = discover_core_wasm_plugins();
        match host {
            Some(h) => {
                // Load any wasm plugin bytes referenced by a manifest with entry = *.wasm.
                let mut wasm_bytes: Vec<(String, Vec<u8>)> = Vec::new();
                for m in &h.manifests {
                    if m.entry.ends_with(".wasm") {
                        let path = format!("plugins/{}/{}", m.name, m.entry);
                        match std::fs::read(&path) { Ok(b) => wasm_bytes.push((m.name.clone(), b)), Err(e) => eprintln!("wasm {}: {}", path, e) }
                    }
                }
                let mut reg = easy_lang_frontends::plugin::Registry::new();
                h.register_all(&mut reg, &wasm_bytes);
                // Override core languages with their wasm-plugin build when available.
                for (id, bytes) in &core_wasm {
                    let ext = easy_lang_frontends::plugin::ident_of(id);
                    if let Ok(p) = easy_lang_frontends::wasm::WasmLangPlugin::load(bytes, id, ext, easy_lang_frontends::managed::GcPolicy::MarkSweep) {
                        reg.add(Box::new(p));
                    }
                }
                println!("language plugins from plugins/ ({}); wasm engine: {}; core wasm plugins: {}", reg.count(), easy_lang_frontends::wasm::ENGINE, core_wasm.len());
                for n in reg.names() {
                    let l = reg.get(&n).unwrap(); let r = l.runtime();
                    let m = h.find(&n).map(|m| m.entry.as_str()).unwrap_or("?");
                    println!("  {:<10} .{}  gc={}  kind={:?}  entry={}", l.name(), l.ext(), r.gc.name(), r.kind, m);
                }
            }
            None => {
                let g = easy_lang_frontends::earthvm::default_earthvm(1_000_000);
                println!("language plugins builtin ({}):", g.plugins.count());
                for n in g.plugins.names() { let l = g.plugins.get(&n).unwrap(); let r = l.runtime(); println!("  {:<10} .{}  gc={}  kind={:?}", l.name(), l.ext(), r.gc.name(), r.kind); }
            }
        }
}

/// Shared driver for the docs-only family scripts: `easyc --<flag> <file.ext>` reads the file, runs
/// the module's `run`, prints its lines, and exits. Collapses nine identical CLI blocks into one.
fn run_script_lang(argv: &[String], flag: &str, modname: &str, ext: &str) {
    let file = match argv.get(1) { Some(f) => f, None => { eprintln!("usage: easyc {} <file.{}>", flag, ext); std::process::exit(2); } };
    let src = std::fs::read_to_string(file).unwrap_or_else(|e| { eprintln!("read: {}", e); std::process::exit(1); });
    let res = match modname {
        "diamond" => easy_lang_frontends::diamond::run(&src),
        "amber" => easy_lang_frontends::amber::run(&src),
        "fluorite" => easy_lang_frontends::fluorite::run(&src),
        "onyx" => easy_lang_frontends::onyx::run(&src),
        "tourmaline" => easy_lang_frontends::tourmaline::run(&src),
        "slate" => easy_lang_frontends::slate::run(&src),
        "mica" => easy_lang_frontends::mica::run(&src),
        "spinel" => easy_lang_frontends::spinel::run(&src),
        "obsidian" => easy_lang_frontends::obsidian::run(&src),
        _ => { eprintln!("internal: unknown script language {}", modname); std::process::exit(1); }
    };
    match res {
        Ok(lines) => { for l in lines { println!("{}", l); } std::process::exit(0); }
        Err(e) => { eprintln!("{} error: {}", modname, e); std::process::exit(1); }
    }
}


/// Print per-domain GC stats if `EASYC_GC_STATS` is set (any non-empty value).
fn maybe_print_gc_stats(nod: &easy_lang_frontends::nodule::Nodule) {
    if std::env::var_os("EASYC_GC_STATS").is_none() { return; }
    for (name, st) in nod.all_stats() { eprintln!("[gc] {} {}", name, st.line()); }
}

/// Remove `-> Type` return annotations so typed languages can lower to the untyped IR.
fn strip_return_types(src: &str) -> String {
    let mut out = String::new();
    let bytes = src.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if i + 1 < bytes.len() && bytes[i] == b'-' && bytes[i + 1] == b'>' {
            i += 2;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() { i += 1; }
            // skip the type token: word chars, and `[..]`/`ref` handled loosely
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') { i += 1; }
            out.push(' '); // keep token separation
            continue;
        }
        out.push(bytes[i] as char);
        i += 1;
    }
    out
}

#[cfg(test)]
mod integration_tests {
    use easy_lang_frontends::{compile_source_with_modules, module_ir_text};
    use easy_elf::Target;

    fn elfcounter() -> usize {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static N: AtomicUsize = AtomicUsize::new(0);
        N.fetch_add(1, Ordering::Relaxed)
    }

    fn run_linux(main_src: &str, mods: &[(&str, &str)]) -> i32 {
        let sources: Vec<(String, String)> = mods.iter().map(|(n, s)| ((*n).to_string(), (*s).to_string())).collect();
        // Unified SSA pipeline: faleth_ssa -> ssa_native Linux ELF; fall back to backend.rs
        // only for programs still outside faleth_ssa's coverage (kept honest, not miscompiled).
        let elf = match easy_lang_frontends::lang0000_ssa::lower_ssa_with_modules(main_src, &sources) {
            Ok(p) => easy_lang_frontends::ssa_native::compile_program_elf_for(&p, Target::Linux)
                .unwrap_or_else(|_| compile_source_with_modules(main_src, &sources, Target::Linux).expect("compile ok")),
            Err(_) => compile_source_with_modules(main_src, &sources, Target::Linux).expect("compile ok"),
        };
        // Unique per call: a plain `elf.len()` name collides when two tests in the same run
        // produce equal-length ELFs (a real race we hit). Mix in a per-call counter + pid.
        let path = format!("/tmp/easyc_it_{}_{}_{}.elf", std::process::id(), elfcounter(), elf.len());
        std::fs::write(&path, &elf).unwrap();
        std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
        let st = std::process::Command::new(&path).status().unwrap();
        let _ = std::fs::remove_file(&path);
        st.code().unwrap_or(-1)
    }

    /// Compile a Basalt program (via its Flint lowering incl. managed runtime) and
    /// run the resulting Linux ELF, returning its exit code.
    fn run_lang0004(src: &str) -> i32 {
        let faleth_src = easy_lang_frontends::lang0004::to_flint(src).expect("lang0004 lowering");
        let elf = easy_lang_frontends::compile_source_for(&faleth_src, Target::Linux).expect("compile ok");
        let path = format!("/tmp/easyc_bas_{}.elf", elf.len());
        std::fs::write(&path, &elf).unwrap();
        std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
        let st = std::process::Command::new(&path).status().unwrap();
        let _ = std::fs::remove_file(&path);
        st.code().unwrap_or(-1)
    }

    #[test]
    fn gorn_string_literals() {
        // "literal" builds a managed string; concat/len/eq/compare need no manual pushes.
        let src = "func main() -> i64 {\nbs_heap_init()\nlet a = \"hello\"\nbs_root_push(a)\nlet b = \" world\"\nbs_root_push(b)\na.append(b)\nlet ok = 0\nif a.len() == 11 { ok = ok + 1 }\nif a.bytes() == 11 { ok = ok + 2 }\nlet c = \"hello world\"\nbs_root_push(c)\nif a.eq(c) == 1 { ok = ok + 4 }\nreturn ok }";
        assert_eq!(run_lang0004(src), 7, "literal concat + len + eq");
        // compare + a literal as a function argument
        let src2 = "func main() -> i64 {\nbs_heap_init()\nlet a = \"apple\"\nbs_root_push(a)\nlet b = \"banana\"\nbs_root_push(b)\nlet c = \"apple\"\nbs_root_push(c)\nlet ok = 0\nif a.cmp(b) == 0 - 1 { ok = ok + 1 }\nif b.cmp(a) == 1 { ok = ok + 2 }\nif a.cmp(c) == 0 { ok = ok + 4 }\nreturn ok }";
        assert_eq!(run_lang0004(src2), 7, "compare ordering with literals");
    }

    #[test]
    fn gorn_strings() {
        // Basalt native string (managed): build, concat, compare, len.
        let src = "func main() -> i64 {\nbs_heap_init()\nlet a = str(16)\nbs_root_push(a)\na.push(72)\na.push(105)\nlet b = str(16)\nbs_root_push(b)\nb.push(33)\na.append(b)\nlet ok = 0\nif a.len() == 3 { ok = ok + 1 }\nif a.bytes() == 3 { ok = ok + 2 }\nlet c = str(16)\nbs_root_push(c)\nc.push(72)\nc.push(105)\nc.push(33)\nif a.eq(c) == 1 { ok = ok + 4 }\nreturn ok }";
        assert_eq!(run_lang0004(src), 7, "len, byte-len, and content equality");
        // string inequality + char count
        let src2 = "func main() -> i64 {\nbs_heap_init()\nlet a = str(8)\nbs_root_push(a)\na.push(65)\nlet b = str(8)\nbs_root_push(b)\nb.push(66)\nlet ok = 0\nif a.eq(b) == 0 { ok = ok + 1 }\nif a.len() == 1 { ok = ok + 2 }\nif a.bytes() == 1 { ok = ok + 4 }\nreturn ok }";
        assert_eq!(run_lang0004(src2), 7, "inequality, len=1, bytes=1");
        // lexicographic compare: -1/0/1
        let src3 = "func main() -> i64 {\nbs_heap_init()\nlet a = str(8)\nbs_root_push(a)\na.push(65)\nlet b = str(8)\nbs_root_push(b)\nb.push(66)\nlet ok = 0\nif a.cmp(b) == 0 - 1 { ok = ok + 1 }\nif b.cmp(a) == 1 { ok = ok + 2 }\nif a.cmp(a) == 0 { ok = ok + 4 }\nreturn ok }";
        assert_eq!(run_lang0004(src3), 7, "cmp: A<B, B>A, A==A");
    }

    #[test]
    fn gorn_const_enum_switch() {
        // const + enum + switch on an enum value (Type.CASE, auto and explicit values).
        let src = "const LIMIT = 100\nenum Color { RED, GREEN, BLUE = 10, YELLOW }\nfunc main() -> i64 {\nlet c = Color.GREEN\nlet ok = 0\nswitch c { case 0 { ok = 100 } case 1 { ok = 200 } default { ok = 300 } }\nif LIMIT == 100 { ok = ok + 1 }\nif Color.BLUE == 10 { ok = ok + 2 }\nif Color.YELLOW == 11 { ok = ok + 4 }\nreturn ok }";
        // 207 mod 256 = 207 (fits in 0..255)
        assert_eq!(run_lang0004(src), 207, "GREEN->200, +1+2+4");
        // bare case names + const expression
        let src2 = "enum Dir { NORTH, SOUTH, EAST, WEST }\nconst SIZE = 3 * 4\nfunc main() -> i64 {\nlet d = Dir.EAST\nlet ok = 0\nif d == 2 { ok = ok + 1 }\nif NORTH == 0 { ok = ok + 2 }\nif WEST == 3 { ok = ok + 4 }\nif SIZE == 12 { ok = ok + 8 }\nreturn ok }";
        assert_eq!(run_lang0004(src2), 15);
    }

    #[test]
    fn gorn_arrays() {
        // Fixed-size array: fill via loop, read back, sum.
        let src = "func main() -> i64 {\nlet a: [i64; 5]\nlet i = 0\nwhile i < 5 { a[i] = i * i; i = i + 1 }\nlet s = 0\ni = 0\nwhile i < 5 { s = s + a[i]; i = i + 1 }\nreturn s }";
        assert_eq!(run_lang0004(src), 30, "sum of i*i for i in 0..5");
        // Direct index writes + in-place update round-trip (result < 256 for exit code).
        let src2 = "func main() -> i64 {\nlet a: [i64; 3]\na[0] = 10\na[1] = 20\na[2] = 30\na[1] = a[1] + 1\nreturn a[0] + a[1] + a[2] }";
        assert_eq!(run_lang0004(src2), 61, "10 + 21 + 30");
        // descending writes / reading arbitrary indices
        let src3 = "func main() -> i64 {\nlet a: [i64; 4]\na[3] = 7\na[0] = 1\nreturn a[3] * 10 + a[0] }";
        assert_eq!(run_lang0004(src3), 71, "sparse index writes");
    }

    #[test]
    fn gorn_structs() {
        // Basalt user-defined struct: declare, construct, write/read fields.
        let src = "struct Point { x: i64, y: i64 }\nfunc main() -> i64 {\nlet p: Point\np.x = 3\np.y = 4\nreturn p.x * 10 + p.y }";
        assert_eq!(run_lang0004(src), 34, "p.x*10 + p.y = 34");
        // struct-pointer function param + two structs
        let src2 = "struct Vec2 { x: i64, y: i64 }\nstruct Rect { w: i64, h: i64 }\nfunc area(r: ref Rect) -> i64 { return r.w * r.h }\nfunc main() -> i64 {\nlet v: Vec2\nv.x = 10\nv.y = 20\nlet r: Rect\nr.w = 6\nr.h = 7\nreturn (v.x + v.y) + area(r) }";
        assert_eq!(run_lang0004(src2), 72, "30 + 42 = 72");
        // overwrite field round-trips
        let src3 = "struct C { n: i64 }\nfunc main() -> i64 {\nlet c: C\nc.n = 5\nc.n = c.n + 37\nreturn c.n }";
        assert_eq!(run_lang0004(src3), 42, "field update round-trips");
    }

    #[test]
    fn gorn_else_if() {
        let src = "func main() -> i64 { let x = 2\nlet ok = 0\nif x == 1 { ok = 10 } else if x == 2 { ok = 20 } else { ok = 30 }\nreturn ok }";
        assert_eq!(run_lang0004(src), 20, "else-if selects the middle branch");
        let src2 = "func main() -> i64 { let x = 9\nlet ok = 0\nif x == 1 { ok = 10 } else if x == 2 { ok = 20 } else { ok = 30 }\nreturn ok }";
        assert_eq!(run_lang0004(src2), 30, "else branch when no condition matches");
    }

    #[test]
    fn gorn_for_break_continue_nested() {
        // Basalt `for` desugars to while{body;post}; `continue` must still run `post`
        // (else infinite loop), and nested `for` must be lowered recursively.
        let bc = "func main() -> i64 { let i = 0\nlet s = 0\nfor i := 0; i < 10; i = i + 1 {\nif i == 2 { continue }\nif i == 5 { break }\ns = s + i }\nreturn s }";
        assert_eq!(run_lang0004(bc), 8, "continue runs post; break exits (0+1+3+4=8)");
        let nested = "func main() -> i64 { let t = 0\nfor i := 0; i < 3; i = i + 1 {\nfor j := 0; j < 2; j = j + 1 { t = t + 1 } }\nreturn t }";
        assert_eq!(run_lang0004(nested), 6, "nested for: 3*2 iterations");
    }

    #[test]
    fn gorn_managed_vec_and_gc() {
        // Basalt is embedded-managed: vec() allocates on the GC heap compiled into the
        // binary; a rooted Vec survives a collection, an unrooted one is reclaimed.
        let src = "func main() -> i64 {
          bs_heap_init()
          let v = vec(2)
          v.push(10)
 v.push(20)
 v.push(30)
 v.push(40)
          let ok = 0
          if v.len() == 4 { ok = ok + 1 }
          if v.get(0) == 10 { ok = ok + 2 }
          if v.get(3) == 40 { ok = ok + 4 }
          if v.sum() == 100 { ok = ok + 8 }
          let junk = vec(4)
 junk.push(999)
          let roots = bs_alloc(0, 2)
          bs_set(roots, 0, v)
          bs_collect_roots(roots, 1)
          if bs_live() == 1 { ok = ok + 16 }
          if v.sum() == 100 { ok = ok + 32 }
          return ok
        }";
        assert_eq!(run_lang0004(src), 63, "Basalt managed Vec + GC: 6 checks (bits 0-5 => 63)");
    }

    #[test]
    #[test]
    fn gc_contract_agrees_across_instances() {
        // The hosted Nodule/MarkSweep heap and the freestanding Basalt MANAGED_RT are two
        // implementations of ONE contract. Build the SAME object graph in both and assert
        // they agree on alloc / trace / collect semantics.
        use easy_lang_frontends::managed::{GcPolicy, Handle, Heap};
        use easy_lang_frontends::nodule::Nodule;

        // ---- Instance A: hosted managed::MarkSweep (via Nodule) ----
        // graph: root -> a -> b  (3 live after alloc), plus garbage g.
        let mut n = Nodule::new();
        let d = n.spawn("a", GcPolicy::MarkSweep);
        let hb = n.alloc(d, 1, vec![]).unwrap();           // leaf b
        let ha = n.alloc(d, 1, vec![hb]).unwrap();          // a -> b
        let _hroot = n.alloc(d, 1, vec![ha]).unwrap();      // root -> a
        let _hg = n.alloc(d, 1, vec![]).unwrap();           // garbage
        assert_eq!(n.live_count(d), 4, "hosted: 4 live after alloc");
        // collect with ONLY root -> a -> b survive, garbage freed (1 freed).
        let root = match n.obj_children(d, Handle(2)) { v => v };
        let _ = root;

        // ---- Instance B: freestanding Basalt MANAGED_RT (in a compiled ELF) ----
        // Replicates this graph with the runtime's own bs_alloc/bs_set/bs_collect_roots.
        // encodes: bits of agreement checks (1..=15)
        let src = "func main() -> i64 {
          bs_heap_init()
          let ok = 0
          // 3-node chain root->a->b + 1 garbage
          let b = bs_alloc(1, 1)
          let a = bs_alloc(1, 1)
          bs_set(a, 0, b)
          let root = bs_alloc(1, 1)
          bs_set(root, 0, a)
          let g = bs_alloc(1, 1)
          // alloc count: 4 allocated, 4 live before collect
          if bs_total() == 4 { ok = ok + 1 }
          if bs_live() == 4 { ok = ok + 2 }
          // collect rooting only `root`: a and b traced alive, garbage freed
          bs_root_push(root)
          bs_gc()
          // after collect: root,a,b alive (traced) => live == 3
          if bs_live() == 3 { ok = ok + 4 }
          // collect with no roots: everything freed => live == 0
          bs_root_pop()
          bs_gc()
          if bs_live() == 0 { ok = ok + 8 }
          return ok
        }";
        assert_eq!(run_lang0004(src), 15,
            "freestanding MANAGED_RT: alloc=4/live=4, trace keeps chain (live=3), \
             unrooted collect frees all (live=0)");

        // ---- Instance A, same assertions through the hosted heap ----
        let mut h = Heap::new();
        let leaf = h.alloc(1, vec![]);
        let mid = { let hh = h.alloc(1, vec![leaf]); hh };
        let rt = h.alloc(1, vec![mid]);
        let _g2 = h.alloc(1, vec![]);
        assert_eq!(h.live_count(), 4, "hosted: 4 live after alloc (agrees with RT bs_live=4)");
        // collect rooted at rt: chain survives, garbage freed -> live == 3
        let freed = h.mark_sweep(&[rt]);
        assert_eq!(h.live_count(), 3, "hosted: trace keeps chain (live=3, agrees with RT)");
        assert_eq!(freed, 1, "hosted: exactly the unrooted garbage freed");
        // collect with no roots: all freed -> live == 0
        h.mark_sweep(&[]);
        assert_eq!(h.live_count(), 0, "hosted: unrooted collect frees all (agrees with RT live=0)");
    }

    #[test]
    fn gorn_managed_string_and_autogc() {        // Basalt managed String: str() + .push(bytes)/.append/.len/.bytes, with auto-GC
        // (bs_alloc collects against the root stack when the budget is hit).
        let src = "func main() -> i64 {\n          bs_heap_init()\n          let s = str(8)\n bs_root_push(s)\n          s.push(72)\n s.push(105)\n          let t = str(8)\n bs_root_push(t)\n t.push(33)\n\
          s.append(t)\n          let ok = 0\n          if s.bytes() == 3 { ok = ok + 1 }\n          if s.len() == 3 { ok = ok + 2 }\n          if t.len() == 1 { ok = ok + 4 }\n          bs_set_threshold(3)\n          let i = 0\n          while i < 40 { let junk = str(8)\n i = i + 1 }\n          if s.bytes() == 3 { ok = ok + 8 }\n          return ok\n        }";
        assert_eq!(run_lang0004(src), 15, "String ops + survives auto-GC (bits 0-3)");
    }

    #[test]
    fn faleth_growable_hashmap() {
        let m = include_str!("../std/hashmap.fl");
        let main = "fn main() -> i64 { import hashmap; let m: GMap; hashmap.gmap_new(m, 4); \
          let i = 0; while i < 100 { hashmap.gmap_put(m, i, i * 10); i = i + 1; } \
          let ok = 0; \
          if hashmap.gmap_size(m) == 100 { ok = ok + 1; } \
          if hashmap.gmap_get(m, 42) == 420 { ok = ok + 2; } \
          if hashmap.gmap_get(m, 1000) == 0 - 1 { ok = ok + 4; } \
          hashmap.gmap_destroy(m); return ok; }";
        assert_eq!(run_linux(main, &[("hashmap", m)]), 7);
    }

    #[test]
    fn gorn_strmap_and_result_facades() {
        // string-keyed map: put/get/len over managed-string keys
        let faleth = easy_lang_frontends::lang0004::to_flint(
            "func main() -> i64 {\nbs_heap_init()\nlet m: SMap\ngorn_strmap.bsmap_new(m)\nlet k1 = \"go\"\nbs_root_push(k1)\nlet k2 = \"rust\"\nbs_root_push(k2)\ngorn_strmap.bsmap_put(m, k1, 10)\ngorn_strmap.bsmap_put(m, k2, 20)\nlet ok = 0\nif gorn_strmap.bsmap_get(m, k1) == 10 { ok = ok + 1 }\nif gorn_strmap.bsmap_get(m, k2) == 20 { ok = ok + 2 }\nif gorn_strmap.bsmap_len(m) == 2 { ok = ok + 4 }\ngorn_strmap.bsmap_free(m)\nreturn ok }").unwrap();
        let strmap = include_str!("../std/strmap.fl");
        let facade = include_str!("../std/gorn_strmap.fl");
        let elf = easy_lang_frontends::compile_source_with_modules(&faleth,
            &[("strmap".to_string(), strmap.to_string()), ("gorn_strmap".to_string(), facade.to_string())],
            Target::Linux).expect("compile strmap");
        let path = format!("/tmp/easyc_bsm_{}.elf", elf.len());
        std::fs::write(&path, &elf).unwrap();
        std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
        let code = std::process::Command::new(&path).status().unwrap().code().unwrap_or(-1);
        let _ = std::fs::remove_file(&path);
        assert_eq!(code, 7, "string map put/get/len");
    }

    #[test]
    fn gorn_result_facade() {
        let faleth = easy_lang_frontends::lang0004::to_flint(
            "func main() -> i64 {\nlet ok = 0\nlet r = gorn_result.bres_ok(42)\nif gorn_result.bres_is_ok(r) == 1 { ok = ok + 1 }\nif gorn_result.bres_unwrap(r) == 42 { ok = ok + 2 }\nlet e = gorn_result.bres_err(5)\nif gorn_result.bres_is_err(e) == 1 { ok = ok + 4 }\nif gorn_result.bres_unwrap_or(e, 99) == 99 { ok = ok + 8 }\nif gorn_result.bres_unwrap_err(e) == 5 { ok = ok + 16 }\nreturn ok }").unwrap();
        let result = include_str!("../std/result.fl");
        let facade = include_str!("../std/gorn_result.fl");
        let elf = easy_lang_frontends::compile_source_with_modules(&faleth,
            &[("result".to_string(), result.to_string()), ("gorn_result".to_string(), facade.to_string())],
            Target::Linux).expect("compile result");
        let path = format!("/tmp/easyc_bres_{}.elf", elf.len());
        std::fs::write(&path, &elf).unwrap();
        std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
        let code = std::process::Command::new(&path).status().unwrap().code().unwrap_or(-1);
        let _ = std::fs::remove_file(&path);
        assert_eq!(code, 31, "result ok/err/unwrap/unwrap_or/unwrap_err");
    }

    #[test]
    fn gorn_container_facade() {
        // Basalt uses the shared Flint map core via a thin go-style facade module.
        let faleth = easy_lang_frontends::lang0004::to_flint(
            "func main() -> i64 { let m: GMap \n             gorn_containers.bmap_new(m) \n             gorn_containers.bmap_put(m, 3, 30) \n             gorn_containers.bmap_put(m, 5, 50) \n             let ok = 0 \n             if gorn_containers.bmap_len(m) == 2 { ok = ok + 1 } \n             if gorn_containers.bmap_get(m, 3) == 30 { ok = ok + 2 } \n             if gorn_containers.bmap_has(m, 5) == 1 { ok = ok + 4 } \n             gorn_containers.bmap_free(m) \n return ok }").unwrap();
        let hm = include_str!("../std/hashmap.fl");
        let facade = include_str!("../std/gorn_containers.fl");
        let elf = easy_lang_frontends::compile_source_with_modules(&faleth,
            &[("hashmap".to_string(), hm.to_string()), ("gorn_containers".to_string(), facade.to_string())],
            Target::Linux).expect("compile");
        let path = format!("/tmp/easyc_bfac_{}.elf", elf.len());
        std::fs::write(&path, &elf).unwrap();
        std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
        let code = std::process::Command::new(&path).status().unwrap().code().unwrap_or(-1);
        let _ = std::fs::remove_file(&path);
        assert_eq!(code, 7);
    }

    #[test]
    fn faleth_string_map() {
        // String->i64 map: 200 distinct 2-byte keys (packed in one i64 cell), growth ok.
        let m = include_str!("../std/strmap.fl");
        let main = "fn main() -> i64 { import strmap; let m: SMap; strmap.sm_new(m, 4); \
          let buf = syscall(9,0,4096,3,34,-1,0); let b: ref [i64;256] = buf; \
          let i = 0; while i < 200 { b[0] = (65 + (i % 26)) + (48 + (i / 26))*256; strmap.sm_put(m, buf, 2, i); i = i + 1; } \
          let ok = 0; let j = 0; \
          while j < 200 { b[0] = (65 + (j % 26)) + (48 + (j / 26))*256; if strmap.sm_get(m, buf, 2) == j { ok = ok + 1; } j = j + 1; } \
          let pass = 0; if ok == 200 { pass = 1; } if strmap.sm_size(m) == 200 { pass = pass + 2; } \
          strmap.sm_destroy(m); return pass; }";
        assert_eq!(run_linux(main, &[("strmap", m)]), 3);
    }

    #[test]
    fn faleth_vec_string() {
        let m = include_str!("../std/strvec.fl");
        let main = "fn main() -> i64 { import strvec; let v: StrVec; strvec.sv_new(v, 8); \
          let buf = syscall(9,0,4096,3,34,-1,0); let b: ref [i64;512] = buf; \
          b[0] = 72 + 105*256; strvec.sv_push(v, buf, 2); \
          b[0] = 65 + 66*256 + 67*65536; strvec.sv_push(v, buf, 3); \
          let ok = 0; \
          if strvec.sv_count(v) == 2 { ok = ok + 1; } \
          if strvec.sv_len(v,0) == 2 { ok = ok + 2; } \
          if strvec.sv_byte(v,1,2) == 67 { ok = ok + 4; } \
          strvec.sv_destroy(v); return ok; }";
        assert_eq!(run_linux(main, &[("strvec", m)]), 7);
    }

    #[test]
    fn gorn_result_channel() {
        // Basalt uses the same one-word Result channel (via std/result.fl aliases).
        let m = include_str!("../std/result.fl");
        let faleth = easy_lang_frontends::lang0004::to_flint(
            "func main() -> i64 { let ok = 0 \n             let r = result.ok(42) \n if result.is_ok(r) == 1 { ok = ok + 1 } \n             if result.unwrap(r) == 42 { ok = ok + 2 } \n             let e = result.err(7) \n if result.is_err(e) == 1 { ok = ok + 4 } \n             if result.unwrap_err(e) == 7 { ok = ok + 8 } \n return ok }").unwrap();
        let elf = easy_lang_frontends::compile_source_with_modules(&faleth, &[("result".to_string(), m.to_string())], Target::Linux).expect("compile");
        let path = format!("/tmp/easyc_bres_{}.elf", elf.len());
        std::fs::write(&path, &elf).unwrap();
        std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
        let code = std::process::Command::new(&path).status().unwrap().code().unwrap_or(-1);
        let _ = std::fs::remove_file(&path);
        assert_eq!(code, 15);
    }

    #[test]
    fn faleth_result_channel() {
        // Result as a first-class value: Ok/Err encoded in one word, checked not thrown.
        let m = include_str!("../std/result.fl");
        let main = "fn main() -> i64 { import result; \
          let ok = 0; \
          let r1 = result.safe_div(20, 4); if result.result_is_ok(r1) == 1 { ok = ok + 1; } \
          if result.result_ok_val(r1) == 5 { ok = ok + 2; } \
          let r2 = result.safe_div(1, 0); if result.result_is_err(r2) == 1 { ok = ok + 4; } \
          if result.result_err_val(r2) == 1 { ok = ok + 8; } \
          if result.result_unwrap_or(r2, 99) == 99 { ok = ok + 16; } \
          let r3 = result.result_ok(0 - 42); if result.result_ok_val(r3) == 0 - 42 { ok = ok + 32; } \
          return ok; }";
        assert_eq!(run_linux(main, &[("result", m)]), 63);
    }

    #[test]
    fn integer_widths_narrow_on_assignment() {
        // Arithmetic is done in i64; a typed let/assignment narrows to the declared width.
        assert_eq!(run_linux("fn main() -> i64 { let x: i8 = 127; x = x + 1; return x; }", &[]), 128, "i8 127+1 wraps to -128 (exit 128)");
        assert_eq!(run_linux("fn main() -> i64 { let x: u8 = 255; x = x + 1; return x; }", &[]), 0, "u8 255+1 wraps to 0");
        assert_eq!(run_linux("fn main() -> i64 { let a: i8 = 100; let b: u8 = 200; return (a + b) - 300; }", &[]), 0, "promoted to i64 (100+200=300)");
    }

    #[test]
    fn faleth_native_strings() {
        // Flint-native string literals + len/eq/cat/get over the [len][bytes] layout.
        let m = "fn main() -> i64 {\nlet a = \"hello\";\nlet b = \" world\";\nlet c = str_cat(a, b);\nlet ok = 0;\nif str_len(a) == 5 { ok = ok + 1; }\nif str_len(c) == 11 { ok = ok + 2; }\nif str_eq(a, \"hello\") == 1 { ok = ok + 4; }\nif str_eq(a, b) == 0 { ok = ok + 8; }\nif str_get(c, 6) == 119 { ok = ok + 16; }\nreturn ok; }";
        assert_eq!(run_linux(m, &[]), 31, "len=5/11, eq equal/unequal, get('w')");
        // empty string and single char
        let m2 = "fn main() -> i64 {\nlet e = \"\";\nlet x = \"Z\";\nreturn str_len(e) * 10 + str_len(x); }";
        assert_eq!(run_linux(m2, &[]), 1, "empty len 0, one-char len 1");
    }

    #[test]
    fn faleth_division_by_zero_safe() {
        // The AOT backend (Flint path) must not SIGFPE on div/rem by zero.
        let src = "fn main() -> i64 { let d = 10 / 0; let m = 10 % 0; return d + m; }";
        assert_eq!(run_linux(src, &[]), 0, "Flint AOT: div/mod by zero -> 0, no crash");
        // normal arithmetic still correct
        assert_eq!(run_linux("fn main() -> i64 { return 20 / 4 + 17 % 5; }", &[]), 7);
    }

    #[test]
    fn faleth_value_vec() {
        // Flint-tier value Vec (no-GC, mmap + manual free): sort/sum/contains.
        let m = include_str!("../std/vec.fl");
        let main = "fn main() -> i64 { import vec; let v: Vec; vec.vec_init(v, 2);           vec.vec_push(v, 5); vec.vec_push(v, 3); vec.vec_push(v, 9); vec.vec_push(v, 1);           vec.vec_sort(v); let ok = 0;           if vec.vec_get(v, 0) == 1 { ok = ok + 1; }           if vec.vec_get(v, 3) == 9 { ok = ok + 2; }           if vec.vec_sum(v) == 18 { ok = ok + 4; }           vec.vec_destroy(v); return ok; }";
        assert_eq!(run_linux(main, &[("vec", m)]), 7);
    }

    #[test]
    fn cross_domain_object_message() {
        // Domain A builds a string and sends it to domain B over the SSA pipeline; B receives
        // it via the shared Nodule and prints its length.
        use easy_lang_frontends::{ssa::{FnBuilder, ProgramBuilder, Interp}, managed::GcPolicy, nodule::Nodule};
        let mut a = FnBuilder::new("main", &[]);
        let s = a.const_str("hello");
        let one = a.const_i64(1);
        a.send_msg_to(one, s);
        let mut pb = ProgramBuilder::new(); pb.add(a.finish()); let pa = pb.build().unwrap();

        let mut b = FnBuilder::new("main", &[]);
        let got = b.recv_msg();
        let n = b.str_char_count(got);
        b.print(n);
        let mut pb = ProgramBuilder::new(); pb.add(b.finish()); let pbb = pb.build().unwrap();

        let mut nod = Nodule::new();
        let da = nod.spawn("a", GcPolicy::MarkSweep);
        let db = nod.spawn("b", GcPolicy::MarkSweep);
        Interp::run_domains(&[pa, pbb], &mut nod, &[da, db]).unwrap();
        assert_eq!(nod.output(db), vec!["5".to_string()], "B prints length of the received string");
    }

    #[test]
    fn cross_module_call_links_and_runs() {
        let m = "struct Pair { a: i64, b: i64 } fn sum(p: ref Pair) -> i64 { return p.a + p.b; } fn triple(x: i64) -> i64 { return x * 3; }";
        let main = "fn main() -> i64 { import vec; let p: Pair; p.a = 10; p.b = 20; return vec.sum(p) + vec.triple(4); }";
        assert_eq!(run_linux(main, &[("vec", m)]), 42);
    }

    #[test]
    fn missing_module_fails_to_typecheck() {
        let main = "fn main() -> i64 { return vec.triple(4); }";
        let err = compile_source_with_modules(main, &[], Target::Linux).unwrap_err();
        assert!(err.contains("undefined `vec.triple`"), "got: {}", err);
    }

    #[test]
    fn schema_str_struct_roundtrips_marshalled_boundary() {
        use easy_lang_frontends::{schema, marshal::{encode, decode, Value}, stub::{Interface, Transport, serve_one, Handler}};
        // A schema struct that Flint cannot lay out as a plain value (str + optional)
        // crosses the language boundary by MARSHALLING, not by direct linking.
        let env = schema::parse(
            "struct User { id: u64, name: str, email: str? }              interface Repo { store(u: User) -> bool; }"
        ).unwrap();
        let iface = Interface::new(&env, "Repo").unwrap();

        // value at the boundary
        let user = Value::Struct(vec![
            Value::U64(7),
            Value::Str("ann".into()),
            Value::Some(Box::new(Value::Str("ann@x".into()))),
        ]);

        // client encodes a call, server decodes it (round-trips through bytes)
        let req = iface.client_encode(0, &[user.clone()]).unwrap();
        let (method, args) = iface.server_decode(&req).unwrap();
        assert_eq!(method, 0);
        assert_eq!(args[0], user);

        // server replies; client decodes
        let reply = iface.server_encode_reply(0, Some(&Value::Bool(true))).unwrap();
        assert_eq!(iface.client_decode_reply(0, &reply).unwrap(), Some(Value::Bool(true)));

        // and a full transport-driven call + serve
        struct T { last: Vec<u8> }
        impl Transport for T { fn request(&mut self, req: &[u8]) -> Vec<u8> { self.last = req.to_vec(); iface_server(&self.last) } }
        fn iface_server(req: &[u8]) -> Vec<u8> {
            struct H;
            impl Handler for H { fn invoke(&mut self, _m: u32, _a: &[Value]) -> Option<Value> { Some(Value::Bool(true)) } }
            let env = schema::parse("struct User { id: u64, name: str, email: str? } interface Repo { store(u: User) -> bool; }").unwrap();
            let iface = Interface::new(&env, "Repo").unwrap();
            serve_one(&iface, &mut H, req).unwrap()
        }
        let mut t = T { last: Vec::new() };
        let out = iface.call(&mut t, 0, &[user]).unwrap();
        assert_eq!(out, Some(Value::Bool(true)));

        // direct marshal sanity: encode/decode a User with None email too
        let ty = easy_lang_frontends::types::Type::Named("User".into());
        let mut buf = Vec::new();
        let u2 = Value::Struct(vec![Value::U64(9), Value::Str("bob".into()), Value::None]);
        encode(&env, &ty, &u2, &mut buf).unwrap();
        let mut pos = 0;
        assert_eq!(decode(&env, &ty, &buf, &mut pos).unwrap(), u2);
    }

    #[test]
    fn json_over_stub_cross_language_roundtrip() {
        use easy_lang_frontends::{schema, json, marshal::{Value}};
        use easy_lang_frontends::stub::{Interface, Transport, serve_one, Handler};
        // One schema type, two "languages": the client (any family language) and
        // the server speak JSON of the SAME schema type across the interface; the
        // JSON structure is the shared codec (src/json.rs), written once.
        let schema_src = "struct User { id: u64, name: str, email: str?, roles: [str] } \
                          interface Repo { echo(u: User) -> User; }";
        let env = schema::parse(schema_src).unwrap();
        let iface = Interface::new(&env, "Repo").unwrap();
        let user_ty = easy_lang_frontends::types::Type::Named("User".into());

        let user = Value::Struct(vec![
            Value::U64(7),
            Value::Str("ann \"the\" dev".into()),
            Value::Some(Box::new(Value::Str("ann@x".into()))),
            Value::List(vec![Value::Str("admin".into()), Value::Str("dev".into())]),
        ]);

        // CLIENT: encode the call via the stub (binary boundary), then also show the
        // same value as JSON (the shared codec) — proving both surfaces agree.
        let req = iface.client_encode(0, &[user.clone()]).unwrap();

        // SERVER (other language): decode, then re-emit its reply as JSON text,
        // decode the JSON with the shared codec, and hand it back.
        struct Echo;
        impl Handler for Echo {
            fn invoke(&mut self, _m: u32, args: &[Value]) -> Option<Value> {
                let env = schema::parse("struct User { id: u64, name: str, email: str?, roles: [str] } interface Repo { echo(u: User) -> User; }").unwrap();
                let ty = easy_lang_frontends::types::Type::Named("User".into());
                // JSON round-trip of the incoming value (shared codec)
                let j = json::to_string(&env, &ty, &args[0]).unwrap();
                Some(json::decode(&env, &ty, &j).unwrap())
            }
        }
        let reply = serve_one(&iface, &mut Echo, &req).unwrap();

        // CLIENT: decode the reply and check it equals the original user.
        let got = iface.client_decode_reply(0, &reply).unwrap().unwrap();
        assert_eq!(got, user);

        // And the JSON text itself is the schema-driven shape both sides share.
        let j = json::to_string(&env, &user_ty, &user).unwrap();
        assert!(j.contains("\"id\":7") && j.contains("\"roles\":[\"admin\",\"dev\"]"));

        // Full transport-driven call as well.
        struct T { last: Vec<u8> }
        impl Transport for T { fn request(&mut self, r: &[u8]) -> Vec<u8> { self.last = r.to_vec();
            let env = schema::parse("struct User { id: u64, name: str, email: str?, roles: [str] } interface Repo { echo(u: User) -> User; }").unwrap();
            let iface = Interface::new(&env, "Repo").unwrap();
            serve_one(&iface, &mut Echo, &self.last).unwrap() } }
        let mut t = T { last: Vec::new() };
        let out = iface.call(&mut t, 0, &[user.clone()]).unwrap().unwrap();
        assert_eq!(out, user);
    }

    #[test]
    fn fiber_context_switch_runs() {
        // Compile + run the fiber example: two stacks, cooperative ctx_switch.
        let src = std::fs::read_to_string("examples/fiber.fl").unwrap();
        let elf = easy_lang_frontends::compile_source_for(&src, easy_elf::Target::Linux).expect("compile");
        let path = format!("/tmp/easyc_fiber_{}.elf", elf.len());
        std::fs::write(&path, &elf).unwrap();
        std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
        let st = std::process::Command::new(&path).status().unwrap();
        let _ = std::fs::remove_file(&path);
        assert_eq!(st.code(), Some(3), "fiber ping-pong should yield steps=3");
    }

    #[test]
    fn schema_rpc_over_http1() {
        use easy_lang_frontends::{schema, marshal::Value};
        use easy_lang_frontends::stub::{Interface, Transport, serve_one, Handler};
        use easy_lang_frontends::http::{build_response, serve_http_request, parse_request, HttpTransport};
        // A schema interface spoken over HTTP/1.1: the SAME stub/marshal, only the
        // Transport changes. Proves the shared HTTP adapter reuses everything.
        let src = "struct User { id: u64, name: str } interface Repo { echo(u: User) -> User; }";
        let env = schema::parse(src).unwrap();
        let iface = Interface::new(&env, "Repo").unwrap();
        let user = Value::Struct(vec![Value::U64(7), Value::Str("ann".into())]);

        // inner transport = a fake TCP connection; server parses HTTP, runs serve_one.
        struct Conn;
        impl Transport for Conn {
            fn request(&mut self, wire: &[u8]) -> Vec<u8> {
                // server side of the socket: read the raw HTTP request bytes, respond.
                let env = schema::parse("struct User { id: u64, name: str } interface Repo { echo(u: User) -> User; }").unwrap();
                let iface = Interface::new(&env, "Repo").unwrap();
                serve_http_request(wire, |body| {
                    struct Echo;
                    impl Handler for Echo { fn invoke(&mut self, _m: u32, a: &[Value]) -> Option<Value> { Some(a[0].clone()) } }
                    serve_one(&iface, &mut Echo, body).unwrap()
                }, "application/octet-stream")
            }
        }
        let mut t = HttpTransport::new(Conn, "/repo", "application/octet-stream");
        let out = iface.call(&mut t, 0, &[user.clone()]).unwrap();
        assert_eq!(out, Some(user));

        // sanity: the wire really was HTTP
        let wire = easy_lang_frontends::http::build_request("POST", "/repo", "application/octet-stream", &[1,2,3]);
        let req = parse_request(&wire).unwrap();
        assert_eq!(req.method, "POST");
        let _ = build_response(200, "x", b"y");
    }

    #[test]
    fn schema_rpc_over_real_tcp() {
        use easy_lang_frontends::{schema, marshal::Value};
        use easy_lang_frontends::stub::{Interface, Transport, Handler};
        use easy_lang_frontends::netserver::{serve_http, NetClient};
        use easy_lang_frontends::http::{build_request, parse_response};
        use std::io::{Read, Write};
        use std::net::{TcpListener, TcpStream};

        // read a full HTTP message (headers + Content-Length body) from a socket.
        fn recv_http(conn: &mut TcpStream) -> Vec<u8> {
            let mut buf = Vec::new();
            let mut tmp = [0u8; 1024];
            loop {
                let n = conn.read(&mut tmp).unwrap();
                if n == 0 { break; }
                buf.extend_from_slice(&tmp[..n]);
                if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&buf[..pos]).to_string();
                    let cl = head.split("\r\n")
                        .find_map(|l| l.strip_prefix("Content-Length:").map(|v| v.trim().parse::<usize>().unwrap_or(0)))
                        .unwrap_or(0);
                    if buf.len() >= pos + 4 + cl { break; }
                }
            }
            buf
        }

        let schema_src = "struct User { id: u64, name: str } interface Repo { echo(u: User) -> User; }";
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();

        // SERVER thread: accept one conn, read full HTTP, serve_http, write reply.
        let server = std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            let raw = recv_http(&mut conn);
            let env = schema::parse("struct User { id: u64, name: str } interface Repo { echo(u: User) -> User; }").unwrap();
            let iface = Interface::new(&env, "Repo").unwrap();
            struct Echo;
            impl Handler for Echo { fn invoke(&mut self, _m: u32, a: &[Value]) -> Option<Value> { Some(a[0].clone()) } }
            let resp = serve_http(&iface, &mut Echo, &raw);
            conn.write_all(&resp).unwrap();
            conn.flush().unwrap();
        });

        // CLIENT: a Transport that does HTTP over a fresh TCP connection each call.
        struct TcpHttp { addr: String }
        impl Transport for TcpHttp {
            fn request(&mut self, frame: &[u8]) -> Vec<u8> {
                let mut s = TcpStream::connect(&self.addr).unwrap();
                s.write_all(&build_request("POST", "/repo", "application/octet-stream", frame)).unwrap();
                s.flush().unwrap();
                let buf = recv_http(&mut s);
                parse_response(&buf).unwrap().1
            }
        }

        let env = schema::parse(schema_src).unwrap();
        let iface = Interface::new(&env, "Repo").unwrap();
        let client = NetClient::new(&iface);
        let user = Value::Struct(vec![Value::U64(42), Value::Str("bob".into())]);
        let mut t = TcpHttp { addr };
        let out = client.call(&mut t, "echo", &[user.clone()]).unwrap();
        server.join().unwrap();
        assert_eq!(out, Some(user));
    }

    #[test]
    fn netserver_serve_http_dispatches() {
        use easy_lang_frontends::{schema, marshal::Value};
        use easy_lang_frontends::stub::{Interface, Transport, Handler};
        use easy_lang_frontends::netserver::serve_http;
        use easy_lang_frontends::http::{build_request, parse_response, HttpTransport};
        // Compose NetServer::serve_http into a Transport so Interface::call rides
        // through HTTP -> serve_http -> serve_one -> handler and back.
        let src = "struct User { id: u64, name: str } interface Repo { echo(u: User) -> User; }";
        let env = schema::parse(src).unwrap();
        let iface = Interface::new(&env, "Repo").unwrap();

        struct Conn;
        impl Transport for Conn {
            fn request(&mut self, wire: &[u8]) -> Vec<u8> {
                let env = schema::parse("struct User { id: u64, name: str } interface Repo { echo(u: User) -> User; }").unwrap();
                let iface = Interface::new(&env, "Repo").unwrap();
                struct Echo;
                impl Handler for Echo { fn invoke(&mut self, _m: u32, a: &[Value]) -> Option<Value> { Some(a[0].clone()) } }
                serve_http(&iface, &mut Echo, wire)
            }
        }
        let user = Value::Struct(vec![Value::U64(9), Value::Str("zoe".into())]);
        let mut t = HttpTransport::new(Conn, "/repo", "application/octet-stream");
        let out = iface.call(&mut t, 0, &[user.clone()]).unwrap();
        assert_eq!(out, Some(user));

        // and a raw HTTP request through serve_http yields a well-formed 200
        let wire = build_request("POST", "/repo", "application/octet-stream", &[0u8,0,0,0]);
        let env2 = schema::parse(src).unwrap();
        let iface2 = Interface::new(&env2, "Repo").unwrap();
        struct H0; impl Handler for H0 { fn invoke(&mut self, _m: u32, _a: &[Value]) -> Option<Value> { None } }
        let resp = serve_http(&iface2, &mut H0, &wire);
        let (st, _) = parse_response(&resp).unwrap();
        assert_eq!(st, 200);
    }

    #[test]
    fn json_boundary_stub_roundtrip() {
        use easy_lang_frontends::{schema, marshal::Value};
        use easy_lang_frontends::stub::{Interface, TextTransport};
        // Scheme 1: serialization happens AT the boundary. The SAME interface can
        // be spoken as JSON with no code generation and no local bindings.
        let env = schema::parse(
            "struct User { id: u64, name: str, email: str? } interface Repo { echo(u: User) -> User; get(k: i64) -> str?; }"
        ).unwrap();
        let iface = Interface::new(&env, "Repo").unwrap();
        let user = Value::Struct(vec![Value::U64(7), Value::Str("ann".into()), Value::None]);

        // client encodes as JSON, server decodes it (same schema type)
        let req = iface.client_encode_json(0, &[user.clone()]).unwrap();
        assert!(req.starts_with("{\"m\":0,\"args\":["));
        let (m, args) = iface.server_decode_json(&req).unwrap();
        assert_eq!(m, 0);
        assert_eq!(args[0], user);

        // reply as JSON + client decode
        let reply = iface.server_encode_reply_json(0, Some(&user)).unwrap();
        assert_eq!(iface.client_decode_reply_json(0, &reply).unwrap(), Some(user.clone()));

        // optional return (get) -> null path
        let r2 = iface.server_encode_reply_json(1, Some(&Value::None)).unwrap();
        assert_eq!(r2, "null");
        assert_eq!(iface.client_decode_reply_json(1, "null").unwrap(), Some(Value::None));

        // full text-transport call (e.g. over HTTP/pipe/log)
        struct Echo;
        impl TextTransport for Echo {
            fn request_text(&mut self, req: &str) -> String {
                let env = schema::parse("struct User { id: u64, name: str, email: str? } interface Repo { echo(u: User) -> User; get(k: i64) -> str?; }").unwrap();
                let iface = Interface::new(&env, "Repo").unwrap();
                let (m, args) = iface.server_decode_json(req).unwrap();
                iface.server_encode_reply_json(m, Some(&args[0])).unwrap()
            }
        }
        let mut t = Echo;
        let out = iface.call_json(&mut t, 0, &[user.clone()]).unwrap();
        assert_eq!(out, Some(user));

        // unknown field rejected (schema-driven strictness)
        assert!(iface.client_decode_reply_json(0, "{\"id\":9,\"name\":\"x\",\"bogus\":1}").is_err());
    }


    #[test]
    fn nodule_parallel_isolated_heaps() {
        // Nodule is Send (plain data); distinct runtimes on threads -> isolated heaps.
        use easy_lang_frontends::nodule::Nodule;
        use easy_lang_frontends::managed::GcPolicy;
        let hs: Vec<_> = (0..4).map(|k| std::thread::spawn(move || {
            let mut n = Nodule::new();
            let d = n.spawn("d", GcPolicy::MarkSweep);
            for _ in 0..(k + 1) { n.alloc(d, 1, Vec::new()); }
            let cnt = n.live_count(d);
            n.collect(d, &[]);           // free all (no roots)
            (cnt, n.live_count(d))
        })).collect();
        for (k, h) in hs.into_iter().enumerate() {
            let (before, after) = h.join().unwrap();
            assert_eq!(before, k + 1, "domain k allocated k+1");
            assert_eq!(after, 0, "all freed, isolated per thread");
        }
    }

    #[test]
    fn parallel_domains_run_concurrently() {
        // Each domain is isolated (own Nodule heap/mailbox), so distinct programs can
        // run on separate OS threads concurrently. Verify each computes correctly.
        use easy_lang_frontends::lang0005;
        use easy_lang_frontends::ssa::Interp;
        let srcs: Vec<(&str, i64)> = vec![
            ("func main() { let s = 0\nlet i = 1\nwhile i <= 100 { s = s + i\ni = i + 1 }\nprint(s) }", 5050),
            ("func main() { print(6 * 7) }", 42),
            ("func main() { let s = 0\nlet i = 1\nwhile i <= 10 { s = s + i\ni = i + 1 }\nprint(s) }", 55),
            ("func main() { print(1000 - 1) }", 999),
        ];
        let handles: Vec<_> = srcs.into_iter().map(|(code, _expect)| {
            let code = code.to_string();
            std::thread::spawn(move || {
                let p = lang0005::compile_gorn(&code).unwrap();
                Interp::run_program(&p).unwrap()
            })
        }).collect();
        let results: Vec<Vec<String>> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        assert_eq!(results[0], vec!["5050".to_string()]);
        assert_eq!(results[1], vec!["42".to_string()]);
        assert_eq!(results[2], vec!["55".to_string()]);
        assert_eq!(results[3], vec!["999".to_string()]);
    }




    #[test]
    fn earthvm_modes_jit_and_aot() {
        use easy_lang_frontends::earthvm::{default_earthvm, Mode};
        // Mode::Jit: whole-jittable program runs native, output captured.
        let mut g = default_earthvm(1_000_000);
        g.set_mode(Mode::Jit);
        let id = g.submit("lang0005", "n", "print(6 * 7)").unwrap();
        assert!(g.jobs.last().unwrap().native);
        g.run().unwrap();
        assert_eq!(g.output(id), vec!["42".to_string()], "JIT native ran via EarthVm");
        // Mode::Aot: lang0004 emits a real ELF that executes and returns 42.
        let mut g = default_earthvm(1000);
        g.set_mode(Mode::Aot);
        let _ = g.submit("lang0004", "b", "func main() -> i64 {\nreturn 40 + 2\n}").unwrap();
        let elf = g.last_elf().expect("AOT ELF").to_vec();
        assert_eq!(&elf[0..4], b"\x7fELF");
        let path = format!("/tmp/easyc_earthvm_aot_{}.elf", elf.len());
        std::fs::write(&path, &elf).unwrap();
        std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
        let code = std::process::Command::new(&path).status().unwrap().code().unwrap_or(-1);
        let _ = std::fs::remove_file(&path);
        assert_eq!(code, 42, "EarthVm AOT-emitted ELF runs and returns 40+2");
    }

    #[test]
    fn gorn_merged_into_earthvm_ir_tier() {
        // gorn5 is merged into Basalt: Basalt registers as a EarthVm language and runs on
        // the shared IR/JIT tier, AND keeps its AOT-to-ELF path.
        use easy_lang_frontends::earthvm::{default_earthvm, Mode};
        // JIT tier: multi-function Basalt program runs via the shared IR.
        let mut g = default_earthvm(1_000_000);
        let id = g.submit("lang0004", "bs", "func sq(x) { return x * x }\nfunc main() { print(sq(7) + sq(3)) }").unwrap();
        g.run().unwrap();
        assert_eq!(g.output(id), vec!["58".to_string()], "Basalt runs on EarthVm's shared IR tier");
        // AOT tier: the same language also emits a standalone ELF.
        let mut g2 = default_earthvm(1000);
        g2.set_mode(Mode::Aot);
        let _ = g2.submit("lang0004", "b", "func main() -> i64 {\nreturn 40 + 2\n}").unwrap();
        let elf = g2.last_elf().expect("Basalt AOT ELF").to_vec();
        assert_eq!(&elf[0..4], b"\x7fELF");
    }


    #[test]
    fn opal_lists_bypass_private_vm() {
        // Opal list/dict/class/slice/generator/async/builtin programs lower DIRECTLY to the
        // canonical SSA IR (no private bytecode VM, no ir::Interp) and run on ssa::Interp.
        use easy_lang_frontends::{opal, ssa::Interp};
        let run = |s: &str| Interp::run_program_opal(&opal::to_ssa(s).unwrap()).unwrap();
        assert_eq!(run("let xs = [1, 2, 3]\nlet d = {\"k\": 9}\nlet r = xs[1] + d[\"k\"]\nprint(r)"), vec!["11".to_string()]);
        assert_eq!(run("class P { fn get(self) { return self.x } }\nlet p = P()\np.x = 42\nprint(p.get())"), vec!["42".to_string()]);
        assert_eq!(run("let xs = [1,2,3,4,5]\nprint(xs[1:3])\nlet s = \"hello\"\nprint(s[1:4])"), vec!["[2, 3]".to_string(), "ell".to_string()]);
        assert_eq!(run("fn g(n) { let i = 0\nwhile i < n { yield i * i\ni = i + 1 } }\nlet s = 0\nfor v in g(4) { s = s + v }\nprint(s)"), vec!["14".to_string()]);
        assert_eq!(run("async fn f() { return 42 }\nlet h = spawn(f())\nlet r = await h\nprint(r)"), vec!["42".to_string()]);
        assert_eq!(run(concat!(
            "print(\"ab\".upper())\n",
            "print(\",\".join([1,2,3]))\n",
            "print(sum([1,2,3]))\n",
            "print(sorted([3,1,2]))\n",
        )), vec!["AB".to_string(), "1,2,3".to_string(), "6".to_string(), "[1, 2, 3]".to_string()]);
    }

    #[test]
    fn opal_sends_list_to_ir_domain() {
        // Cross-domain: an Opal program (lowered to SSA) sends a list to another domain;
        // the receiver reads its elements from the shared Nodule — all on the SSA pipeline.
        use easy_lang_frontends::{opal, ssa::Interp, managed::GcPolicy, nodule::Nodule};
        let mut nod = Nodule::new();
        let d0 = nod.spawn("lang0006", GcPolicy::RefcountCycle);
        let d1 = nod.spawn("reader", GcPolicy::MarkSweep);
        let send = opal::to_ssa("let xs = [10, 20, 30]\nsend(xs, 1)\nprint(len(xs))").unwrap();
        let recv = opal::to_ssa("let got = recv()\nprint(got[0] + got[2])\nprint(len(got))").unwrap();
        Interp::run_domains(&[send, recv], &mut nod, &[d0, d1]).unwrap();
        assert_eq!(nod.output(d0), vec!["3".to_string()]);
        assert_eq!(nod.output(d1), vec!["40".to_string(), "3".to_string()]);
    }

    fn run_gorn5_native(src: &str) -> Vec<String> {
        // Unified SSA pipeline: gorn5 compiles straight to SSA (lang0005).
        let ssa = easy_lang_frontends::lang0005::compile_gorn(src).unwrap();
        easy_lang_frontends::ssa::Interp::run_program(&ssa).unwrap()
    }

    #[test]
    fn aot_short_circuit_ir() {
        // IR and/or short-circuit (Go/Kotlin/Dart semantics): right side not evaluated.
        let out = run_gorn5_native("func side() { print(\"EVAL\") return 1 }\nfunc main() { if 1 > 2 and side() == 1 { print(\"no\") }\nif 1 < 2 or side() == 1 { print(\"ok\") } }");
        assert_eq!(out, vec!["ok".to_string()], "short-circuit skips side() both times");
        // boolean values
        let out2 = run_gorn5_native("func main() { print(1 < 2 and 2 < 3)\nprint(1 > 2 and 2 < 3)\nprint(1 > 2 or 2 < 3)\nprint(1 > 2 or 2 > 3) }");
        assert_eq!(out2, vec!["true".to_string(), "false".to_string(), "true".to_string(), "false".to_string()]);
    }

    #[test]
    fn aot_boolean_ops() {
        // and/or/not in the IR frontend, native.
        let out = run_gorn5_native("func main() { print(not (1 == 2))\nprint(not (1 == 1))\nif 1 < 2 and 3 < 4 { print(88) }\nif 1 == 2 or 5 == 5 { print(99) } }");
        assert_eq!(out, vec!["true".to_string(), "false".to_string(), "88".to_string(), "99".to_string()]);
    }

    #[test]
    fn aot_break_continue() {
        // break in while, continue in for, native.
        let out = run_gorn5_native("func main() { let i = 0\nwhile i < 10 { if i == 3 { break }\ni = i + 1 }\nprint(i)\nlet s = 0\nfor j := 0; j < 5; j = j + 1 { if j == 2 { continue }\ns = s + j }\nprint(s) }");
        assert_eq!(out, vec!["3".to_string(), "8".to_string()]);
    }






    #[test]
    fn three_surfaces_agree_on_width_layout() {
        use easy_lang_frontends::{schema, ddl, proto, abi};
        let fields = "a: u8, b: u16, c: i32, d: u64, e: bool";
        let s_env = schema::parse(&format!("struct Packed {{ {} }}", fields)).unwrap();
        let d_env = ddl::parse(&format!("table Packed {{ {} }}", fields)).unwrap();
        let p_env = proto::parse(&format!("message Packed {{ {} }}", fields)).unwrap();
        let sl = abi::struct_layout(&s_env, "Packed", &mut Vec::new()).unwrap();
        let dl = abi::struct_layout(&d_env, "Packed", &mut Vec::new()).unwrap();
        let pl = abi::struct_layout(&p_env, "Packed", &mut Vec::new()).unwrap();
        assert_eq!(sl, dl);
        assert_eq!(sl, pl);
        assert_eq!(sl.layout.size, 24);
        // exact per-field offsets
        assert_eq!(sl.fields[0].1, 0);   // u8
        assert_eq!(sl.fields[1].1, 2);   // u16
        assert_eq!(sl.fields[2].1, 4);   // i32
        assert_eq!(sl.fields[3].1, 8);   // u64
        assert_eq!(sl.fields[4].1, 16);  // bool
    }

    #[test]
    fn module_ir_is_neutral_across_languages() {
        let src = "struct Point { x: i64, y: i64 } fn manhattan(p: ref Point) -> i64 { return p.x + p.y; }";
        let a = module_ir_text("geo", src, "lang0000").unwrap();
        let b = module_ir_text("geo", src, "lang0001").unwrap();
        assert!(a.contains("lang lang0000") && b.contains("lang lang0001"));
        let pa = easy_lang_frontends::module::ModuleIr::parse(&a).unwrap();
        let pb = easy_lang_frontends::module::ModuleIr::parse(&b).unwrap();
        assert_eq!(pa.structs, pb.structs);
        assert_eq!(pa.funcs, pb.funcs);
    }

    #[test]
    fn obsidian_hm_inference_modules() {        // Obsidian has REAL Hindley-Milner inference (unification, let-polymorphism, occurs
        // check) and module/functor semantics (field access through instantiation).
        use easy_lang_frontends::obsidian;
        // principal types
        assert_eq!(obsidian::infer_type_of("let id x = x", "id").unwrap(), "('a -> 'a)", "id is polymorphic");
        assert_eq!(obsidian::infer_type_of("let k x = fun y -> x", "k").unwrap(), "('a -> ('b -> 'a))", "K combinator typed");
        assert_eq!(obsidian::infer_type_of("let f x = x + 1", "f").unwrap(), "(int -> int)", "f monomorphic int");
        // let-polymorphism: id used at int AND bool
        assert!(obsidian::check("let id x = x\nlet a = id 5\nlet b = id true").is_ok(), "let-polymorphism");
        // ill-typed program rejected: f true where f : int -> int
        assert!(obsidian::check("let f x = x + 1\nlet bad = f true").is_err(), "applying f to bool rejected");
        // occurs check / self-application rejected
        assert!(obsidian::check("let f x = x x").is_err(), "infinite type rejected");
        // module field access: M.base + 2 = 42
        assert_eq!(obsidian::run("module M = struct let base = 40 end\nlet main u = print_int (M.base + 2)").unwrap(), vec!["42".to_string()], "module field access");
        // functor application: N = F(M); N.inc = M.base = 40
        assert_eq!(obsidian::run("module M = struct let base = 40 end\nfunctor F(X) = struct let inc = X.base end\nmodule N = F(M)\nlet main u = print_int N.inc").unwrap(), vec!["40".to_string()], "functor instantiation");
    }

    #[test]
    fn spinel_implicit_typeclass_resolution() {
        // Spinel has REAL implicit/`given` resolution: a function requesting `using s: C[T]`
        // gets the in-scope `given C[T]` passed implicitly; no matching given is rejected.
        use easy_lang_frontends::spinel;
        // resolution finds Show[Int] (the given's value 100 flows in as __dict)
        let ok = "given ShowInt: Show[Int] = 100\nfn showv(x: Int)(using s: Show[Int]) -> Str {\nreturn __dict\n}\nfn main() {\nprintln(showv(42))\n}";
        assert_eq!(spinel::run(ok).unwrap(), vec!["100".to_string()], "given Show[Int] resolved");
        // a different given value resolves for a different type
        let ok2 = "given ShowInt: Show[Int] = 7\ngiven ShowBool: Show[Bool] = 9\nfn showv(x: Bool)(using s: Show[Bool]) -> Str {\nreturn __dict\n}\nfn main() {\nprintln(showv(true))\n}";
        assert_eq!(spinel::run(ok2).unwrap(), vec!["9".to_string()], "given Show[Bool] resolved");
        // no matching given => rejected
        let bad = "given ShowInt: Show[Int] = 100\nfn showv(x: Bool)(using s: Show[Bool]) -> Str {\nreturn __dict\n}\nfn main() {\nprintln(showv(true))\n}";
        assert!(spinel::run(bad).is_err(), "missing given rejected");
        // plain type mismatch also rejected
        assert!(spinel::run("fn f(x: Int) -> Int {\nreturn x\n}\nfn main() {\nprintln(f(true))\n}").is_err(), "arg type mismatch rejected");
    }

    #[test]
    fn mica_structural_gradual_typing() {
        // Mica has REAL structural typing + gradual (optional) checking.
        use easy_lang_frontends::mica;
        // structural width subtyping: a wider object is assignable to a narrower type
        let ok = "function main() {\nlet p: {x: Int, y: Int} = {x: 1, y: 2, z: 3};\nconsole.log(p.x + p.y);\n}";
        assert_eq!(mica::run(ok).unwrap(), vec!["3".to_string()], "width subtyping accepted");
        // structural mismatch: {x} is NOT assignable to {x,y}
        let bad = "function take(p: {x: Int, y: Int}) -> Int {\nreturn p.x + p.y;\n}\nfunction main() {\nlet q = {x: 1};\nconsole.log(take(q));\n}";
        assert!(mica::run(bad).is_err(), "missing required field rejected");
        // gradual: `any` flows dynamically (no static error)
        assert_eq!(mica::run("function main() {\nlet a = 5;\nlet b: any = a + 3;\nconsole.log(b);\n}").unwrap(), vec!["8".to_string()], "any is dynamic");
        // gradual: field access on `any` is a dynamic operation (allowed)
        assert_eq!(mica::run("function main() {\nlet p: any = {v: 7};\nconsole.log(p.v);\n}").unwrap(), vec!["7".to_string()], "any field access");
        // static: concrete annotation mismatch is rejected
        assert!(mica::run("function main() {\nlet x: Int = true;\nconsole.log(x);\n}").is_err(), "Bool to Int rejected");
    }

    #[test]
    fn slate_persistent_stm() {
        // Slate has REAL persistent immutable structures + STM transactions with rollback.
        use easy_lang_frontends::slate;
        // persistent: assoc returns a NEW map; the original is unchanged
        let (v1, v2) = slate::persistent_demo();
        assert_eq!(v1, "{1 10}", "original map unchanged");
        assert_eq!(v2, "{1 10, 2 20}", "assoc produces a new version");
        // assoc in a program: count of original stays 1, new is 2
        let p = "(def m (hash-map 1 10))\n(def m2 (assoc m 2 20))\n(println (count m))\n(println (count m2))";
        assert_eq!(slate::run(p).unwrap(), vec!["1".to_string(), "2".to_string()], "persistent map versions");
        // STM: two committed transactions accumulate (10 + 5 = 15)
        let inc = "(def r (ref 0))\n(dosync (alter r inc 10))\n(dosync (alter r inc 5))\n(println (deref r))";
        let out = slate::run(inc).unwrap();
        assert_eq!(out[0], "15", "committed STM writes accumulate");
        // STM: an invariant violation aborts the transaction and rolls back
        let abort = "(def r (ref 0))\n(dosync (alter r inc 10) (assert-invariant (> (deref r) 100)))\n(println (deref r))";
        let out = slate::run(abort).unwrap();
        assert_eq!(out[0], "0", "aborted transaction rolls back");
        assert!(out.iter().any(|l| l.contains("aborted")), "abort is observable");
        // STM: a satisfied invariant commits
        let ok = "(def r (ref 0))\n(dosync (alter r inc 10) (assert-invariant (> (deref r) 0)))\n(println (deref r))";
        assert_eq!(slate::run(ok).unwrap()[0], "10", "satisfied invariant commits");
    }

    #[test]
    fn tourmaline_arrays_broadcast_multidispatch() {
        // Tourmaline has REAL n-dimensional arrays, broadcasting, and multiple dispatch.
        use easy_lang_frontends::tourmaline;
        // n-dim array + element broadcast: [10,20,30] .+ 1 = [11 21 31]
        let a = "function main()\nlet a = zeros(3)\na[1] = 10\na[2] = 20\na[3] = 30\nlet b = a .+ 1\nprintln(b)\nend";
        assert_eq!(tourmaline::run(a).unwrap(), vec!["[11 21 31]".to_string()], "array broadcasting");
        // 2-D matrix + scalar broadcast
        let m = "function main()\nlet m = zeros(2, 2)\nm[1,1] = 1\nm[2,2] = 4\nlet n = m .+ 9\nprintln(n)\nend";
        assert_eq!(tourmaline::run(m).unwrap(), vec!["[[10 9], [9 13]]".to_string()], "matrix broadcast");
        // multiple dispatch: area(Int)=x*x; area(Array)=sum
        let md = "function area(x::Int)\nreturn x * x\nend\nfunction area(a::Array)\nreturn sum(a)\nend\nfunction main()\nprintln(area(5))\nend";
        assert_eq!(tourmaline::run(md).unwrap(), vec!["25".to_string()], "dispatch on Int method");
        // no matching method rejected
        assert!(tourmaline::run("function area(x::Int)\nreturn x\nend\nfunction main()\nprintln(area(true))\nend").is_err(), "no matching method rejected");
        // out-of-bounds index rejected
        assert!(tourmaline::run("function main()\nlet a = zeros(2)\nprintln(a[5])\nend").is_err(), "index out of bounds rejected");
    }

    #[test]
    fn onyx_supervision_selective_receive() {
        // Onyx has isolated actor processes under a supervision tree (restart-on-failure)
        // and selective receive (wait for a specific tag, leaving others queued).
        use easy_lang_frontends::onyx;
        // healthy actor under a supervisor: 0 restarts
        let ok = "actor Worker do\nprint(1)\nend\nsupervisor S { child = Worker, max = 3 }\ndef main do\nprint(0)\nend";
        assert_eq!(onyx::run(ok).unwrap(), vec!["1".to_string(), "0".to_string(), "supervisor S ok (0 restarts)".to_string()], "healthy supervision");
        // crashing actor: restarted up to the limit, then escalated
        let flaky = "actor Flaky do\ncrash()\nend\nsupervisor S { child = Flaky, max = 2 }\ndef main do\nprint(9)\nend";
        let out = onyx::run(flaky).unwrap();
        assert!(out.iter().any(|l| l.contains("restart 1/2")), "restart 1");
        assert!(out.iter().any(|l| l.contains("restart 2/2")), "restart 2");
        assert!(out.iter().any(|l| l.contains("escalated")), "escalates past limit");
        // selective receive: wait for a specific tag, leave others queued
        let sel = "def main do\nsend(self, (\"hello\", 1))\nsend(self, (\"bye\", 2))\nprint(recv {bye})\nprint(recv {hello})\nprint(recv {missing})\nend";
        assert_eq!(onyx::run(sel).unwrap(), vec!["bye=2".to_string(), "hello=1".to_string(), "none".to_string()], "selective receive");
        // static: supervising an unknown actor is rejected
        assert!(onyx::run("supervisor S { child = Ghost, max = 1 }\ndef main do\nprint(0)\nend").is_err(), "unknown supervised actor rejected");
        // static: spawning an unknown actor is rejected
        assert!(onyx::run("actor A do\nend\ndef main do\nlet p = spawn(Ghost)\nprint(0)\nend").is_err(), "unknown spawn rejected");
    }

    #[test]
    fn fluorite_algebraic_effects() {
        // Fluorite has a REAL algebraic-effect runtime: a `perform` suspends to the innermost
        // handler, and the handler's `resume k v` continues the suspended computation with v.
        use easy_lang_frontends::fluorite;
        // handler resumes with x+1 -> 41 perform -> 42
        let resume = "effect Ask { question : Int -> Int }\nfn main() {\nhandle Ask { question(x, k) => { resume k (x + 1) } } in {\nlet a: Int = perform question(41)\nprint(a)\n}\n}";
        assert_eq!(fluorite::run(resume).unwrap(), vec!["42".to_string()], "resume continues the computation");
        // unhandled effect is rejected at runtime
        let unhandled = "effect Ask { question : Int -> Int }\nfn main() {\nlet a: Int = perform question(41)\nprint(a)\n}";
        assert!(fluorite::run(unhandled).is_err(), "unhandled effect rejected");
        // handler that does NOT resume: the suspended continuation never runs
        let noresume = "effect Ask { question : Int -> Int }\nfn main() {\nhandle Ask { question(x, k) => { print(x) } } in {\nlet a: Int = perform question(7)\nprint(999)\n}\nprint(0)\n}";
        assert_eq!(fluorite::run(noresume).unwrap(), vec!["7".to_string(), "0".to_string()], "no resume discards continuation");
    }

    #[test]
    fn amber_eventloop_generational_gc() {
        // Amber has a REAL event loop with a microtask queue (observable ordering) and a
        // generational GC (young survivors are promoted to the old generation).
        use easy_lang_frontends::amber;
        // microtasks run AFTER synchronous code: 1, 3 (sync) then 2 (microtask)
        assert_eq!(amber::run("func main() { print(1); scheduleMicrotask { print(2) }; print(3); }").unwrap(),
            vec!["1".to_string(), "3".to_string(), "2".to_string(), "young=0 old=0".to_string()], "microtask ordering");
        // generational GC: two live young objects are promoted to old gen
        assert_eq!(amber::run("func main() { var a = new Obj(); var b = new Obj(); print(0); }").unwrap(),
            vec!["0".to_string(), "young=0 old=2".to_string()], "young survivors promoted to old");
        // static typing rejects Int := Bool
        assert!(amber::run("func main() { var x: Int = true; }").is_err(), "type mismatch rejected");
        // `await` outside an async function is rejected
        assert!(amber::run("func main() { await foo(); }").is_err(), "await outside async rejected");
    }

    #[test]
    fn diamond_typeclasses_laziness() {
        // Diamond has REAL type classes (instance resolution, rejecting missing instances),
        // static typing, and LAZY (call-by-need) evaluation.
        use easy_lang_frontends::diamond;
        // type-class instance resolution: show Int -> "42"
        assert_eq!(diamond::run("class Show a where show : a -> Str\ninstance Show Int where show = 5\nfn main() { print(show 42) }").unwrap(),
            vec!["42".to_string()], "Show Int instance resolves");
        // missing instance is a type error
        assert!(diamond::run("class Show a where show : a -> Str\ninstance Show Int where show = 5\nfn main() { print(show true) }").is_err(),
            "no instance for Show Bool rejected");
        // static typing rejects int+bool
        assert!(diamond::run("fn main() { print(1 + true) }").is_err(), "int+bool rejected");
        // laziness: const returns its first arg without forcing the second (1/0 never runs)
        assert_eq!(diamond::run("fn main() { print(const 7 (1 / 0)) }").unwrap(), vec!["7".to_string()], "lazy const");
        // sanity: the unforced expression alone would error
        assert!(diamond::run("fn main() { print(1 / 0) }").is_err(), "eager 1/0 errors");
    }

    #[test]
    fn sylth_arc_semantics() {
        // Quartz has REAL ARC: class instances are reference-counted and deinitialized at
        // scope exit (observable via the trailing `live=N` marker); structs have value
        // semantics; `weak` must target a class.
        use easy_lang_frontends::lang0003;
        // a class local is released at function exit -> live=0
        assert_eq!(lang0003::run("class Box { var v: Int\n}\nfunc main() { var a: Box = Box(); a.v = 5; print(a.v); }").unwrap(),
            vec!["5".to_string(), "live=0".to_string()], "ARC deinit at scope exit");
        // static typing: assigning Bool to an Int field is rejected
        assert!(lang0003::run("class Box { var v: Int\n}\nfunc main() { var a: Box = Box(); a.v = true; }").is_err(), "field type mismatch rejected");
        // weak must be a class type
        assert!(lang0003::run("func main() { var x: Int = 0; weak var w: Int = x; }").is_err(), "weak non-class rejected");
        // struct value semantics: copying a struct copies its fields
        assert_eq!(lang0003::run("struct P { var x: Int\n}\nfunc main() { var a: P = P(); a.x = 3; var b: P = a; b.x = 9; print(a.x); print(b.x); }").unwrap(),
            vec!["3".to_string(), "9".to_string(), "live=0".to_string()], "struct copy is independent");
    }

    #[test]
    fn ruven_ownership_semantics() {
        // Graphite has a REAL ownership/borrow checker: memory-unsafe programs are
        // rejected before execution.
        use easy_lang_frontends::lang0002;
        // valid move runs
        assert_eq!(lang0002::run("fn main() { let a: str = \"hi\"; let b: str = a; print(b); }").unwrap(), vec!["hi".to_string()]);
        // use after move rejected
        assert!(lang0002::run("fn main() { let a: str = \"hi\"; let b: str = a; print(a); }").is_err(), "use-after-move");
        // double move rejected
        assert!(lang0002::run("fn main() { let a: str = \"hi\"; let b: str = a; let c: str = a; print(b); }").is_err(), "double-move");
        // use after drop rejected
        assert!(lang0002::run("fn main() { let a: str = \"hi\"; drop(a); print(a); }").is_err(), "use-after-drop");
        // moving a borrowed value rejected
        assert!(lang0002::run("fn main() { let a: str = \"hi\"; let r: &str = &a; let b: str = a; print(b); }").is_err(), "move-while-borrowed");
        // shared borrows coexist
        assert_eq!(lang0002::run("fn main() { let a: str = \"hi\"; let r: &str = &a; let r2: &str = &a; print(*r); }").unwrap(), vec!["hi".to_string()]);
        // conflicting mutable + shared borrow rejected
        assert!(lang0002::run("fn main() { let mut a: str = \"hi\"; let r: &str = &a; let m: &mut str = &mut a; print(*r); }").is_err(), "mut-conflict");
        // Copy types are never moved
        assert_eq!(lang0002::run("fn main() { let a: i64 = 40; let b: i64 = a; print(a + b); }").unwrap(), vec!["80".to_string()]);
        // dropping a borrowed value rejected
        assert!(lang0002::run("fn main() { let a: str = \"hi\"; let r: &str = &a; drop(a); print(*r); }").is_err(), "drop-while-borrowed");
        // AOT: Graphite is a COMPILED language (not interpreted) — it lowers to the shared
        // Flint backend and emits a native ELF. A valid program compiles; an ownership
        // violation is refused before codegen (check runs first).
        assert!(lang0002::compile("fn main() -> i64 { let a: str = \"hi\"; let b: str = a; print(a); return 0; }", easy_elf::Target::Linux).is_err(), "AOT refuses use-after-move");
        let elf = lang0002::compile("fn main() -> i64 { let x: i64 = 20; let y: i64 = 22; print(x + y); }", easy_elf::Target::Linux).expect("native compile");
        assert_eq!(&elf[0..4], b"\x7fELF", "Graphite produces a native ELF (AOT, not interpreted)");
    }

    #[test]
    fn kael_typed_semantics() {
        // Jade has a REAL static type checker: ill-typed programs are rejected before
        // execution, and `Result` + `?` propagation is enforced.
        use easy_lang_frontends::lang0001;
        assert_eq!(lang0001::run("fun main() { val x: i64 = 6 * 7\nprint(x) }").unwrap(), vec!["42".to_string()]);
        assert!(lang0001::run("fun main() { val x: i64 = 1 + true\nprint(x) }").is_err(), "int+bool rejected");
        assert!(lang0001::run("fun f(x: i64?) -> i64 { return x + 1 }\nfun main() { }").is_err(), "unchecked nullable rejected");
        assert_eq!(lang0001::run("fun f(x: i64?) -> i64 { if x != null { return x + 1 }\nreturn 0 }\nfun main() { print(f(41)) }").unwrap(), vec!["42".to_string()], "null narrowing");
        let ok = "fun parse(s: i64) -> Result<i64, str> { if s < 0 { return Err(\"neg\") }\nreturn Ok(s) }\nfun run2(s: i64) -> Result<i64, str> { val v: i64 = parse(s)?\nreturn Ok(v + 1) }\nfun main() { print(run2(41)) }";
        assert_eq!(lang0001::run(ok).unwrap(), vec!["Ok(42)".to_string()], "? Ok path");
        let err = "fun parse(s: i64) -> Result<i64, str> { if s < 0 { return Err(\"neg\") }\nreturn Ok(s) }\nfun run2(s: i64) -> Result<i64, str> { val v: i64 = parse(s)?\nreturn Ok(v + 1) }\nfun main() { print(run2(0 - 5)) }";
        assert_eq!(lang0001::run(err).unwrap(), vec!["Err(neg)".to_string()], "? Err propagates");
        assert!(lang0001::run("fun parse(s: i64) -> Result<i64, str> { return Ok(s) }\nfun bad() -> i64 { val v: i64 = parse(1)?\nreturn v }\nfun main() { }").is_err(), "? outside Result fn rejected");
    }

    #[test]
    fn all_fifteen_languages_run() {
        // The full family: first batch (lang0000/lang0004/lang0006) + the 12 new languages. Each is
        // a real frontend with its own surface that lowers to the shared IR and runs on
        // EarthVm's shared runtime, producing 42 (or the language's own equivalent).
        use easy_lang_frontends::earthvm::default_earthvm;
        // Each language runs its OWN real source (its genuine syntax + semantics), so this
        // exercises the real frontends registered with EarthVm — not a keyword-reskin shell.
        let cases: &[(&str, &str, &str)] = &[
            ("lang0000", "fn main() -> i64 { print(42); return 0; }", "42"),
            ("lang0004", "func main() { print(6*7) }", "42"),
            ("lang0001", "fun main() { print(42) }", "42"),
            ("lang0003", "func main() { print(42); }", "42"),
            ("lang0011", "func main() { print(42); }", "42"),
            ("lang0002", "fn main() { print(42); }", "42"),
            ("lang0007", "function main() { console.log(42) }", "42"),
            ("lang0013", "def main() { println(42) }", "42"),
            ("lang0014", "let main u = print_int 42", "42"),
            ("lang0008", "def main do\nprint(42)\nend", "42"),
            ("lang0009", "(println 42)", "42"),
            ("lang0012", "fn main() { print(42) }", "42"),
            ("lang0015", "function main()\n  println(42)\nend", "42"),
            ("lang0010", "fn main() { print 42 }", "42"),
        ];
        for (lang, src, want) in cases {
            let mut g = default_earthvm(1_000_000);
            let id = g.submit(lang, "m", src).unwrap_or_else(|e| panic!("{} failed to compile: {}", lang, e));
            g.run().unwrap_or_else(|e| panic!("{} failed to run: {:?}", lang, e));
            assert_eq!(g.output(id), vec![want.to_string()], "language `{}` produced wrong output", lang);
        }
        // opal (separate script language) — runs on Opal's own runtime.
        let o = easy_lang_frontends::opal::run("print(6*7)", 1_000_000).unwrap();
        assert_eq!(o.stdout, vec!["42".to_string()]);
    }

    #[test]
    fn faleth_semantics() {
        // Flint (first batch): a systems language — compiled to a native ELF and run.
        // i64 exit code: sum 1..=10 = 55; then add(s,5)+1-1 = 60.
        let src = "fn sq(x: i64) -> i64 { return x * x; } \
                   fn main() -> i64 { \
                     let t = 0; \
                     let i = 1; \
                     while i <= 5 { t = t + sq(i); i = i + 1; } \
                     return t; \
                   }";
        // 1 + 4 + 9 + 16 + 25 = 55
        assert_eq!(run_linux(src, &[]), 55, "Flint: compile+run native (arith+while+fn)");
    }

    #[test]
    fn gorn_semantics() {
        // Basalt (first batch): Go-like, managed GC compiled into the binary.
        // Exercise managed string concat/len + a GC-tracked Vec surviving collection.
        let src = "func main() -> i64 {\n\
          bs_heap_init()\n\
          let a = \"hel\"\n bs_root_push(a)\n\
          let b = \"lo\"\n bs_root_push(b)\n\
          a.append(b)\n\
          let ok = 0\n\
          if a.len() == 5 { ok = ok + 1 }\n\
          let v = vec(2)\n v.push(7)\n v.push(35)\n\
          let roots = bs_alloc(0, 1)\n bs_set(roots, 0, v)\n bs_collect_roots(roots, 1)\n\
          if v.sum() == 42 { ok = ok + 2 }\n\
          return ok }";
        assert_eq!(run_lang0004(src), 3, "Basalt: managed string + Vec survives GC after collect");
    }

    #[test]
    fn opal_semantics() {
        // Opal (first batch): Python-like script on the canonical SSA pipeline.
        use easy_lang_frontends::{opal, ssa::Interp};
        let src = "fn fact(n) { if n <= 1 { return 1 }\nreturn n * fact(n - 1) }\n\
                   let xs = [10, 20, 30]\n\
                   print(fact(5))\n\
                   print(len(xs))\n\
                   print(xs[1] + xs[2])\n\
                   print(\", \".join([\"a\", \"b\"]))";
        let prog = opal::to_ssa(src).unwrap();
        assert_eq!(Interp::run_program_opal(&prog).unwrap(),
            vec!["120".to_string(), "3".to_string(), "50".to_string(), "a, b".to_string()]);
    }
}

#[cfg(test)]
mod wasm_plugin_bin_tests {
    use easy_lang_frontends::plugin::Language;
    #[test]
    fn core_language_wasm_plugins_run() {
        // If the core-language wasm plugins are built, they must load and run through the engine.
        // (CI builds them; local runs may skip when absent.)
        let found = super::discover_core_wasm_plugins();
        if found.is_empty() { return; }
        for (id, bytes) in found {
            let ext = easy_lang_frontends::plugin::ident_of(&id);
            let lang = easy_lang_frontends::wasm::WasmLangPlugin::load(&bytes, &id, ext, easy_lang_frontends::managed::GcPolicy::MarkSweep)
                .unwrap_or_else(|e| panic!("{id}: load failed: {e}"));
            // A trivial program per language that prints a known value.
            let (src, want) = match id.as_str() {
                "lang0000" => ("fn main() -> i64 { print(7); return 0; }", "7"),
                "lang0001" => ("fun main() { println(6) }", "6"),
                "lang0002" => ("fn main() { print(6); }", "6"),
                "lang0003" => ("func main() { print(6); }", "6"),
                "lang0004" => ("func main() { print(6) }", "6"),
                _ => continue,
            };
            let prog = lang.lower_ssa(src).unwrap_or_else(|e| panic!("{id}: lower failed: {e}"));
            let out = easy_lang_frontends::ssa::Interp::run_program(&prog).unwrap_or_else(|e| panic!("{id}: run failed: {e}"));
            assert_eq!(out.join(","), want, "{id} via wasm plugin");
        }
    }

    fn wasm_plugin_structural_validation() {
        // The shipped reference wasm validates structurally AND executes on the wired wasmi
        // engine (check + lower produce IR that runs on the shared runtime).
        let path = "plugins/calc/example_calc.wasm";
        let bytes = match std::fs::read(path) { Ok(b) => b, Err(_) => return };
        let p = easy_lang_frontends::wasm::WasmPlugin::load(&bytes, "calc", "calc")
            .expect("structural load of a valid wasm plugin");
        assert!(p.exports().iter().any(|n| n == "easy_lower"), "exports easy_lower");
        assert!(p.check("6 * 7").is_ok(), "easy_check accepts");
        let ir = p.lower("6 * 7").expect("wasm plugin lowers via wasmi");
        assert!(ir.contains("print"), "lowered IR: {}", ir);
    }
}

// A real TCP host for Opal scripts (its stdlib networking), used by --opal.
// A real TCP host for Opal scripts (its stdlib networking), used by --opal.
struct TcpHost;
impl easy_lang_frontends::opal::Host for TcpHost {
    fn net_connect(&mut self, port: i64) -> i64 {
        use std::io::Write;
        match std::net::TcpStream::connect(("127.0.0.1", port as u16)) {
            Ok(mut s) => { let _ = s.write_all(b""); /* keep stream in a table */ HOST_CONNS.with(|c| { let mut v = c.borrow_mut(); v.push(Some(s)); (v.len() - 1) as i64 }) }
            Err(_) => -1,
        }
    }
    fn net_send(&mut self, fd: i64, msg: &str) -> i64 {
        use std::io::Write;
        HOST_CONNS.with(|c| {
            let mut v = c.borrow_mut();
            if let Some(Some(s)) = v.get_mut(fd as usize) {
                match s.write_all(msg.as_bytes()).and_then(|_| s.write_all(b"\n")) { Ok(_) => msg.len() as i64, Err(_) => -1 }
            } else { -1 }
        })
    }
    fn net_recv_line(&mut self, fd: i64) -> String {
        use std::io::{BufRead, BufReader};
        HOST_CONNS.with(|c| {
            let v = c.borrow();
            if let Some(Some(s)) = v.get(fd as usize) {
                if let Ok(clone) = s.try_clone() {
                    let mut line = String::new();
                    let _ = BufReader::new(clone).read_line(&mut line);
                    return line.trim_end_matches('\n').to_string();
                }
            }
            String::new()
        })
    }
    fn net_close(&mut self, fd: i64) -> i64 {
        HOST_CONNS.with(|c| { let mut v = c.borrow_mut(); if (fd as usize) < v.len() { v[fd as usize] = None; } 0 })
    }
    fn net_try_recv_line(&mut self, fd: i64) -> Option<String> {
        use std::io::Read;
        HOST_CONNS.with(|c| {
            let v = c.borrow();
            if let Some(Some(s)) = v.get(fd as usize) {
                if let Ok(mut clone) = s.try_clone() {
                    let _ = clone.set_nonblocking(true);
                    let mut buf = [0u8; 1];
                    let mut line = String::new();
                    loop {
                        match clone.read(&mut buf) {
                            Ok(0) => break,             // EOF → return what we have
                            Ok(_) => { if buf[0] == b'\n' { return Some(line); } line.push(buf[0] as char); }
                            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                            Err(_) => break,
                        }
                    }
                    if !line.is_empty() { Some(line) } else { None }
                } else { None }
            } else { None }
        })
    }
}

thread_local! { static HOST_CONNS: std::cell::RefCell<Vec<Option<std::net::TcpStream>>> = std::cell::RefCell::new(Vec::new()); }

/// CLI: --check-version
fn cmd_check_version(argv: &[String]) {        let (file, at) = match (argv.get(1), argv.get(2)) {
            (Some(a), Some(b)) => (a.clone(), b.clone()),
            _ => { eprintln!("usage: easyc --check-version <deprecations> <major.minor> [present,items]"); std::process::exit(2); }
        };
        let src = std::fs::read_to_string(&file).unwrap_or_else(|e| { eprintln!("read: {}", e); std::process::exit(1); });
        let deps = match easy_lang_frontends::version::parse_all(&src) {
            Ok(d) => d, Err(e) => { eprintln!("parse: {}", e); std::process::exit(1); }
        };
        let at = match easy_lang_frontends::version::Version::parse(&at) {
            Ok(v) => v, Err(e) => { eprintln!("version: {}", e); std::process::exit(1); }
        };
        let present: Vec<String> = argv.get(3).map(|s| s.split(',').filter(|x| !x.is_empty()).map(|x| x.to_string()).collect()).unwrap_or_default();
        let problems = easy_lang_frontends::version::check(&deps, at, &present);
        if problems.is_empty() {
            println!("OK: {} deprecation(s) valid at {}.{} (window/window-length/removal)", deps.len(), at.major, at.minor);
        } else {
            for p in &problems { eprintln!("version error: {:?}", p); }
            std::process::exit(1);
        }
}

/// CLI: --json-roundtrip
fn cmd_json_roundtrip(argv: &[String]) {        let (sp, tn) = match (argv.get(1), argv.get(2)) {
            (Some(a), Some(b)) => (a.clone(), b.clone()),
            _ => { eprintln!("usage: easyc --json-roundtrip <schema> <type>"); std::process::exit(2); }
        };
        let src = std::fs::read_to_string(&sp).unwrap_or_else(|e| { eprintln!("read: {}", e); std::process::exit(1); });
        let env = match easy_lang_frontends::schema::parse(&src) { Ok(e) => e, Err(e) => { eprintln!("schema: {}", e); std::process::exit(1); } };
        let ty = easy_lang_frontends::types::Type::Named(tn.clone());
        // Build a sample value of this type from its schema shape, then round-trip.
        let v = match easy_lang_frontends::json::sample_value(&env, &ty) {
            Ok(v) => v, Err(e) => { eprintln!("sample: {:?}", e); std::process::exit(1); }
        };
        let json = match easy_lang_frontends::json::to_string(&env, &ty, &v) { Ok(j) => j, Err(e) => { eprintln!("encode: {:?}", e); std::process::exit(1); } };
        let back = match easy_lang_frontends::json::decode(&env, &ty, &json) { Ok(b) => b, Err(e) => { eprintln!("decode: {:?}", e); std::process::exit(1); } };
        println!("type {}: {}", tn, json);
        if back == v {
            println!("OK: schema-driven JSON round-trip (structure decided once, shared by all languages)");
        } else {
            eprintln!("ERROR: round-trip mismatch"); std::process::exit(1);
        }
}

/// CLI: --surface-layout
fn cmd_surface_layout(argv: &[String]) {        let (kind, file, tn) = match (argv.get(1), argv.get(2), argv.get(3)) {
            (Some(a), Some(b), Some(c)) => (a.clone(), b.clone(), c.clone()),
            _ => { eprintln!("usage: easyc --surface-layout <ddl|proto|schema> <file> <type>"); std::process::exit(2); }
        };
        let src = std::fs::read_to_string(&file).unwrap_or_else(|e| { eprintln!("read: {}", e); std::process::exit(1) });
        let env = match kind.as_str() {
            "ddl" => easy_lang_frontends::ddl::parse(&src),
            "proto" => easy_lang_frontends::proto::parse(&src),
            "schema" => easy_lang_frontends::schema::parse(&src),
            other => { eprintln!("unknown surface: {}", other); std::process::exit(2); }
        }.unwrap_or_else(|e| { eprintln!("parse: {}", e); std::process::exit(1) });
        match easy_lang_frontends::abi::struct_layout(&env, &tn, &mut Vec::new()) {
            Ok(sl) => {
                println!("[{}] struct {}  size={} align={}", kind, tn, sl.layout.size, sl.layout.align);
                for (f, off, t) in &sl.fields { println!("  +{:<3} {}: {}", off, f, easy_lang_frontends::types::type_name(t)); }
            }
            Err(e) => { eprintln!("layout error: {:?}", e); std::process::exit(1); }
        }
}

/// CLI: run a core language by its ident (lang0001/2/3) with imports/target options.
fn cmd_core_lang(argv: &[String]) {        let lang = match argv[0].as_str() { "--ruven" => "lang0002", "--sylth" => "lang0003", _ => "lang0001" };
        let file = match argv.get(1) { Some(f) => f, None => { eprintln!("usage: easyc {} <file> [--import lib] [-o out] [--target linux]", argv[0]); std::process::exit(2); } };
        let src = std::fs::read_to_string(file).unwrap_or_else(|e| { eprintln!("read: {}", e); std::process::exit(1); });
        let mut out: Option<String> = None;
        let mut target = easy_elf::Target::Linux;
        let mut imports: Vec<String> = Vec::new();
        let mut j = 2;
        while j < argv.len() {
            match argv[j].as_str() {
                "-o" => { out = argv.get(j + 1).cloned(); j += 2; }
                "--import" => { imports.push(argv.get(j + 1).cloned().unwrap_or_default()); j += 2; }
                "--target" => { target = if argv.get(j + 1).map(|s| s == "linux").unwrap_or(false) { easy_elf::Target::Linux } else { easy_elf::Target::Easyos }; j += 2; }
                other => { eprintln!("unknown arg: {}", other); std::process::exit(2); }
            }
        }
        let mut app = match lang {
            "lang0002" => easy_lang_frontends::lang0002::lower_ssa(&src),
            "lang0003" => easy_lang_frontends::lang0003::lower_ssa(&src),
            "lang0004" => easy_lang_frontends::lang0004::to_ssa(&src),
            _ => easy_lang_frontends::lang0001::lower_ssa(&src),
        }.unwrap_or_else(|e| { eprintln!("{}: {}", easy_lang_frontends::plugin::display_name(lang), e); std::process::exit(1); });
        for ip in &imports {
            let msrc = std::fs::read_to_string(ip).unwrap_or_else(|e| { eprintln!("import read ({}): {}", ip, e); std::process::exit(1); });
            let mext = std::path::Path::new(ip).extension().and_then(|e| e.to_str()).unwrap_or("");
            let lib = match easy_lang_frontends::plugin::lang_from_ext(mext) {
                Some("lang0004") => easy_lang_frontends::lang0004::to_ssa(&msrc),
                Some("lang0002") => easy_lang_frontends::lang0002::lower_ssa(&msrc),
                Some("lang0003") => easy_lang_frontends::lang0003::lower_ssa(&msrc),
                Some("lang0001") => easy_lang_frontends::lang0001::lower_ssa(&msrc),
                _ => easy_lang_frontends::lang0000_ssa::lower_ssa(&msrc),
            }.unwrap_or_else(|e| { eprintln!("import lower ({}): {}", ip, e); std::process::exit(1); });
            app.link("", lib).unwrap_or_else(|e| { eprintln!("link ({}): {}", ip, e); std::process::exit(1); });
        }
        let elf = easy_lang_frontends::ssa_native::compile_program_elf_for(&app, target).unwrap_or_else(|e| { eprintln!("compile: {}", e); std::process::exit(1); });
        let out = out.unwrap_or_else(|| { let stem = std::path::Path::new(file).file_stem().and_then(|s| s.to_str()).unwrap_or(file); format!("{}.elf", stem) });
        std::fs::write(&out, &elf).unwrap_or_else(|e| { eprintln!("write: {}", e); std::process::exit(1); });
        println!("compiled {} -> {} ({} bytes)", file, out, elf.len());
        std::process::exit(0);}

/// Print the top-level usage/help text.
fn print_help(argv: &[String]) {        eprintln!("easyc — the easy language family compiler/toolchain");
        eprintln!("");
        // The five core languages, shown ONLY by their family name (no legacy ids).
        eprintln!("Core languages (active; first-priority five):");
        for id in easy_lang_frontends::plugin::CORE_LANGUAGES {
            eprintln!("  {:<9} — {} lineage", easy_lang_frontends::plugin::display_name(id), easy_lang_frontends::plugin::prototype(id));
        }
        eprintln!("  (other family languages are frozen/docs-only; legacy probes are off by default)");
        eprintln!("");
        eprintln!("Compile / run (name a language by its magic name):");
        eprintln!("  easyc <file> [--import MOD ...] [-o out.elf] [--target linux|easyos] [--emit-abi-version]");
        eprintln!("  easyc --run <name> <file>   # run a program by its language name (e.g. Kael, Gorn); AOT-first");
        eprintln!("  easyc --ssa <name> <file>   # run via the canonical SSA pipeline");
        eprintln!("  easyc --wasm <name> <file> [-o out.wasm]   # compile to portable WebAssembly");
        eprintln!("  easyc --emit <name> <file> <native|wasm|js|jvm|clr|beam> [-o out]  # any registered target");
        eprintln!("  easyc --target-report <name> <file> [target]  # which targets accept this program, and why not");
        eprintln!("");
        eprintln!("VMs / demos:");
        eprintln!("  easyc --interp-demo | --earthvm-demo | --earthvm-all | --gc-stats");
        eprintln!("");
        eprintln!("Schema / boundary (shared Type IR):");
        eprintln!("  easyc --check-schema <schema> | --layout <schema> <type>");
        eprintln!("  easyc --manifest <schema> | --surface-layout <ddl|proto|schema> <file> <type>");
        eprintln!("  easyc --gen-stubs <schema> <interface> | --gen-handlers <proto> <service>");
        eprintln!("  easyc --check-calls <schema> <iface> <file> | --check-conformance <schema>");
        eprintln!("  easyc --json-roundtrip <schema> <type> | --lib-abi <file> [name] | --abi-check <descriptor> <host-major> | --abi-check-sizes <descriptor> <lib> | --abi-check-ownership <lib>");
        eprintln!("");
        eprintln!("Env: EASYC_GC_STATS=1 prints per-domain GC counters at exit.");
        std::process::exit(if argv.is_empty() { 2 } else { 0 });
}

/// CLI: --net-idl
fn cmd_net_idl(argv: &[String]) {        let file = match argv.get(1) { Some(f) => f, None => { eprintln!("usage: easyc --net-idl <file.proto>"); std::process::exit(2); } };
        let src = std::fs::read_to_string(file).unwrap_or_else(|e| { eprintln!("read: {}", e); std::process::exit(1); });
        match easy_lang_frontends::net_idl::parse(&src) {
            Ok(m) => {
                println!("messages/enums: {} ; services: {}", m.env.names().count(), m.services.len());
                for s in &m.services {
                    println!("service {}", s.name);
                    for meth in &s.methods {
                        println!("  {} [{}] {} -> {}", meth.name, easy_lang_frontends::net_idl::NetService::kind_str(meth.kind), easy_lang_frontends::types::type_name(&meth.req), easy_lang_frontends::types::type_name(&meth.resp));
                    }
                }
            }
            Err(e) => { eprintln!("net: {}", e); std::process::exit(1); }
        }
}

/// CLI: --gen-handlers
fn cmd_gen_handlers(argv: &[String]) {        let (file, svc) = match (argv.get(1), argv.get(2)) {
            (Some(a), Some(b)) => (a.clone(), b.clone()),
            _ => { eprintln!("usage: easyc --gen-handlers <proto> <service> [rust|faleth]"); std::process::exit(2); }
        };
        let lang = argv.get(3).cloned().unwrap_or_else(|| "rust".to_string());
        let src = std::fs::read_to_string(&file).unwrap_or_else(|e| { eprintln!("read: {}", e); std::process::exit(1); });
        let m = match easy_lang_frontends::net_idl::parse(&src) { Ok(m) => m, Err(e) => { eprintln!("net: {}", e); std::process::exit(1); } };
        match m.services.iter().find(|s| s.name == svc) {
            Some(s) => {
                if lang == "client" { print!("{}", easy_lang_frontends::netserver::scaffold_client(s, "rust")); }
                else { print!("{}", easy_lang_frontends::netserver::scaffold(s, &lang)); }
            }
            None => { eprintln!("service `{}` not found", svc); std::process::exit(1); }
        }
}

/// CLI: --abi-check-sizes
fn cmd_abi_check_sizes(argv: &[String]) {        let (dpath, fpath) = match (argv.get(1), argv.get(2)) {
            (Some(a), Some(b)) => (a, b),
            _ => { eprintln!("usage: easyc --abi-check-sizes <descriptor.txt> <lib.fl>"); std::process::exit(2); }
        };
        let desc = std::fs::read_to_string(dpath).unwrap_or_else(|e| { eprintln!("read: {}", e); std::process::exit(1); });
        let src = std::fs::read_to_string(fpath).unwrap_or_else(|e| { eprintln!("read: {}", e); std::process::exit(1); });
        let abi = library_abi_for_file(fpath, &src).unwrap_or_else(|e| { eprintln!("{}", e); std::process::exit(1); });
        let drift = easy_lang_frontends::library::check_size_drift_abi(&desc, &abi);
        if drift.is_empty() {
            println!("OK: descriptor sizes match current layout");
        } else {
            eprintln!("DRIFT: {}", drift.join("; "));
            std::process::exit(5);
        }
}

/// CLI: --gorn-jit
fn cmd_gorn_jit(argv: &[String]) {        let file = match argv.get(1) { Some(f) => f, None => { eprintln!("usage: easyc --gorn-jit <file.bas>"); std::process::exit(2); } };
        let src = std::fs::read_to_string(&file).unwrap_or_else(|e| { eprintln!("read: {}", e); std::process::exit(1); });
        // Unified SSA pipeline: Basalt lowers straight to SSA (go-like text -> lang0005).
        let ssa = match easy_lang_frontends::lang0004::to_ssa(&src) {
            Ok(p) => p,
            Err(e) => { eprintln!("compile error: {}", e); std::process::exit(1); }
        };
        if let Ok(lines) = easy_lang_frontends::ssa::Interp::run_program(&ssa) {
            eprintln!("[aot] (ssa)");
            for line in lines { println!("{}", line); }
            std::process::exit(0);
        }
        eprintln!("--gorn-jit: program is outside the SSA subset");
        std::process::exit(1);}

/// CLI: --earthvm-all
fn cmd_earthvm_all(argv: &[String]) {        let mut g = easy_lang_frontends::earthvm::default_earthvm(5_000_000);
        let doms = g.submit_domains(&[
            ("lang0004", "go", "print(6 * 7)"),
            ("lang0005", "kt", "println((1 + 2) * (3 + 4))"),
            ("lang0005", "dart", "write(2 + 3)"),
        ]).unwrap();
        let od = g.submit_opal("py", "let xs = [1, 2, 3]\nxs[0] = 10\nprint(len(xs) + xs[0])").unwrap();
        println!("EarthVm: one runtime, {} domains across {} languages", g.rt.count(),
            g.languages().len() + 1);
        println!("  lang0004 6*7     = {:?}", g.output(doms[0]));
        println!("  kotlin  (1+2)*(3+4) = {:?}", g.output(doms[1]));
        println!("  dart    2+3      = {:?}", g.output(doms[2]));
        println!("  opal    len+[0]  = {:?} (live objs={})", g.output(od), g.live_objects(od));
}

/// CLI: --plugin-new
fn cmd_plugin_new(argv: &[String]) {        let name = match argv.get(1) { Some(n) => n.clone(), None => { eprintln!("usage: easyc --plugin-new <name>"); std::process::exit(2); } };
        let dir = format!("plugins/{}", name);
        if let Err(e) = std::fs::create_dir_all(&dir) { eprintln!("mkdir: {}", e); std::process::exit(1); }
        let toml = format!("name = {n}\next = {n}\nversion = \"0.1.0\"\nabi = 1\ngc = mark-sweep\nkind = shared-ir\nentry = {n}.wasm\n", n = name);
        let src = format!("//! {n} language plugin (generated by `easyc --plugin-new`).\n#![cfg_attr(target_arch = \"wasm32\", no_std)]\nuse easy_lang_sdk::{{easy_lang_plugin, Plugin}};\n\nstruct L;\nimpl Plugin for L {{\n    fn check(&self, src: &str) -> Result<(), &'static str> {{\n        if src.trim().is_empty() {{ Err(\"empty program\") }} else {{ Ok(()) }}\n    }}\n    fn lower(&self, _src: &str) -> Result<&'static str, &'static str> {{\n        // TODO: translate {n} source into shared mini-IR text\n        Ok(\"func main() {{ print(42) }}\")\n    }}\n}}\neasy_lang_plugin!(L);\n", n = name);
        std::fs::write(format!("{}/plugin.toml", dir), toml).unwrap();
        std::fs::write(format!("{}/lib.rs", dir), src).unwrap();
        let cargo = format!("[package]\nname = \"easy-lang-{n}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[lib]\ncrate-type = [\"cdylib\"]\npath = \"lib.rs\"\n\n[dependencies]\neasy-lang-sdk = {{ path = \"../../sdk/easy-lang-sdk\" }}\n\n[profile.release]\npanic = \"abort\"\nopt-level = \"s\"\nlto = true\n", n = name);
        std::fs::write(format!("{}/Cargo.toml", dir), cargo).unwrap();
        println!("scaffolded plugin `{}` at {}/", name, dir);
        println!("  build: cd {} && rustup target add wasm32-unknown-unknown && cargo build --release --target wasm32-unknown-unknown", dir);
        println!("  then copy target/wasm32-unknown-unknown/release/easy_lang_{}.wasm to {}/{}.wasm", name, dir, name);
        std::process::exit(0);}

/// CLI: --interp-demo
fn cmd_interp_demo(argv: &[String]) {        // Three frontends on the SSA multi-domain scheduler (one Nodule), messaging + GC.
        let mut g = easy_lang_frontends::earthvm::default_earthvm(1_000_000);
        let doms = g.submit_domains(&[
            ("lang0005", "lang0005", "recv got\nprint(got + 1)"),
            ("lang0005", "lang0005", "send 41 to 0\nprintln(100 + 21)"),
            ("lang0005", "lang0005", "write(6 * 7)"),
        ]).unwrap();
        for d in doms {
            let name = g.rt.domains.get(d).map(|x| x.name.clone()).unwrap_or_default();
            for line in g.output(d) { println!("{}: {}", name, line); }
        }
}
