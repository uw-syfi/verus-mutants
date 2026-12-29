#!/usr/bin/env bash
# What the Verus on PATH prints for each fault of tests/fixtures/verdicts, as text and as cargo's JSON:
#   VERUS_FIXTURE_VSTD='"=0.0.0-..."' ci/record_verus_output.sh OUT
# OUT/CASE.txt and OUT/CASE.json; the last line of each is the exit status. The paths of this machine are taken out.
# tests/recorded/RELEASE/ holds such folders, which the unit tests read.
set -uo pipefail
here=$(cd "$(dirname "$0")/.." && pwd)
mkdir -p "$1" && out=$(cd "$1" && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
export CARGO_TARGET_DIR=$work/target CARGO_TERM_COLOR=never
fresh() {
  rm -rf "$work/verdicts"
  cp -r "$here/tests/fixtures/verdicts" "$work/verdicts"
  cd "$work/verdicts" && sed -i "s|^vstd = .*|vstd = $VERUS_FIXTURE_VSTD|" Cargo.toml
}
clean() { sed -e "s|$work|/work|g" -e "s|${CARGO_HOME:-$HOME/.cargo}|/cargo|g" -e "s|$HOME|/home|g" | grep -v '"reason":"\(compiler-artifact\|build-script-executed\)"' | sed 's/ in [0-9.]*s$/ in 0s/'; }
run() {  # NAME ARG..: the plant stands in the tree
  local name=$1; shift
  cargo verus focus "$@" > "$work/said" 2>&1; local code=$?
  { clean < "$work/said"; echo "exit $code"; } > "$out/$name.txt"
  touch src/lib.rs
  cargo verus focus --message-format=json "$@" > "$work/said" 2>&1; code=$?
  { clean < "$work/said"; echo "exit $code"; } > "$out/$name.json"
  echo "$name: exit $code"
}
fault() {  # NAME FILE FROM TO
  fresh
  python3 - "$2" "$3" "$4" <<'P' || exit 1
import sys
file, old, new = sys.argv[1:]
text = open(file).read()
assert text.count(old) == 1, f"{old!r} stands {text.count(old)} times in {file}"
open(file, "w").write(text.replace(old, new))
P
  run "$1"
}
C=src/cases.rs
fresh; run clean || exit 1
fault postcondition $C 'else { 7 }' 'else { 10 }'
fault precondition $C 'needs_small(9)' 'needs_small(10)'
fault assertion $C 'assert(x > 2)' 'assert(x > 4)'
fault invariant $C 'i = i + 1;' 'if i == 9 { i = 11; } else { i = i + 1; }'
fault loop-decreases $C 'i = i + 1;' 'if i == 255 { i = i + 1; }'
fault overflow $C 'requires x < 255,' 'requires x <= 255,'
fault division $C 'requires y > 0,' 'requires y >= 0,'
fault termination $C 'count((n - 1) as nat)' 'count(n)'
fault compute $C 'assert(1 + 1 == 2)' 'assert(1 + 1 == 3)'
fault bits $C 'assert(x & 0 == 0)' 'assert(x & 1 == 0)'
HARD='pub proof fn limit(a: int, b: int, c: int, d: int) {
    assert(true);'
fault limit $C "$HARD" '#[verifier::rlimit(1)]
pub proof fn limit(a: int, b: int, c: int, d: int) {
    assert((a + b + c + d) * (a + b + c + d) * (a * b - c * d) * (a - b) == (a * a * b - a * c * d - a * b * b + b * c * d) * (a + b + c + d) * (d + c + b + a)) by (nonlinear_arith);'
fault limit-and-postcondition $C "$HARD" '#[verifier::rlimit(1)]
pub proof fn limit(a: int, b: int, c: int, d: int)
    ensures false,
{
    assert((a + b + c + d) * (a + b + c + d) * (a * b - c * d) * (a - b) == (a * a * b - a * c * d - a * b * b + b * c * d) * (a + b + c + d) * (d + c + b + a)) by (nonlinear_arith);'
fault custom $C 'requires x < 10,' 'requires #[verifier::custom_err("the word of this project")] (x < 9),'
fault type-error $C 'x / y' 'x / true'
fault mode-error $C 'needs_small(9);' 'let g = crate::double(3); needs_small(9);'
fault verus-error $C '    decreases n,
' ''
fault elsewhere src/other.rs '    x
' '    7
'
# A solver that dies: Verus panics.
fresh
printf '#!/bin/sh\nexit 3\n' > "$work/z3" && chmod +x "$work/z3"
VERUS_Z3_PATH=$work/z3 run solver-dies
# --output-json puts the counts into an object, in place of the results line.
fresh
sed -i 's/else { 7 }/else { 10 }/' $C
run output-json -- --output-json
