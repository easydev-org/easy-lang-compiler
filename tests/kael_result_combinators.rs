// Kael: `Result` combinators + `?` propagation, adversarial correctness.
//
// The guarantee is real error-channel semantics, not just happy-path success:
//   * `?` propagates the ORIGINAL error payload to the enclosing function (not a re-wrap/loss);
//   * `.map` runs its lambda ONLY on Ok, and on Err passes the SAME Err through untouched;
//   * `.andThen` short-circuits: once a step yields Err, later steps don't run and the payload is
//     preserved; `.getOrElse`/`.okOr` distinguish Ok from Err;
//   * evaluation order of `?` in a binary expression is left-to-right and an Err short-circuits;
//   * `?` inside a lambda body is a SOUNDNESS hazard — a lambda is lifted to its own function with a
//     plain (non-Result) return, so `?` there cannot propagate. It is rejected at type-check time
//     (previously it silently dropped the error and the enclosing fn returned Ok). `try`/`catch`
//     is the sound in-lambda alternative.
use easy_lang_frontends::lang0001;

fn run(src: &str) -> Vec<String> { lang0001::run(src).expect("run") }
fn rejected(src: &str) -> bool { lang0001::check(src).is_err() }

#[test]
fn question_mark_propagates_original_error_payload() {
    // g calls f()? — when f is Err("boom"), g must return exactly Err("boom"), observed via map to
    // str + try/catch (both sides str so try/catch types line up).
    let src = "fun f() -> Result<i64, str> { return Err(\"boom\") }\n\
               fun g() -> Result<i64, str> { val v = f()?\nreturn Ok(1) }\n\
               fun main() { val r = g().map { x -> \"ok\" }\nprint(try { r } catch e { e }) }";
    assert_eq!(run(src), vec!["boom"]);
}

#[test]
fn question_mark_ok_path_returns_computed_value() {
    let src = "fun f(x: i64) -> Result<i64, str> { if x < 0 { return Err(\"neg\") }\nreturn Ok(x) }\n\
               fun g(x: i64) -> Result<i64, str> { val v = f(x)?\nreturn Ok(v + 1) }\n\
               fun main() { print(g(41).okOr(-1)) }";
    assert_eq!(run(src), vec!["42"]);
}

#[test]
fn map_on_err_skips_lambda_and_preserves_payload() {
    // map over Err must NOT run the lambda and must keep the original error "orig".
    let src = "fun main() { val r: Result<i64, str> = Err(\"orig\")\n\
               print(try { r.map { x -> \"val\" } } catch e { e }) }";
    assert_eq!(run(src), vec!["orig"]);
}

#[test]
fn and_then_on_err_skips_lambda_and_preserves_payload() {
    let src = "fun main() { val r: Result<i64, str> = Err(\"orig\")\n\
               print(try { r.andThen { x -> Ok(x + 1) }.map { x -> \"val\" } } catch e { e }) }";
    assert_eq!(run(src), vec!["orig"]);
}

#[test]
fn chained_and_then_preserves_the_failing_step_payload() {
    // Ok(1) -> +1 (2) -> Err("step2"); the chain's error is "step2".
    let src = "fun main() { print(try { Ok(1).map { x -> x + 1 }.andThen { x -> Err(\"step2\") }.map { x -> \"ok\" } } catch e { e }) }";
    assert_eq!(run(src), vec!["step2"]);
}

#[test]
fn and_then_short_circuits_after_first_error() {
    // The first step > 100 fails; later steps must not turn it back into Ok.
    let src = "fun h(x: i64) -> Result<i64, str> { if x > 100 { return Err(\"big\") }\nreturn Ok(x) }\n\
               fun main() { print(Ok(5).andThen { x -> h(x) }.andThen { x -> h(x + 200) }.andThen { x -> h(x) }.isOk()) }";
    assert_eq!(run(src), vec!["false"]);
}

#[test]
fn get_or_else_distinguishes_ok_and_err() {
    let src = "fun main() { print(Ok(9).getOrElse(0))\nprint(Err(\"x\").getOrElse(42)) }";
    assert_eq!(run(src), vec!["9", "42"]);
}

#[test]
fn question_mark_in_binary_expression_short_circuits_on_err() {
    // f(b)? on either side: an Err makes the whole function Err; the Ok path computes normally.
    let left = "fun f(b: i64) -> Result<i64, str> { if b < 0 { return Err(\"neg\") }\nreturn Ok(b) }\n\
                fun g(b: i64) -> Result<i64, str> { return Ok(f(b)? + 100) }\n\
                fun main() { print(g(-5).isErr())\nprint(g(5).okOr(-1)) }";
    assert_eq!(run(left), vec!["true", "105"]);
    let right = "fun f(b: i64) -> Result<i64, str> { if b < 0 { return Err(\"neg\") }\nreturn Ok(b) }\n\
                 fun g(b: i64) -> Result<i64, str> { return Ok(100 + f(b)?) }\n\
                 fun main() { print(g(-5).isErr())\nprint(g(5).okOr(-1)) }";
    assert_eq!(run(right), vec!["true", "105"]);
}

