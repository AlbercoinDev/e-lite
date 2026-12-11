# Code audit

**Base:** `0.1.0-alpha.29.4.5` → current release · **Scope:** `bin/e-lite`,
`crates/*`, snapshots, the Electrum server and the external path.
**Status:** open findings and residual risks of the current release.

This audit is not a claim of formal verification. It records static checks,
manual review areas, concrete findings and residual risks. Fixed findings
(AUD-001..202, except the ones listed below) are in [`audit/FIXED.md`](audit/FIXED.md). The 2026-11 review, in
Spanish, is [`reviews/2026-11-analisis.md`](reviews/2026-11-analisis.md).

## Baseline

```text
cargo fmt --check                                      OK
cargo clippy --workspace --all-targets -- -D warnings  OK
cargo test --workspace                                 OK
tests/run-e2e.sh --release launch_core regtest          OK
scripts/check-docs.sh                                  OK
tests/e2e/e2e_regtest.sh                               OK
tests/e2e/e2e_defaults.sh                              OK
tests/e2e/e2e_launch_core.sh                           OK
tests/e2e/e2e_wait_core.sh                             OK
tests/e2e/e2e_external_pruned.sh                       OK
tests/e2e/e2e_resilience.sh                            OK
tests/e2e/e2e_snapshot.sh                              OK
tests/e2e/e2e_multi_instance.sh                        OK
tests/e2e/e2e_pruned_ibd.sh                            OK
tests/e2e/e2e_recovery.sh                              OK
tests/e2e/e2e_privacy.sh                               OK
```

Run on the review branch on 2026-11-16, with the automatic restart on;
no process was left behind. Not run: `shellcheck` (not installed
on the review machine), `e2e_networks.sh` (real signet/testnet4 sync; it
refuses to start without the free disk space it requires), the real-Tor test
and the installer.

Additional checks performed:

- grep of `unsafe`, `unwrap`, `expect`, `panic!`, `todo!`, `unimplemented!`,
  filesystem writes and process spawning;
- review of the Electrum request path, client limits, snapshot import, Core RPC,
  rawtx external sources, pruning state machine and storage commit path;
- review of adaptive tuning and cgroup/LXC memory handling (fixed in alpha.15);
- the 29.15.0 wallet path (AUD-167) and the external-path race (AUD-160);
- 2026-11-15: full read of the catch-up pipeline, the lag guard, the Electrum
  connection loop, the rawtx resolver entry points and snapshot export/import;
  count of `unwrap`/`expect`/`panic!` outside tests in the code that parses
  untrusted input (`el-serve`: 0; `el-rawtx`: 4, all guarded: two P2P
  `version` slices behind a length check, one TLS constant, one map entry
  inserted on the line above).

## Open findings

