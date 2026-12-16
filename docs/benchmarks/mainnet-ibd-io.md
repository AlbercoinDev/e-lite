# Mainnet bulk IBD: where the time goes (2026-12-10)

Status: **measurement of a live from-zero mainnet run**, not a capacity claim.
It records what limits a bulk catch-up on this host so the next change is
aimed at the real bottleneck.

## Host and corpus

| | |
|---|---|
| Host | `debian-n100`: Intel N100 (4C/4T), 32 GiB RAM, Debian 13, kernel 6.12 |
| Disk | `/mnt/ssd`, ext4 on a Kingston SA400S37 960 GB **SATA** (DRAM-less) |
| Build | `0.1.1-alpha.1.0`, release, schema v3 |
| Command | `e-lite run --network mainnet --prune-mib 1 --set pruning.max_bulk_lag_gib=8 --set pruning.core_resume_ahead_gib=2 --set index.write_buffer_mib=3072 --set core.io_priority=7` |
| Window | 1 h 34 min, heights ~402k → 437k, 9.7 % → 11.3 % of mainnet transactions |
| Blocks | ~20.6k, average ~750 KiB (the 2016 full-block era) |

## Measured throughput by scheduler phase

Taken from the progress lines (`phase indexing` = Core downloading and e-lite
indexing together, `phase draining` = Core paused):

| Phase | Time | Blocks | b/s | tx/s | % time | % blocks |
|---|---:|---:|---:|---:|---:|---:|
| `indexing` (overlap) | 61.9 min | 12,952 | **3.49** | 5,320 | 66 % | 63 % |
| `draining` (Core paused) | 32.0 min | 7,662 | **3.99** | 6,223 | 34 % | 37 % |

**Headroom from scheduling Core against e-lite is 14 %, not 2x.** Indexing alone
still saturates the device, so serialising further would slow Core's own IBD
down for a small gain.

## I/O fingerprint (Core paused, e-lite alone)

| Metric | Value |
|---|---:|
| e-lite writes | 23-29 MiB/s |
| e-lite reads | 6-14 MiB/s |
| Blocks ingested | 2.6-4.5 MiB/s |
| `sda` util | 84-88 % |
| `/proc/pressure/io` | `some` 70-89 %, `full` 58-76 % |
| iowait / user CPU | 54-77 % / 6-35 % |
| Prefetch `p95` / `max` | 0.7-1.2 s / 1.3-4.1 s |

So ~25 MiB/s of writes and seconds-long read latency for ~3 MiB/s of block
data: the device, not the machine, is the limit, and a large part of every
second is spent rewriting data the index already holds.

## RocksDB evidence

From the running DB's `LOG` and `OPTIONS`:

- **Flushes are ~96 % wait.** `[undo] [JOB 395] Flush lasted 9421887
  microseconds, and 370643 cpu microseconds`; `[meta] ... 665041 / 1969`.
  A single flush stream gets ~4-5 MB/s out of this SSD.
- **Writes stop on immutable memtables**, not on level count:
  `Write Stall: memtable-limit-stops: 16` in 34 min (92 in the previous
  4 h 09 min run), `rocksdb.stall.micros` 296 s, P100 55 s.
- **Compaction debt oscillates** between 0.1 and 4.4 GB pending, 1-3 running,
  L0 11-40 files aggregated (2-7 per column family; triggers 20/36).
- 258 SSTs, 15 GB total: L0 files are memtable-sized, and each flush rewrites
  seven column families together (`atomic_flush`).
- Options in use: total memtable budget 3072 MiB, `max_write_buffer_number` 3,
  `max_background_jobs` 4, `target_file_size_base` 256 MiB,
  `max_bytes_for_level_base` 512 MiB, dynamic level bytes, LZ4 above the
  bottommost level and Zstd at it, `bytes_per_sync` 1 MiB.
- Raising the memtable budget from the 1698 MiB auto value to 3072 MiB cut
  compactions per hour (200 → 118) and moved nothing in the stall percentage:
  the trigger is flush latency, not budget.

## What to change, in order

