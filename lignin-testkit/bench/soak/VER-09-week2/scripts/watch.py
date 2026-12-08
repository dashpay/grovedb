#!/usr/bin/env python3
"""VER-09 diagnosis: a side sampler beside a soak. usage: watch.py RUNDIR OUTDIR LONG_EVERY PERF_HOLDS MALLOC_HOLDS

Every 60 s, one JSON line to OUTDIR/watch.jsonl: per thread of lignin-soak its name, user and system
time (clock ticks) and context switches; the process's smaps_rollup and io; the disk's diskstats; the
load. At minutes 5 and 25 of each hold in PERF_HOLDS (1-based, comma-separated) a 30-s `perf record`
of the process (software clock, call graphs by frame pointer). Five minutes before each hold in
MALLOC_HOLDS opens, glibc's malloc_stats() through gdb (its text goes to the soak's log).
Holds open on the soak's schedule: churn start + LONG_EVERY/2 + k*LONG_EVERY.
"""
import json, os, subprocess, sys, time

run, out, long_every = sys.argv[1], sys.argv[2], float(sys.argv[3])
perf_holds = [int(x) for x in sys.argv[4].split(',') if x]
malloc_holds = [int(x) for x in sys.argv[5].split(',') if x]
os.makedirs(out, exist_ok=True)
log = open(os.path.join(out, 'watch.jsonl'), 'a', buffering=1)
ev = open(os.path.join(out, 'events.log'), 'a', buffering=1)


def note(msg):
    ev.write(f"{time.strftime('%FT%TZ', time.gmtime())} {msg}\n")


def pid():
    try:
        return int(subprocess.run(['pgrep', '-xo', 'lignin-soak'], capture_output=True, text=True).stdout.split()[0])
    except (IndexError, ValueError):
        return None


def read(path):
    try:
        with open(path) as f:
            return f.read()
    except OSError:
        return ''


def kv(text):
    d = {}
    for line in text.splitlines():
        parts = line.split(':', 1)
        if len(parts) == 2:
            v = parts[1].split()
            if v and v[0].lstrip('-').isdigit():
                d[parts[0].strip()] = int(v[0])
    return d


def churn_start():
    try:
        with open(os.path.join(run, 'soak.json')) as f:
            return json.load(f).get('churn_started_at_unix')
    except (OSError, ValueError):
        return None


def threads(p):
    out = []
    for tid in os.listdir(f'/proc/{p}/task'):
        stat = read(f'/proc/{p}/task/{tid}/stat')
        if not stat:
            continue
        comm = stat[stat.index('(') + 1:stat.rindex(')')]
        rest = stat[stat.rindex(')') + 2:].split()
        st = kv(read(f'/proc/{p}/task/{tid}/status'))
        out.append(dict(tid=int(tid), comm=comm, utime=int(rest[11]), stime=int(rest[12]),
                        vcs=st.get('voluntary_ctxt_switches'), nvcs=st.get('nonvoluntary_ctxt_switches')))
    return out


done = set()
while True:
    p = pid()
    now = time.time()
    start = churn_start()
    rec = dict(unix=now, at_s=(now - start) if start else None, pid=p)
    if p:
        try:
            rec['threads'] = threads(p)
            rec['smaps'] = kv(read(f'/proc/{p}/smaps_rollup'))
            rec['io'] = kv(read(f'/proc/{p}/io'))
            rec['status'] = {k: v for k, v in kv(read(f'/proc/{p}/status')).items() if k.startswith(('Vm', 'Rss', 'Threads'))}
        except OSError:
            pass
    rec['disk'] = [l.split() for l in read('/proc/diskstats').splitlines() if l.split()[2] in ('vda', 'sda', 'nvme0n1')]
    rec['load'] = read('/proc/loadavg').split()[:3]
    log.write(json.dumps(rec) + '\n')
    if p and start:
        for h in perf_holds:
            for minute in (5, 25):
                t = start + long_every / 2 + (h - 1) * long_every + minute * 60
                key = ('perf', h, minute)
                if key not in done and t <= now < t + 120:
                    done.add(key)
                    f = os.path.join(out, f'perf-h{h:02d}-m{minute:02d}.data')
                    note(f'perf hold {h} minute {minute} pid {p} -> {f}')
                    r = subprocess.run(['perf', 'record', '-e', 'cpu-clock', '-F', '499', '-g', '-p', str(p), '-o', f,
                                        '--', 'sleep', '30'], capture_output=True, text=True)
                    note(f'perf rc {r.returncode} {r.stderr.strip()[-200:]}')
        for h in malloc_holds:
            t = start + long_every / 2 + (h - 1) * long_every - 300
            key = ('malloc', h)
            if key not in done and t <= now < t + 120:
                done.add(key)
                note(f'malloc_stats before hold {h} pid {p} (text in the soak log)')
                r = subprocess.run(['gdb', '-p', str(p), '-batch', '-ex', 'call (void)malloc_stats()'],
                                   capture_output=True, text=True, timeout=120)
                note(f'gdb rc {r.returncode}')
    if p is None and start is not None and os.path.exists(os.path.join(run, 'end.json')):
        note('the soak has ended; the watcher ends')
        break
    time.sleep(max(1.0, 60 - (time.time() - now)))
