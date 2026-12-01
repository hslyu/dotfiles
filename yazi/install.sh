#!/usr/bin/env bash
set -euo pipefail

root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
revision=aa526434f00bb44e2e902d9a4ac5f810da1018b9
bin="${CARGO_HOME:-$HOME/.cargo}/bin"
export PATH="$bin:$PATH"

source_dir=$(mktemp -d)
trap 'rm -rf -- "$source_dir"' EXIT

git -C "$source_dir" init -q
git -C "$source_dir" fetch -q --depth=1 https://github.com/sxyazi/yazi.git "$revision"
git -C "$source_dir" checkout -q --detach FETCH_HEAD
git -C "$source_dir" apply "$root/pdf-preview.patch"

cd "$source_dir"
CARGO_TARGET_DIR="$source_dir/target" cargo build --locked --release --bin yazi

mkdir -p "$bin"
staged=$(mktemp "$bin/.yazi.XXXXXX")
trap 'rm -rf -- "$source_dir"; rm -f -- "$staged"' EXIT
install -m 755 target/release/yazi "$staged"
mv -f -- "$staged" "$bin/yazi"