1. **Protect the ingest path from compaction with a RocksDB `RateLimiter`.**
   Compaction reads are what turn prefetch into 1-4 s waits. An auto-tuned
   limiter (`set_auto_tuned(true)`) on compaction reads/writes should smooth
   the stalls; the total bytes stay, the latency stops eating the pipeline.
   Measure: prefetch `p95`, `stall.micros`, blocks/s per phase.
2. **Trade idle CPU for fewer bytes: compress mid levels with Zstd.** The
   moments when the disk is at 100 % are exactly the moments the CPU is at
   6-35 %. Zstd instead of LZ4 above the bottommost level should cut the bytes
   each compaction rewrites by 20-35 %; it costs CPU that is measurably free.
   Measure: MiB written per block ingested (currently ~9x).
3. **More I/O in flight: `max_background_jobs` 4 → 6-8 and
   `max_write_buffer_number` 3 → 4.** One flush stream gets 4-5 MB/s; the
   device has NCQ depth to spare and "Stopping writes because we have 3
   immutable memtables" says we are latency-bound, not bandwidth-bound.
4. **Overlap the bulk commit with the next group.** Commit measured 7.6-9.5 s
   per ~250k-transaction group, and the readers are idle while it runs. This is
   a `pipeline.rs` change (double-buffered commit) worth ~15-20 % of wall time
   on its own; it is the only proposal here that does not depend on the disk.
5. **Bigger `bytes_per_sync` in bulk** (1 MiB → 8 MiB) to cut per-file sync
   overhead on a device that is already fsync-heavy.
6. **`history` value splitting (design).** Rows for hot scripts grow without
   bound, so every compaction of `history` rewrites them whole. Chunking by
   txnum page would cut write amplification on the largest family; it needs
   its own measurement and a schema decision, not a quick change.
7. **Not an app change:** putting the index on the NVMe of the same host is the
   cheapest large win available on this box (410 GiB free; index ~200-250 GB
   projected). It was explicitly deferred by the owner in favour of tuning.

## Measured outcomes of the changes (2026-12-11)

Same host, same corpus, from the live `monitor.csv` (windows with the same
build; `MB/s` is blocks per second times the average block size, which removes
the growing-density bias of a transaction count):

| Configuration | Window | tx/s | b/s | MB/s of blocks |
|---|---:|---:|---:|---:|
| 1024 MiB memtables, no gate | 60 min | 3,155 | 2.48 | ~1.9 |
| **2048 MiB memtables, no gate** | 120 min | **3,378** | 2.24 | **~2.1** |
| 2048 MiB, gate (commit-boundary reaction) | 431 min | 3,181 | 1.44 | ~1.6 |
| 2048 MiB, gate (5 s reaction) | 51 min | 2,875 | 1.32 | ~1.5 |

Conclusions:

- **Zstd + `background_jobs = 6` is the only change that paid**: ~+40-50 % over
  the LZ4/4-job baseline of the same morning (2,143 → 3,378 tx/s).
- **The compaction rate limiter is harmful**: it throttles flushes too (they
  share the limiter), and a 7-family flush round then takes 42 s of stall
  (P50), worse than the 8-9 s baseline.
- **The flush/compaction gate is negative on a saturated single disk**: with
  2 GiB memtables each flush is 30-40 s, so the gate keeps compaction closed
  long enough for L0 to reach 40-72 files; the safety valve reopens it, a flush
  arrives, it closes again, and the I/O is spent on transitions. It stays in
  the tree as an opt-in (`index.compaction_gate = false`), not as a default.
- Memtable size is a plateau (1024/2048/3072 all 3,150-3,380 tx/s).

**Design constraint:** the product must stay fast on a single disk. These
measurements are all from one SATA SSD shared by Core, the index and its
compaction; no configuration gets past ~2.1 MB/s of chain per second on it.

## What not to do, and why

- **Stricter Core/e-lite serialisation**: 14 % measured headroom, and it stops
  Core's own progress; the 8/2 GiB byte window already does this.
- **Bigger memtables alone**: measured, no stall improvement (see above).
- **More prefetch**: bulk already runs with prefetch 0; the waits are the
  device's latency, not a lack of requests.