#[test]
fn question_mark_inside_lambda_is_rejected_not_silently_wrong() {
    // Regression: `?` in a `map` lambda used to type-check (enclosing fn returns Result) but lower
    // so the Err returned from the LIFTED lambda, leaving the enclosing fn Ok. Now rejected.
    let src = "fun f(x: i64) -> Result<i64, str> { return Ok(x) }\n\
               fun g(x: i64) -> Result<i64, str> { return Ok(100).map { u -> u + f(x)? } }\n\
               fun main() { print(1) }";
    assert!(rejected(src), "`?` inside a lambda body must be rejected");
}

#[test]
fn try_catch_is_the_sound_in_lambda_alternative() {
    // The documented workaround for the rejected case: handle the error locally with try/catch.
    let src = "fun f(x: i64) -> Result<i64, str> { if x < 0 { return Err(\"neg\") }\nreturn Ok(x) }\n\
               fun main() { print(Ok(100).map { u -> try { f(u - 200) } catch e { 0 } }.okOr(-1)) }";
    // u = 100 -> f(-100) is Err -> catch -> 0; Ok(0).okOr(-1) -> 0
    assert_eq!(run(src), vec!["0"]);
}

#[test]
fn question_mark_at_function_top_level_still_allowed() {
    // The rejection is scoped to lambda bodies only; the ordinary propagation form still works.
    let src = "fun f(x: i64) -> Result<i64, str> { return Ok(x) }\n\
               fun g(x: i64) -> Result<i64, str> { val v = f(x)?\nreturn Ok(v * 2) }\n\
               fun main() { print(g(21).okOr(-1)) }";
    assert_eq!(run(src), vec!["42"]);
}

// ---- Result on the native AOT backend (must MATCH the interpreter, not silently emit 0) ----
//
// Before this fix, Kael Result programs compiled and ran but printed 0 for everything: the native
// backend had no Result<->builtin lowering and fell through to "emit 0". These pin that native
// produces the same answers as the interpreter.
fn native_out(src: &str) -> String {
    use easy_lang_frontends::ssa_native;
    use std::sync::atomic::{AtomicUsize, Ordering};
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0001::lower_ssa(src).expect("kael lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/kael_native_result_{}_{}.elf_", n, uniq_tmp());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).trim().replace('\n', ",")
}

#[test]
fn native_question_mark_ok_and_err_match_interpreter() {
    let ok = "fun f(x: i64) -> Result<i64, str> { return Ok(x) }\n\
              fun g(x: i64) -> Result<i64, str> { val v = f(x)?\nreturn Ok(v + 1) }\n\
              fun main() { print(g(41).okOr(-1)) }";
    assert_eq!(native_out(ok), "42");
    let err = "fun f(x: i64) -> Result<i64, str> { if x < 0 { return Err(\"neg\") }\nreturn Ok(x) }\n\
               fun g(x: i64) -> Result<i64, str> { val v = f(x)?\nreturn Ok(v + 1) }\n\
               fun main() { print(g(-5).okOr(-1)) }";
    assert_eq!(native_out(err), "-1");
}

#[test]
fn native_combinators_match_interpreter() {
    let src = "fun main() { print(Ok(10).map { x -> x * 2 }.andThen { x -> Ok(x + 1) }.getOrElse(-1)) }";
    assert_eq!(native_out(src), "21");
}

#[test]
fn native_is_ok_and_is_err_match_interpreter() {
    let src = "fun main() { print(Ok(5).isOk())\nprint(Err(\"e\").isErr()) }";
    assert_eq!(native_out(src), "1,1");
}

#[test]
fn result_with_nullable_ok_accepts_nonnull_and_null() {
    // `Result<i64?, str>` is covariant: a non-null `Ok(5)` widens to the nullable Ok type, and
    // `Ok(null)` is the nullable value. (Previously `Ok(5)` was wrongly rejected: assignable had
    // no Result-vs-Result arm, so inner nullability was not considered.)
    assert_eq!(run("fun main() { val r: Result<i64?, str> = Ok(5)\nprint(try { r } catch e { -1 }) }"), vec!["5"]);
    assert_eq!(run("fun main() { val r: Result<i64?, str> = Ok(null)\nprint(try { r } catch e { -1 }) }"), vec![""]);
}

#[test]
fn result_with_nullable_ok_still_rejects_wrong_inner_type() {
    // Covariance must not accept an incompatible inner type.
    assert!(rejected("fun main() { val r: Result<i64?, str> = Ok(\"x\")\nprint(1) }"));
}


#[allow(dead_code)]
fn uniq_tmp() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    ((std::process::id() as u64) << 24) ^ N.fetch_add(1, Ordering::Relaxed)
}
