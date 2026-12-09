#!/usr/bin/env bash
# VER-09: sets up the soak's droplet: tools, Rust 1.99.1. Runs there as a
# systemd unit; writes /root/out/setup.log.
set -u
export HOME=/root DEBIAN_FRONTEND=noninteractive
mkdir -p /root/out /root/w
exec > /root/out/setup.log 2>&1
cloud-init status --wait
apt-get update -qq
apt-get install -y -qq build-essential clang libclang-dev cmake pkg-config libssl-dev git jq python3 curl rsync
curl -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain 1.99.1
. /root/.cargo/env
rustc --version
lscpu | grep -E 'Model name|^CPU\(s\)'
grep MemTotal /proc/meminfo
lsblk -d -o NAME,MODEL,ROTA,SIZE
findmnt -T /root
uname -r
echo SETUP-DONE