## Measured outcomes of the compaction experiments (2026-12-16)

Same host and SATA disk, schema v3, 60-minute A/B windows with the sampler
(`write_bytes` from `/proc/<e-lite>/io`, `db_bytes` from `status`, cumulative
`rocksdb.stall.micros` from the daemon LOG). `MiB/GB` is MiB written per net GiB
of index growth (write amplification × 1024); `stall/min` is seconds of
RocksDB write stall per minute. Windows are sequential and Core's IBD activity
varies between them (when Core is downloading the same disk is shared), so
tx/s is compared within the criterion, not as proof of a kernel-level effect.

| Configuration (base flags: zstd, jobs 6, write_buffer 2048 MiB, bytes_per_sync 8 MiB, prune 8/2, io_priority 7, defaults 4/10/512/256 otherwise) | Window | tx/s | b/s | MiB written / GB net (WA) | stall/min | L0 max | pending max | Verdict |
|---|---:|---:|---:|---:|---:|---:|---:|---|
| **Baseline** (23:29–00:29 UTC; progress 60 min, sampler 32.7 min) | 60 min | 6,728 | 3.27 | 16,823 (16.4×) | 16.3 | 34 | 6.47 GB | reference |
| `index.max_bytes_for_level_base_mib=2048` | 58.5 min | 5,966 | 2.80 | 25,848 (25.2×) | 3.3 | 42 | 5.38 GB | reverted: −11 % tx/s, +54 % bytes/GB |
| `index.level0_trigger=6` (after reverting base to 512 MiB) | 58.5 min | 3,221 | 1.56 | 83,088 (81.1×) | 21.6 | 40 | 19.32 GB | reverted: −52 % tx/s, WA ×5 |
| **`index.compaction_style=universal`** + zstd | 59.7 min | 4,637 | 2.26 | **11,402 (11.1×)** | **10.0** | 23 | **0** | **kept**: −32 % bytes/GB, fewer stalls; peak 15-min window 6,708 tx/s |
| universal + `index.compression=lz4` (upper levels; bottommost zstd) | 56.7 min | 3,248 | 1.47 | 109,602 (107×) | 25.6 | 19 | 0 | reverted: −30 % tx/s vs universal+zstd, +×2.6 stalls |

Conclusions:

- **Universal compaction is the lever on write amplification**: `pending` stayed
  at 0 for the whole window and bytes written per net GB fell by 32 %, with
  fewer stalls than the leveled baseline. The cost is read/space amplification,
  visible as a higher `iowait` share while Core is also using the disk.
- **Raising `level0_trigger` or `max_bytes_for_level_base` is negative** on
  this single disk: both re-leveling storms and the resulting compaction
  churn cost more than the reduced number of L0 files saves.
- **Zstd stays**: switching the upper levels to LZ4 did not help a disk-bound
  pipeline (CPU stayed mostly idle on `iowait`), cut tx/s and multiplied stalls
  and bytes written per net GB.
- The configuration left running is `index.compaction_style=universal` with
  zstd, `index.background_jobs=6`, `index.write_buffer_mib=2048`,
  `index.bytes_per_sync_mib=8` and the default leveled geometry values
  (4/10/512/256) unused under universal except as documented knobs.

## Reproducing

```bash
# CPU, iowait and per-device throughput
python3 - <<'PY'
import time
def snap(): return [int(x) for x in open("/proc/stat").readline().split()[1:]]
a=snap(); time.sleep(30); b=snap()
t=sum(b)-sum(a); d=[b[i]-a[i] for i in range(len(a))]
print("user %d%% iowait %d%% idle %d%%" % (100*d[0]/t, 100*d[4]/t, 100*d[3]/t))
PY
cat /proc/pressure/io

# Per-process I/O (the write amplification is visible here)
grep -E "write_bytes|read_bytes" /proc/$(pgrep -x e-lite | tail -1)/io

# Flush wall time vs CPU time, and the stall counters
grep -E "Flush lasted|Stopping writes|Write Stall" <data-dir>/LOG | tail
```
