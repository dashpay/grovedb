# VER-09 second week: records through hour 53.9 of 168, stopped early

The second seven-day soak of LigninDB task VER-09, run on commit d7d5be624 (the page table's older
links kept in order). It continued the churn of the first week's aged store in one new process
(`lignin-soak run --commit d7d5be624 --continue-after-blocks 7257600`), with the first week's
settings: 1,000,000 documents, 12 blocks/s, a checkpoint every 600 s (3 kept), a long snapshot
held 30 min every 6 h.

- Machine: so-4vcpu-32gb-intel, 4 vCPU Intel Xeon Platinum 8358, 32 GB, Ubuntu 24.04.
- Churn started 2026-12-05 22:07:44 UTC and was scheduled to end 2026-12-12 22:07:44 UTC.
- It was stopped by hand with the harness's `STOP` file at 2026-12-08 04:02 UTC, at 194080 s
  (53.91 h) of churn, after 9 long snapshots. The test machine was released early to cut its cost;
  the run did not fail.
- The harness ended the run as `done (stop)`: the store was opened again at the same root hash,
  closed and verified sound (`run/end.json`). `lignin verify` on the closed store: sound, every rule
  holds (`run/verify.txt`).
- `lignin-soak check` (`run/check.txt`) gives FAIL, from two lines only: the run did not reach its
  duration, and the records judge 29.8 h of 144 h. Every judged line that can be read on the
  partial week holds (maintenance, dead share, log held, load held, threads); the growth, drift
  and leak lines are pending, as they need windows from the last day.

Long snapshots (third held window's block p99 and largest block, largest commit while held, room
waits):

| hold | block p99 ms | block max ms | commit max ms | room waits |
|-----:|-------------:|-------------:|--------------:|-----------:|
| 1 | 37.2 | 56 | 4 | 0 |
| 2 | 37.6 | 67 | 22 | 0 |
| 3 | 38.2 | 68 | 35 | 0 |
| 4 | 39.1 | 71 | 15 | 0 |
| 5 | 40.6 | 59 | 23 | 0 |
| 6 | 40.8 | 61 | 17 | 0 |
| 7 | 41.1 | 99 | 29 | 0 |
| 8 | 41.6 | 83 | 14 | 0 |
| 9 | 41.7 | 86 | 50 | 0 |

Last window (323, partial): block p50/p99 25.28/35.71 ms, commit p99 1.88 ms, dead 16.7%, db 926 MiB,
values 533 MiB, disk with checkpoints 3145 MiB, rss 397 MiB, 166 descriptors, 5 threads.

## Files

- `run/`: the soak's records. `soak.json` (settings), `windows.jsonl.zst` (324 windows of 600 s),
  `samples.jsonl.zst` (10-s samples), `sample.json` (last sample), `end.json`, `check.txt`,
  `verify.txt`, `week2.log` (the run's log), `week2.bin` (binary directory).
- `diag/`: the side sampler. `watch.jsonl.zst` (per-thread CPU and process figures), `events.log`
  (its captures), `fsync-probes.jsonl` (fdatasync probes at rest, 1.5 h into each 6-h cycle),
  `share.txt`.
- `host/`: journals of the soak, sampler and probe units, `dmesg.txt`, `journal-kernel.txt.zst`,
  `sar.txt.zst` (the last day only), `uptime.txt`, `df.txt`, `free.txt`.
- `build/`: the machine's setup and the release build of d7d5be624 (`summary.txt` holds the
  binaries' sha256: lignin-soak c274444f..., lignin 0e9fe3c4...).
- `scripts/`: the unit's wrapper (`soak.sh`), the side sampler (`watch.py`) and the probes.
- `SHA256SUMS.droplet`: sha256 of every file copied from the test machine, as read there before it was
  deleted, for the uncompressed file (`zstd -d` the `.zst` files to compare).

Not here: the store and its three checkpoints (3.3 GB on disk), the perf captures of holds 1 to 9
(`perf-hNN-m05.data`, `perf-hNN-m25.data`, 26 MB) and the machine's whole system journal.
