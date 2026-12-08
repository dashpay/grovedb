#!/usr/bin/env bash
# VER-09: one soak on the droplet. usage: soak.sh TAG NAME [lignin-soak run options]
# Runs as a systemd unit; the run's directory is /root/soak/NAME, its log
# /root/soak/NAME.log. After the run, `lignin verify` on the closed database.
set -u
export HOME=/root
tag=$1 name=$2
shift 2
bin=/root/bin-$tag
dir=/root/soak/$name
mkdir -p /root/soak
log=/root/soak/$name.log
echo "$bin" >/root/soak/$name.bin
{
    date -u
    sha256sum "$bin"/lignin-soak "$bin"/lignin
    python3 /root/probe.py /root/soak
    echo "args: $*"
} >"$log" 2>&1
"$bin"/lignin-soak run --dir "$dir" --label so-4vcpu-32gb-intel "$@" >>"$log" 2>&1
rc=$?
echo "SOAK rc=$rc $(date -u)" >>"$log"
"$bin"/lignin verify "$dir/db" >"$dir/verify.txt" 2>&1
echo "VERIFY rc=$? $(date -u)" >>"$log"
"$bin"/lignin-soak check "$dir" >"$dir/check.txt" 2>&1
echo "CHECK rc=$? $(date -u)" >>"$log"
