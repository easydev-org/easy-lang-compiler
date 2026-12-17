#!/usr/bin/env bash
# Selective / batched test runner for easy-compiler.
#
#   scripts/run-tests.sh                 # all integration tests in batches (default 25 files/batch)
#   scripts/run-tests.sh mir             # only test files whose name contains "mir"
#   scripts/run-tests.sh mir_ jamo       # multiple filters (OR)
#   scripts/run-tests.sh --failed        # re-run only test binaries that failed last time
#   scripts/run-tests.sh --lib           # workspace unit/lib tests only
#   BATCH=10 scripts/run-tests.sh        # batch size override
#
# Each test file is its own cargo test binary; linking 410 of them is what makes a full run slow.
# Running only the files you touched, or batching, avoids re-linking everything.
set -uo pipefail
cd "$(dirname "$0")/.."
export PATH=/root/.cargo/bin:$PATH

STATE=/tmp/easy-test-failed.txt
mode=all
filters=()
for a in "$@"; do
  case "$a" in
    --failed) mode=failed ;;
    --lib) mode=lib ;;
    --all) mode=all ;;
    *) filters+=("$a") ;;
  esac
done

if [ "$mode" = lib ]; then
  cargo test --offline --workspace --lib -- --test-threads=1 "${filters[@]:-}" 2>&1 | tail -40
  exit ${PIPESTATUS[0]}
fi

# Collect test targets
mapfile -t all_tests < <(ls tests/*.rs | xargs -n1 basename | sed 's/\.rs$//' | sort)
targets=()
if [ "$mode" = failed ] && [ -f "$STATE" ]; then
  while IFS= read -r t; do
    [ -n "$t" ] && targets+=("$t")
  done < "$STATE"
elif [ "${#filters[@]}" -gt 0 ]; then
  for t in "${all_tests[@]}"; do
    for f in "${filters[@]}"; do
      case "$t" in *"$f"*) targets+=("$t"); break ;; esac
    done
  done
else
  targets=("${all_tests[@]}")
fi

if [ "${#targets[@]}" -eq 0 ]; then
  echo "no test targets matched" >&2
  exit 0
fi

BATCH=${BATCH:-25}
failed=()
total=${#targets[@]}
for ((i=0; i<total; i+=BATCH)); do
  chunk=("${targets[@]:i:BATCH}")
  args=()
  for t in "${chunk[@]}"; do args+=(--test "$t"); done
  echo "== batch $((i/BATCH+1)): ${chunk[0]} .. ${chunk[${#chunk[@]}-1]} (${#chunk[@]} files)"
  out=$(cargo test --offline --no-fail-fast "${args[@]}" -- --test-threads=1 2>&1)
  rc=$?
  echo "$out" | grep -aE "^test result:" | awk '{p+=$4; f+=$6} END {printf "   %d passed, %d failed\n", p, f}'
  if [ $rc -ne 0 ]; then
    echo "$out" | grep -aE "^test .* \.\.\. FAILED" | awk '{print $2}' | while read -r t; do
      echo "   FAIL $t"; failed+=("$t")
    done
    # map failed test fn -> test binary via the same grouping is expensive; record the batch files
  fi
done

if [ "${#failed[@]}" -gt 0 ]; then
  printf '%s\n' "${targets[@]}" > "$STATE"
  echo "FAILED (${#failed[@]}): ${failed[*]}"
  echo "re-run with: scripts/run-tests.sh --failed"
  exit 1
else
  rm -f "$STATE"
  echo "ALL PASSED (${total} test binaries)"
fi
