#!/usr/bin/env bash
# Builds tw-ffi as one isolated static archive per target, for a Rust host that links it next to its own std and next
# to other Rust archives (Guardians links Thalweg and Estran side by side). tools/isoler makes the std the archive
# embeds private: only the C surface (tw_*) stays visible.
#
#   tools/ffi-release.sh                                  all targets, in target/ffi-release
#   TARGETS=wasm32-unknown-unknown tools/ffi-release.sh   one target
#
# Output: <target>/libtw_ffi.a (tw_ffi.lib on Windows), include/tw_thalweg.h, LICENSE, VERSIONS (version, commit,
# rustc, sha256 of every archive). The build is reproducible: same commit and same rustc, same bytes.
#
# OUT is replaced whole, and only once every target is built: a failed build leaves the previous release in place. An OUT
# that holds anything but a previous release (no VERSIONS of ours in it) is refused, never erased.
set -euo pipefail
cd "$(dirname "$0")/.."

TARGETS=${TARGETS:-"x86_64-unknown-linux-gnu wasm32-unknown-unknown x86_64-apple-darwin aarch64-apple-darwin x86_64-pc-windows-msvc"}
TARGET_DIR=${CARGO_TARGET_DIR:-$PWD/target}
OUT=${OUT:-$TARGET_DIR/ffi-release}
OUT=${OUT%/}

if [[ -e $OUT ]] && ! { [[ -d $OUT ]] && [[ -z $(ls -A "$OUT") ]]; } && ! grep -qs '^# tw-ffi ' "$OUT/VERSIONS"; then
    echo "ffi-release: $OUT exists and is not a previous release (no VERSIONS): nothing touched" >&2
    exit 1
fi

cargo build -q --release -p isoler
isoler=$TARGET_DIR/release/isoler

# the paths of this machine leave the archives (std sources, registry, checkout, target dir), so that any machine with
# the same commit and the same rustc gives the same bytes; the last matching prefix wins, the target dir comes last
remap="--remap-path-prefix=$(rustc --print sysroot)=/rustc-sysroot"
remap+=" --remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=/cargo"
remap+=" --remap-path-prefix=$PWD=/thalweg --remap-path-prefix=$TARGET_DIR=/target"

mkdir -p "$(dirname "$OUT")"
stage=$(mktemp -d "$(dirname "$OUT")/.ffi-release.XXXXXX")
trap 'rm -rf "$stage"' EXIT
new=$stage/new
mkdir -p "$new/include"
for target in $TARGETS; do
    opt=3
    [[ $target == wasm32-* ]] && opt='"z"'
    name=libtw_ffi.a
    [[ $target == *-windows-msvc ]] && name=tw_ffi.lib
    echo "== tw_ffi for $target"
    # fat LTO, one codegen unit, panic=abort: a single object carries the code, std included, and isoler has a single
    # object to rewrite
    RUSTFLAGS=$remap cargo rustc -q --release -p tw-ffi --target "$target" --crate-type staticlib \
        --config 'profile.release.lto="fat"' \
        --config 'profile.release.codegen-units=1' \
        --config 'profile.release.panic="abort"' \
        --config 'profile.release.debug=false' \
        --config "profile.release.opt-level=$opt"
    mkdir -p "$new/$target"
    "$isoler" "$TARGET_DIR/$target/release/$name" "$new/$target/$name" --tag Tw --garde tw_
done

cp crates/tw-ffi/include/tw_thalweg.h "$new/include/"
cp LICENSE "$new/LICENSE"
{
    echo "# tw-ffi $(cargo pkgid -p tw-ffi | sed 's/.*[@#]//'), thalweg $(git rev-parse --short=7 HEAD), $(rustc --version)"
    (cd "$new" && find . \( -name '*.a' -o -name '*.lib' \) | sort | xargs sha256sum)
} >"$new/VERSIONS"

# the previous release goes away with the stage, once the new one is in its place
[[ -e $OUT ]] && mv "$OUT" "$stage/old"
mv "$new" "$OUT"
cat "$OUT/VERSIONS"