| ID | Sev. | Area | Location | Finding | Proposed fix / status |
|---|---|---|---|---|---|
| AUD-130 | P1 | Disk footprint | `crates/el-model/src/codec.rs` (`history_entry`, `occurrence_key`), `crates/el-store/src/lib.rs` (`merge_history`, `history_rows`, `blkinfo`), `crates/el-index/src/lib.rs` (`apply_inner`, `revert_block`); [ADR-021](adr/ADR-021-HISTORY-LISTS.md) | The v1 index was ~260 GiB on mainnet (one 40+18 B row per script/transaction and a 40 B occurrence per tx), which dominates the minimal-disk goal. The 16-byte scripthash prefix proposed here is **withdrawn**: the decoy picker (`script_at_or_after`, AUD-163), `doctor history <hash>` and exact attribution all read the full hash back from the key, and a truncated prefix cannot prove which script a row belongs to. | Released in `0.1.1-alpha.1.0` (2026-12-09): `history` is one row per script (full 32-byte key) holding 6-byte `txnum`(u40)+flags entries appended by a RocksDB associative merge operator; `tx_occurrences` is `txid[0..8] + txnum`, each candidate verified against `txids.dat` (BIP30 included); `utxo`/`utxo_by_script` unchanged; heights come from an in-memory `blkinfo`. The history layout matches Fulcrum; its README reported 133 GB in Aug 2023 and a 2026 report ~190 GB (see [benchmarks/schema-v3.md](benchmarks/schema-v3.md)). Schema v2, from-zero, **no migration**: open, snapshot manifest and the read-only doctor refuse v1. Tests: merge order/reopen/compaction, digest independent of operand grouping, occurrence collision+BIP30, old-schema refusal, reorg rewind, 100k-tx oracle. Testnet4 acceptance (2026-12-09): index 3.90 GB -> 2.97 GB (**-24.0 %**), `history` -37.8 %, `tx_occurrences` -66.5 %; `utxo`+`utxo_by_script` (unchanged) are 2.0 GB of the remaining index. **The >=35 % overall gate is not met on testnet4**; mainnet is pending. Numbers in [benchmarks/schema-v2-testnet4.md](benchmarks/schema-v2-testnet4.md). Schema v3 (unreleased) keeps this history layout; it changes `tx_occurrences` to 5 B and keys the UTXO script index by `txnum` (BIP30 guard). |
| AUD-143 | P3 | Snapshot details | `bin/e-lite/src/snapshot.rs` | Core file hashes are on by default, but there is no incremental backup. The identity is now carried by a separate archive (`export-identity`, AUD-189). | Open: incremental backups. |
| AUD-166 | P3 | Merkle proof cost | `crates/el-serve/src/protocol.rs` (`transaction_merkle`, `block_txids_cached`) | `get_merkle` reuses the 64-block txid ring, but a script-status cache (`subscribe` + `get_history` scan twice) is not implemented. | Open: measured 189-257 µs per history, not worth the invalidation risk yet. |
| AUD-174 | P2 | Server threads | `crates/el-serve/src/server.rs` (`client_loop`, `process_batch`, `PIPELINE_DEPTH`, `BATCH_IO_WORKERS`) | One OS thread per connection, plus up to 4 background lines per connection, each of which may be a batch that spawns up to 32 scoped threads: ~130 threads for one busy wallet, created and destroyed per batch line. `max_clients` therefore bounds connections, not threads; the real ceiling under load is memory and the scheduler. Extends AUD-015. | Open: one bounded worker pool shared by all connections (requests queued per connection to keep fairness), sized from `MachinePlan`. Needs a wallet-load benchmark before and after; do not change the per-connection limits without it. |
| AUD-176 | P3 | Snapshot cost | `crates/el-store/src/lib.rs` (`canonical_digest`), `bin/e-lite/src/snapshot.rs` (`export`, `import_into`) | The digest that protects a snapshot iterates and hashes every row of every column family, single-threaded, once at export and again at import: on mainnet that is the whole index (~260 GiB logical) read and decompressed twice, on top of the tar pass. The cost grows with the chain. | Open: record a SHA-256 per stored file (the index section is already stored uncompressed, so it is one sequential pass that the tar walk can share) and keep the canonical digest for `--verify=full`. No format break: a new optional manifest table. |
| AUD-177 | P2 | Wallet latency during IBD | `bin/e-lite/src/pipeline.rs` (`commit_group`), `crates/el-serve/src/protocol.rs` (readers of `Shared::lock`) | The commit holds the global write lock for the whole `txids.dat` append + fsync and the RocksDB write. Wallet requests take the read side, so every request waits for the commit: milliseconds in live mode, seconds for a 512-block bulk group and tens of seconds in the spikes the log already warns about ("commit spike"). | Open: serve reads from a RocksDB snapshot taken at the committed tip (the batch is atomic and `txids.dat` is only read below the committed `txnum`), keeping the exclusive lock for rewinds only. Needs a reorg test under concurrent readers. |
| AUD-179 | P3 | Pipeline waste | `bin/e-lite/src/pipeline.rs` (`catch_up_limited`, `spawn_readers`), `bin/e-lite/src/reader_pool.rs` | The reader pool lives for one call: every 512 blocks (and every 500 ms at the tip) the threads are created and joined and the prepared window (4-32 blocks already fetched, decoded and prefetched) is thrown away. With 8 readers that is up to 16 of every 528 prepared blocks. | Open: keep one `ReaderPool` across calls and feed it heights; the pool is already isolated for this. Measure with `tests/bench/bench_ibd.sh` and `/status.pipeline.discarded`. |
| AUD-198 | P1 | Index history of a script | `crates/el-store/src/lib.rs` (`history` family), `crates/el-index` (history writer) | Mainnet log, 2026-11-18: subscribing addresses of a new single-xpub wallet (`../0/20-39`) returned `-32000` "history for this script has 1300433 entries". A public server answers the same addresses with an empty or near-empty history, and the read path (`history_for_script`, 32-byte prefix and guard) is correct, so the `history` family really holds ~1.3M rows under one hash. The cause (rows attributed to the wrong script by the writer, or something older in the index) is not known yet. Schema v2 keeps the full script hash as the key (one list per script), so this diagnosis is still possible after the change; `doctor history` becomes a point read. | Open. 29.25.2 puts the script hash in the error and adds `e-lite doctor history <hash>` / `history-top` (read-only). The next mainnet load decides the cause from data. A repair (reindexing the family or fixing the writer) gets its own release with evidence. |
| AUD-203 | P1 | Stop during the provider readiness gate | `bin/e-lite/src/public_servers.rs` (`probe`, wait loop), `bin/e-lite/src/serve.rs` and `bin/e-lite/src/pipeline/run.rs` (callers) | With a pruned Core and `public_servers.require_ready = true` (the default), a provider that never answers keeps the gate in a 2 s retry loop. The loop does not observe the shutdown flag: SIGTERM/SIGINT leaves the node running and the supervisor waiting; it needs SIGKILL. Reproduced on debian-n100 with Tor off (the gate can never open); v1 and v2 behave the same. | Open. Check the shutdown flag inside the wait loop and return early; the caller then exits through the normal stop path. Add a regtest/manual check that SIGTERM during the gate ends the process, and keep `--set public_servers.require_ready=false` as the measurement workaround until then. |
| AUD-204 | P1 | Stop during bulk catch-up | `bin/e-lite/src/supervisor.rs` (signal forwarding and join), `crates/el-rawtx/src/qualification.rs` (`Worker` probe loop), `crates/el-rawtx/src/governor.rs`, `bin/e-lite/src/tor.rs` (managed Tor stop) | 2026-12-10, `0.1.1-alpha.1.0` on debian-n100, mainnet `run` after 10 h 38 min (Core pruned with `prune_mib = 1`, managed Tor, `public_servers.require_ready = false`): SIGTERM to the supervisor stopped Core and the managed Tor, but the node kept logging `tor governor: pause ... local tor socks proxy refused` and `provider probe ...` for more than two minutes and did not exit; the supervisor waited and SIGKILL was needed. This is not the AUD-203 readiness gate (`require_ready = false`): the surviving work is the rawtx provider-probe worker and the Tor governor retrying against a SOCKS proxy that is already gone. Root cause not confirmed; the worker checks its stop flag at the top of the loop and `Worker::drop` joins it, so shutdown order and the probe timeouts are the first suspects. | Open. Cancel the probe worker and the governor on shutdown without waiting for Tor; stop the node before the managed Tor (or make Tor depend on the node); add a manual/regtest check that SIGTERM during a pruned-Core catch-up with the managed Tor stopped ends the process. Schema v3 keeps this path: include the check in the v3 acceptance (`recovery`, `pruned_ibd` and a SIGTERM test). |
| AUD-205 | P3 | BIP30 outpoint status | `crates/el-serve/src/protocol.rs` (`outpoint_status`, fast path) | For the two historical duplicate coinbases, `occurrences(txid).first()` reports the older height (91,722/91,812) while `listunspent` reports the live row's creation txnum (91,880/91,842). The fast path can use `utxo.creation_txnum` plus `locate_txnum`; no wallet impact, but the two methods disagree on those two outpoints. | Open: resolve the fast-path `funder_height` from the live UTXO; the spent path keeps the occurrence scan. |
| AUD-206 | P3 | `listunspent` reads | `crates/el-serve/src/protocol.rs` (`listunspent_value`) | After v3 the script index stores txnums, so `listunspent` does one 32-byte `txid_at` pread per UTXO under the global read guard. It is correct and normally page-cached; a script with thousands of UTXOs pays thousands of syscalls. Not measured. | Open: group by block and read `block_txids` once per block, or measure before changing the wallet path. |
| AUD-207 | P3 | `utxos_for_script` contract | `crates/el-store/src/lib.rs` (`utxos_for_script`) | It now resolves `txid_at` and `locate_txnum`, so it requires `txids.dat` and a committed/synced `blkinfo`; a synthetic store built with `write_batch` cannot use it. Production `listunspent` uses `script_utxos`, so this is a test/documentation contract, not a daemon path. | Open: document the requirement and keep the helper for parity tests. |
| AUD-208 | P2 | Bulk IBD throughput | `crates/el-store/src/lib.rs` (RocksDB options, `Store::open_with`), `bin/e-lite/src/pipeline.rs` (bulk commit), [`benchmarks/mainnet-ibd-io.md`](benchmarks/mainnet-ibd-io.md) | Measured on a live mainnet from-zero run (2026-12-10, N100 + DRAM-less SATA SSD, heights 402k-437k): the index is **I/O-latency bound**, not CPU or code bound. e-lite writes 23-29 MiB/s to ingest 2.6-4.5 MiB/s of blocks (~9x), the device is 84-88 % busy with `PSI io full` 58-76 %, iowait is 54-77 % while user CPU is 6-35 %, and prefetch waits reach 1-4 s. A RocksDB flush takes 9.4 s of wall time for 0.37 s of CPU, and writes stop on `memtable-limit-stops` (immutable memtables waiting for flush), not on level count. Serialising Core against e-lite gains only **14 %** (3.49 vs 3.99 blocks/s), so the scheduler window is not the lever. | Open. Ranked plan in the benchmark doc: (1) compaction `RateLimiter` to protect the ingest path, (2) Zstd above the bottommost level (CPU is measurably idle), (3) `max_background_jobs` 4→6-8 and `max_write_buffer_number` 3→4, (4) overlap the bulk commit with the next group's read/apply, (5) `bytes_per_sync` 1→8 MiB in bulk, (6) chunk `history` values for hot scripts. Each needs a before/after with `tests/bench/bench_ibd.sh` and the measurements above. Implemented and measured on 2026-12-11: **Zstd + `background_jobs = 6` is the only change that paid** (2,143 → 3,378 tx/s, ~+50 %); the rate limiter is harmful (it throttles flushes too; P50 42 s stalls) and the flush/compaction gate is **negative on a saturated single disk** (3,181 and 2,875 tx/s vs 3,378 without it: each 2 GiB flush keeps compaction closed long enough for L0 to reach 40-72 files). Both stay in the tree as opt-in and off by default, because the product must stay fast on a single disk. |
| AUD-199 | P1 | Exact SegWit bytes from a standalone source | `crates/el-rawtx/src/txbatch.rs` (`validate`), `crates/el-rawtx/src/lib.rs` (`verify_cached_tx`) | The txid and indexed Merkle proof authenticate non-witness transaction data, not the raw witness. The whole-block path verifies BIP141. The on-disk transaction cache does not distinguish witness-authenticated entries from standalone results. | Open. Document the distinction; `max` and `rawtx.path = "block"` avoid new standalone downloads. An index capable of authenticating the witness on the cheap path needs a separate measurement, cache provenance and a migration plan, not an unmeasured change to the disk schema. |
| AUD-191 | P3 | Tor file writes | `bin/e-lite/src/tor.rs` (`write_private`), `bin/e-lite/src/tls.rs` (`write_private`) | The Tor helper truncates the target in place and sets 0600 after `open`, so the file briefly has the umask mode and a crash leaves it truncated. It writes `torrc`, the pid file and Tor's `state`, none of them a key (the onion keys are written by Tor itself). The TLS helper with the same name writes a 0600 temporary file, syncs it and renames it. | Open: give Tor the TLS helper (one shared private-file writer). Low impact; found during the 2026-11-17 cleanup, not changed there because it changes behaviour. |

