# VER-09 first week: the seven-day soak of record

The first seven-day soak of LigninDB task VER-09, run on commit a8a6b8db8 from a fresh load in one
process (`lignin-soak run --commit a8a6b8db8`), with the soak's defaults: 1,000,000 documents
(10,000 owners, seed 1), 12 blocks/s (6 creates, 6 deletes, 8 replacements a block), 10-min windows
and 10-s samples, a checkpoint every 600 s (3 kept), a short snapshot every 10 s held 2 s, a long
snapshot held 30 min every 6 h.

- Machine: so-4vcpu-32gb-intel, 4 vCPU Intel Xeon Platinum 8358, 32 GB, Ubuntu 24.04, the
  droplet's local disk (ext4). fdatasync of a 4 KiB append at the run's start: median 0.234 ms
  (`run/week.log`).
- The unit ran `scripts/soak.sh` (the same file as `VER-09-week2/scripts/soak.sh`) under
  `systemd-run -p LimitNOFILE=65536`: an earlier look at a fresh store reached 757 descriptors in a
  hold, against systemd's soft limit of 1024.
- Started 2026-11-27 16:21:53 UTC; the load took 1281 s; churn from 16:43:14 UTC to its duration,
  2026-12-04 16:43:14 UTC.
- The harness ended the run as `done (duration)`: the store was opened again at the same root
  hash, closed and verified sound (`run/end.json`). `lignin verify` on the closed store: sound
  (`run/verify.txt`).
- `lignin-soak check` (`run/check.txt`) gives FAIL on three lines, all "no latency drift":
  - p99 of the blocks' times: rise +5.544 ms with the cycle taken out, within 4.037 ms allowed;
    last day against first +38.6% in bin 18 (at most +25%);
  - p99 of the commits' times: rise +0.931 ms, within 0.287 ms allowed; +30.4% in bin 20;
  - the load was held: the fewest blocks of a window 92.2% of its schedule (at least 95%).
  Every other line holds: the run, records whole (144.0 h of 144.0 h judged), maintenance, dead
  share, the database's files, the value log, the bytes allocated with the checkpoints (rise
  97.1 MiB of 328.4 MiB; worst bin 20, 627.1 of 759.0 MiB), log held, resident memory,
  descriptors, threads.

The slowing in the holds was traced to the engine's page table (task VER-09-F1, merged later);
the second week (`../VER-09-week2/`) ran on the fix.

Long snapshots (third held window's block p99 and largest block, largest commit while held, room
waits during the hold):

| hold | block p99 ms | block max ms | commit max ms | room waits |
|-----:|-------------:|-------------:|--------------:|-----------:|
| 1 | 155.5 | 188 | 66 | 0 |
| 2 | 242.3 | 302 | 117 | 0 |
| 3 | 259.3 | 881 | 848 | 1 |
| 4 | 257.2 | 323 | 115 | 0 |
| 5 | 254.8 | 329 | 120 | 0 |
| 6 | 265.1 | 497 | 472 | 2 |
| 7 | 242.8 | 297 | 115 | 0 |
| 8 | 257.1 | 1011 | 984 | 1 |
| 9 | 282.0 | 1395 | 1201 | 7 |
| 10 | 287.2 | 1365 | 1328 | 6 |
| 11 | 268.3 | 1146 | 947 | 3 |
| 12 | 264.7 | 1551 | 1525 | 3 |
| 13 | 256.8 | 737 | 712 | 1 |
| 14 | 286.3 | 1779 | 1752 | 5 |
| 15 | 274.3 | 1165 | 1138 | 1 |
| 16 | 292.7 | 2033 | 1995 | 6 |
| 17 | 266.4 | 1412 | 1376 | 6 |
| 18 | 281.9 | 1567 | 1467 | 13 |
| 19 | 281.7 | 1305 | 1265 | 4 |
| 20 | 302.9 | 2326 | 2295 | 8 |
| 21 | 305.6 | 2069 | 2032 | 10 |
| 22 | 292.0 | 1824 | 1794 | 15 |
| 23 | 297.8 | 1679 | 1595 | 11 |
| 24 | 277.5 | 1750 | 1714 | 2 |
| 25 | 314.3 | 2327 | 2293 | 17 |
| 26 | 312.4 | 2392 | 2364 | 21 |
| 27 | 272.1 | 1907 | 1870 | 16 |
| 28 | 316.0 | 1920 | 1889 | 21 |

Last window (1007): block p99 43.05 ms, commit p99 2.60 ms, dead 16.6%, db 925 MiB, rss 500 MiB,
167 descriptors.

## Files

- `run/`: the soak's records. `soak.json` (settings), `windows.jsonl.zst` (1008 windows of 600 s),
  `samples.jsonl.zst` (10-s samples), `sample.json` (last sample), `end.json`, `check.txt`,
  `verify.txt`, `week.log` (the run's log), `week.bin` (binary directory), `status-final.txt`
  (`lignin-soak status` after the end).
- `build/`: the machine's setup log and the release build of a8a6b8db8 (`summary.txt` holds the
  binaries' sha256: lignin-soak 336e79f9..., lignin 1a0cbb76...), and `tests.txt` (the test kit's soak
  and workload tests, 48, and lignindb's space test, run on the machine before the start).
- `store/`: sha256 and sizes of every file of the store as it stood at the end, read on the test
  machine (the aged store that the second week continued from). The store itself is not here.
- `scripts/`: the machine's setup (`setup.sh`) and the build (`build.sh`: Rust 1.99.1, 4 jobs, a
  `git archive` of the commit unpacked at `/root/w/TAG`). The unit's wrapper and the fdatasync probe
  are the same files as `../VER-09-week2/scripts/soak.sh` and `probe.py`.
- `SHA256SUMS.droplet`: sha256 of the run's files as read on the test machine; the copies matched
  them before it was deleted. They are for the uncompressed files (`zstd -d` the `.zst` files to
  compare).

There was no side sampler and no perf capture in this week.
