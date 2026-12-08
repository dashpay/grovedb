#!/usr/bin/env python3
"""200 fdatasyncs of a 4 KiB append in DIR: median and range, in ms."""
import os, sys, time, statistics
d = sys.argv[1]
path = os.path.join(d, "fsync-probe.bin")
fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_APPEND, 0o600)
block = b"\0" * 4096
times = []
for _ in range(200):
    os.write(fd, block)
    t = time.perf_counter()
    os.fdatasync(fd)
    times.append((time.perf_counter() - t) * 1e3)
os.close(fd)
os.unlink(path)
print(f"fdatasync of a 4 KiB append, 200 runs: median {statistics.median(times):.3f} ms, "
      f"range {min(times):.3f} to {max(times):.3f} ms")