Wallet recovery validation: `tests/e2e/e2e_sparrow.py` also exposed a short
post-reorg `BUILDING` state returning `-32000` during reconfirmation. The
wallet read gate now waits for the live readiness transition only after
`READY` and only near tip. The initial-sync gate still rejects early reads.
Covered by `online_history_waits_only_for_the_live_ready_transition`.

## Residual risks and intentional limits

| ID | Sev. | Area | Risk | Current mitigation |
|---|---|---|---|---|
| AUD-010 | P1 | Electrum exposure | No client authentication; a non-loopback listener accepts any client that can reach the port, and TLS only encrypts the transport. | Loopback default, startup warning, optional TLS with certificate reload, per-client token bucket (200 req/s, burst 5000, on for every client), `max_clients`; use firewall/IP allowlist/SSH/VPN/Tor. Wallet-compatible authentication is not planned (Electrum has no standard auth). |
| AUD-011 | P1 | Core RPC | HTTP only, no TLS. Credentials/cookie traverse the connection in clear text. | Loopback default; LAN/WAN requires SSH/VPN; documented. |
| AUD-012 | P2 | External rawtx | A provider can withhold data; with the per-txid default it learns which txids a load touches (hidden among decoy wallets), with `preset = "max"` it learns block hashes. | Per-txid with decoy wallets or whole blocks only (`max`), random source order, Tor by default, validation against the index and cache; `use_tor = false` is an explicit opt-out. |
| AUD-013 | P2 | Silent payments | BIP352 scan key/indexer not implemented; only the opt-in gate exists. | Methods return an explicit error; feature not advertised. |
| AUD-014 | P2 | Snapshot | Import trusts a local operator-provided archive; no encryption/signature. The restore is renamed into place after the archive/index/manifest checks, but `--verify=full` runs the Core `verifychain` afterwards and cannot roll the target back. | Path/type validation, manifest, genesis/network/schema/tip/digest checks; `--verify=full` is an explicit post-restore check, and a failure means the directory is not validated. |
| AUD-140 | P2 | Snapshot export | `export-snapshot` needs the service stopped: it takes the database lock. | Accepted: online export is not planned (owner decision 2026-11-16). `docs/OPERATIONS.md` says to stop e-lite first. |
| AUD-015 | P2 | Electrum concurrency | One OS thread per client; a client can still consume CPU with expensive queries within its budget. | `max_clients`, read/write timeouts, 1 MiB request cap, per-client token bucket, 1,000 outpoint subscriptions. |
| AUD-090 | P2 | Cross-container sync | The per-user sync lock is a local file lock; two containers (for example Umbrel apps) with different mount namespaces do not see it and can still run two intensive syncs. | Documented in TUNING.md; a real fix needs a shared lock medium or an orchestrator-level policy. |
| AUD-017 | P3 | Docs drift | Historically `prune=550`, `lag 512`, snapshots and TLS claims appeared inconsistently. | Documentation rewritten in alpha.16; `AGENTS.md` and `scripts/check-docs.sh` enforce consistency. |
| AUD-040 | P3 | Fee estimate | `blockchain.estimatefee` returns a relayfee/mempool fallback instead of `-1` when Core has no estimate; the protocol allows `-1`. | Intentional compatibility choice: some wallets (Sparrow) treat `-1` as a send failure. Documented in `docs/FEATURES.md`; revisit if wallets handle `-1` correctly. |
| AUD-041 | P3 | Version negotiation | The spec says to close when client and server ranges do not intersect. e-lite instead downgrades to the newest implemented version at or below the client maximum, so a client asking for a future or skipped version (for example `1.5`, or a hypothetical `1.8`) is served the newest version below it. | Deliberate leniency for wallet compatibility; the negotiated version is returned so a compliant client adapts. Only a client maximum below 1.4 is refused. Tests cover the matrix; documented in `AGENTS.md`/`FEATURES.md`. Confirmed by the owner on 2026-11-16 (AUD-178 closed): `client_min` is not enforced; the reply carries the negotiated version, so a strict client can close. |

