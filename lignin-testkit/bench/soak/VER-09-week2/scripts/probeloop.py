#!/usr/bin/env python3
"""VER-09 second week: the fdatasync probe (probe.py, 200 syncs of a 4 KiB append) on the soak's filesystem, from outside
the soak's process, at rest: 1.5 h into each 6-h cycle of the churn (4 h after the previous close, 1.5 h before the next
hold opens). One line each to OUT. usage: probeloop.py RUNDIR OUT"""
import json, os, subprocess, sys, time
run, out = sys.argv[1], sys.argv[2]
start = json.load(open(os.path.join(run, 'soak.json')))['churn_started_at_unix']
k = 0
while True:
    t = start + k * 21600 + 5400
    k += 1
    if t < time.time() - 60:
        continue
    if t > start + 604800:
        break
    time.sleep(max(0, t - time.time()))
    if os.path.exists(os.path.join(run, 'end.json')):
        break
    r = subprocess.run(['python3', '/root/probe.py', '/root/soak'], capture_output=True, text=True)
    with open(out, 'a') as f:
        f.write(json.dumps({'unix': time.time(), 'at_s': time.time() - start, 'cycle': k, 'probe': r.stdout.strip().splitlines()[-1:] , 'rc': r.returncode}) + '\n')
