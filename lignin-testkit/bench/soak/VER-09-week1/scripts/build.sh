#!/usr/bin/env bash
# VER-09: builds lignin-soak and lignin in release from the archive in
# /root/src.tgz, in an empty directory, and records what was built.
# usage: build.sh TAG ; writes /root/out/build-TAG/summary.txt
set -u
tag=$1
export HOME=/root
. /root/.cargo/env
export RUSTUP_TOOLCHAIN=1.99.1 CARGO_BUILD_JOBS=4
out=/root/out/build-$tag
src=/root/w/$tag
rm -rf "$src"; mkdir -p "$out" "$src"
tar -xzf /root/src-$tag.tgz -C "$src"
cd "$src" || exit 1
{
    date -u
    rustc --version
    cat COMMIT.txt
} >"$out/summary.txt"
t0=$(date +%s)
cargo build --release -p lignin-testkit --bin lignin-soak -p lignin-tools --bin lignin \
    >"$out/build.log" 2>&1
rc=$?
echo "BUILD rc=$rc in $(($(date +%s) - t0)) s" >>"$out/summary.txt"
if [ "$rc" -eq 0 ]; then
    mkdir -p /root/bin-$tag
    cp target/release/lignin-soak target/release/lignin /root/bin-$tag/
    sha256sum /root/bin-$tag/* >>"$out/summary.txt"
    for lib in lignin_format lignin_io lignin_store lignin_tree lignindb lignin_testkit grovedb_merk grovedb grovedb_storage; do
        f=$(ls -t target/release/deps/lib${lib}-*.rlib 2>/dev/null | head -1)
        [ -n "$f" ] && echo "$(sha256sum "$f" | cut -c1-16) $lib" >>"$out/summary.txt"
    done
fi
echo "BUILD-DONE rc=$rc" >>"$out/summary.txt"
