#!/usr/bin/env bash
# What the Verus on PATH prints for each fault of tests/fixtures/verdicts/faults.toml, as text and as cargo's JSON:
#   VERUS_FIXTURE_VSTD='"=0.0.0-..."' ci/record_verus_output.sh OUT
# OUT/FAULT.txt and OUT/FAULT.json; the last line of each is the exit status. The paths of this machine are taken out.
# tests/recorded/RELEASE/ holds such folders, which the unit tests read.
set -euo pipefail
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
# Without the paths, the times, what cargo says of the crates below this one, and the parts of Verus's object whose order or
# numbers are others each time.
clean() {
  sed -e "s|$work|/work|g" -e "s|${CARGO_HOME:-$HOME/.cargo}|/cargo|g" -e "s|$HOME|/home|g" -e 's/ in [0-9.]*s$/ in 0s/' \
    -e 's/ ([0-9]*) panicked at / panicked at /' -e '/^  "func-details": {/,/^  },\?$/d' -e '/^  "times-ms": {/,/^  },\?$/d' |
    grep -vE '"reason":"(compiler-artifact|build-script-executed)"|^ +(Compiling|Checking|Updating|Locking|Adding|Downloading|Downloaded) '
}
one() {  # FILE ARG..
  local file=$1 code=0; shift
  touch src/lib.rs
  cargo verus focus "$@" > "$work/said" 2>&1 || code=$?
  { clean < "$work/said"; echo "exit $code"; } > "$out/$file"
  echo "$file: exit $code"
}
both() {  # NAME ARG..: the plant stands in the tree
  local name=$1; shift
  one "$name.txt" "$@"
  one "$name.json" --message-format=json "$@"
}
fresh
cargo verus focus  # it has to verify, or nothing below says anything
both clean
faults=$(python3 -c 'import sys, tomllib; print(*(f["name"] for f in tomllib.load(open(sys.argv[1], "rb"))["fault"]))' faults.toml)
for name in $faults; do
  fresh
  python3 - "$name" <<'P'
import sys, tomllib
fault = next(f for f in tomllib.load(open("faults.toml", "rb"))["fault"] if f["name"] == sys.argv[1])
text = open(fault["file"]).read()
assert text.count(fault["replace"]) == 1, fault
open(fault["file"], "w").write(text.replace(fault["replace"], fault["with"]))
P
  both "$name"
done
# A solver that dies: Verus panics.
fresh
printf '#!/bin/sh\nexit 3\n' > "$work/z3" && chmod +x "$work/z3"
VERUS_Z3_PATH=$work/z3 both solver-dies
# --output-json puts the counts into an object, in place of the results line.
fresh
sed -i 's/else { 7 }/else { 10 }/' src/cases.rs
both output-json -- --output-json
