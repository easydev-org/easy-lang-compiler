// Basalt Result error facade (over std/result.fl)
//   easyc --gorn examples/gorn_result.bas --import std/result.fl \
//         --import std/gorn_result.fl --target linux
func main() -> i64 {
  let ok = 0
  let r = gorn_result.bres_ok(42)
  if gorn_result.bres_is_ok(r) == 1 { ok = ok + 1 }
  if gorn_result.bres_unwrap(r) == 42 { ok = ok + 2 }
  let e = gorn_result.bres_err(5)
  if gorn_result.bres_is_err(e) == 1 { ok = ok + 4 }
  if gorn_result.bres_unwrap_or(e, 99) == 99 { ok = ok + 8 }
  if gorn_result.bres_unwrap_err(e) == 5 { ok = ok + 16 }
  return ok
}