## Reviewed and considered correct

- Commit ordering: `txids.dat` fsync happens before the RocksDB batch that
  advances `committed_tip`; startup truncates extra txids and rejects short
  files.
- Undo/reorg: rewind is bounded by `reorg_window`; deeper reorgs fail loudly.
- Prune safety: manual prune requests are capped by committed tip, readers and
  Core's `tip - 288`; auto-prune requires explicit opt-in and a 224-block guard.
  The pre-prune barrier is `SyncWAL(true)`; it must succeed or the prune is
  skipped. The prune + SIGKILL recovery test verifies the full history.
- Merkle/TXID/witness: rawtx blocks are validated against indexed headers,
  merkle roots and witness commitments before use.
- Prune-gap repair: only verified cache/P2P/Esplora blocks by hash; no snapshot
  requirement.
- Adaptive tuning: one change per 30 s under a single `adapt_gate`, memory/disk
  guards take precedence, explicit knobs are locked, and cache growth requires
  measured prefetch pressure. The machine plan sets physical-core and disk
  defaults; the cache shrinks in 12.5 % steps with an explicit page-cache
  floor.
- `unsafe`: libc calls only, with checked return values: `statvfs`
  (`el-chain`, `tuning/machine.rs`, `diagnostics.rs`), `getrlimit` (`el-store`),
  `kill` (`core_supervisor.rs`, `tor.rs`), `flock`/`getuid` (`ibd_lock.rs`),
  `pipe`/`dup`/`dup2`/`close` for the log tee (`logging.rs`), `localtime_r`
  (`main.rs`) and `geteuid`. None in the index, the Electrum server or the
  external-fetch path.
- Untrusted input: `el-serve` has no `unwrap`/`expect`/`panic!` outside tests;
  request lines are capped (1 MiB), batches at 1000 items, pongs at 4 MiB per
  connection, outpoint candidates at 64.

## How to reproduce

```bash
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
tests/run-e2e.sh launch_core pruned_ibd regtest
```

For LXC/OOM checks:

```bash
dmesg -T | grep -i -E 'oom|killed process'
cat /sys/fs/cgroup/memory.max /sys/fs/cgroup/memory.current
curl -s http://127.0.0.1:55084/status | python3 -m json.tool | grep -A20 '"tuning"'
```
