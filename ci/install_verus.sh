#!/usr/bin/env bash
# Install one published Verus release for x86 Linux: install_verus.sh RELEASE SHA256 DIR. DIR/verus-x86-linux then holds it.
set -euo pipefail
release=$1 sum=$2 dir=$3
mkdir -p "$dir"
curl --proto '=https' --tlsv1.2 --fail --location --silent --show-error --retry 3 --output "$dir/verus.zip" \
  "https://github.com/verus-lang/verus/releases/download/release/$release/verus-$release-x86-linux.zip"
echo "$sum  $dir/verus.zip" | sha256sum --check --strict
unzip -q "$dir/verus.zip" -d "$dir"
rm "$dir/verus.zip"
"$dir/verus-x86-linux/verus" --version | tee "$dir/version"
grep -qF "$release" "$dir/version"
