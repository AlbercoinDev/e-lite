# Schema v2 vs v1 on testnet4 (2026-12-09)

> **Correction (2026-12-10):** the published v2 index was measured **without a
> final settling compaction**; it still contained ~453 MB of obsolete level-5
> files. A settled LZ4 pass is 2,433.45 MB SST instead of 2,886.39 MB, and the
> settled+Zstd pass is 2,107.77 MB. The v1→v2 comparison below is therefore not
> homogeneous. See [schema-v3.md](schema-v3.md).

First from-zero acceptance run of `0.1.1-alpha.1.0` (schema v2) against the
last schema v1 release (`0.1.0-alpha.29.26.4`), on the same chain tip.

## Host and method

- debian-n100: Debian 13, 4 cores, 31 GiB RAM, index on the SATA SSD
  (`/mnt/ssd`), Core 32.1.0.
- Both runs: `run --network testnet4`, fresh data dir and fresh Core datadir,
  managed Core with `prune_mib = 1`, `core.network = clearnet`, `tor.mode =
  off`, `public_servers.require_ready = false` (the provider gate is not part
  of this measurement).
- Tip: height 165,639. Both reached `state READY`,
  `running_compactions = 0`, `pending_compaction_bytes = 0`.
- Raw `/status --json` files are kept beside the release artifacts
  (`measurements/testnet4-v{1,2}-status.json`), not in the repository.

## SST bytes per column family

| Family | v1 | v2 | Change |
|---|---:|---:|---:|
| blocks | 21.84 MB | 22.03 MB | +0.9 % |
| **history** | **957.00 MB** | **595.08 MB** | **−37.8 %** |
| **tx_occurrences** | **756.17 MB** | **253.17 MB** | **−66.5 %** |
| utxo | 1,028.76 MB | 982.53 MB | −4.5 % (same layout; noise) |
| utxo_by_script | 1,017.62 MB | 1,021.10 MB | +0.3 % (same layout) |
| undo | 0.49 MB | 0.76 MB | noise |
| meta | 1.4 KB | 1.4 KB | — |
| **SST total** | **3,781.89 MB** | **2,874.68 MB** | **−24.0 %** |

## Disk

| | v1 | v2 | Change |
|---|---:|---:|---:|
| `disk.index_bytes` | 3,903.59 MB | 2,967.42 MB | **−24.0 %** |
| `disk.txids_bytes` | 479.10 MB | 479.10 MB | 0 |
| `disk.total_bytes` | 4,383.04 MB | 3,446.92 MB | **−21.4 %** |

## Reading

- The families the schema changes are the ones that shrink: `history` −38 %
  and `tx_occurrences` −66.5 %.
- The overall index only drops 24 % because `utxo` + `utxo_by_script`
  (unchanged in this release) are 2.0 GB of the 2.97 GB that remain. On
  testnet4 the UTXO set, not history, is now the bottleneck.
- The original AUD-130 gate was ≥35 % overall. **Testnet4 does not meet it.**
  Mainnet may differ (history is a larger share there), but it has not been
  measured; a from-zero mainnet index is not part of this run.
- Index-time comparison is not clean: both runs were dominated by the Core
  block download. v2 kept up with a Core ~50k blocks ahead and drained it in
  a few minutes; v1 drained its last ~82k blocks in ~10 minutes. Treat this as
  a size measurement, not a throughput benchmark.
- During the run, with `require_ready = true` (default) and a pruned Core, the
  provider gate retries forever and SIGTERM does not stop the process (AUD-203,
  independent of schema v2).
