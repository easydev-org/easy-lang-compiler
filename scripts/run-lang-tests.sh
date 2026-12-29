#!/usr/bin/env bash
# Run only one language's regression tests (instead of the 7-language full matrix).
#
#   scripts/run-lang-tests.sh komo            # all demo_syntax_diff tests for komo (prefix + shared)
#   scripts/run-lang-tests.sh damo --list     # list matching test names, don't run
#   scripts/run-lang-tests.sh komo --fast     # only tests whose name contains komo (cargo substring filter)
#   scripts/run-lang-tests.sh komo --full     # komo + the cross-backend matrix + subset spec
#   scripts/run-lang-tests.sh komo test_a test_b   # run explicit test names only
#
# Shared tests (multi-language tests whose names don't start with <lang>_) are read from
# specs/demo_language_subset.json -> languages.<lang>.differential_tests.
set -uo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"
export LD_PRELOAD="${LD_PRELOAD:-$HOME/tmp/tools/tmpshim.so}"
export MONO_CFG_DIR="${MONO_CFG_DIR:-$HOME/tmp/mono-deb/x/etc}"
export PATH="$HOME/tmp/jdk17/bin:$HOME/tmp/dart-sdk/bin:$HOME/tmp/kotlinc/bin:$PATH"
export JAVA_HOME="${JAVA_HOME:-$HOME/tmp/jdk17}"

lang="${1:-}"; shift || true
if [ -z "$lang" ]; then echo "usage: $0 <lang> [--list|--fast|--full|test names...]" >&2; exit 2; fi

mode=run; names=()
for a in "$@"; do case "$a" in --list) mode=list;; --fast) mode=fast;; --full) mode=full;; *) names+=("$a");; esac; done

if [ "${#names[@]}" -gt 0 ]; then
  printf '%s\n' "${names[@]}"
else
  # prefix tests + shared tests listed in the spec
  cargo test --offline --test demo_syntax_diff -- --list 2>/dev/null | sed 's/: test$//' | grep -E "^${lang}_" || true
  python3 - "$lang" <<'PY'
import json,sys
lang=sys.argv[1]
d=json.load(open('specs/demo_language_subset.json'))
for t in d['languages'][lang].get('differential_tests',[]):
    n=t.split('::')[-1]
    if not n.startswith(lang+'_'):
        print(n)
PY
fi > "${TMPDIR:-/tmp}/run_lang_names.$$" 2>/dev/null || true

if [ "$mode" = list ]; then sort -u "${TMPDIR:-/tmp}/run_lang_names.$$"; rm -f "${TMPDIR:-/tmp}/run_lang_names.$$"; exit 0; fi

if [ "$mode" = fast ]; then
  cargo test --offline --test demo_syntax_diff "$lang" -- --test-threads=1 2>&1 | tail -15
  exit ${PIPESTATUS[0]}
fi

mapfile -t tests < <(sort -u "${TMPDIR:-/tmp}/run_lang_names.$$"); rm -f "${TMPDIR:-/tmp}/run_lang_names.$$"
if [ "${#tests[@]}" -eq 0 ]; then echo "no tests matched for language '$lang'" >&2; exit 1; fi
echo "running ${#tests[@]} demo_syntax_diff tests for $lang (--test-threads=1)"
cargo test --offline --test demo_syntax_diff -- --test-threads=1 "${tests[@]}" 2>&1 | tail -25
rc=${PIPESTATUS[0]}

if [ "$mode" = full ]; then
  echo "== demo_subset_spec"; cargo test --offline --test demo_subset_spec -- --test-threads=1 2>&1 | tail -6
  echo "== demo_backend_matrix7 (all 7 languages; matrix is cross-language)"; cargo test --offline --test demo_backend_matrix7 -- --test-threads=1 2>&1 | tail -6
fi
exit $rc
