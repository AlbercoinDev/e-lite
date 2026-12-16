# Command-line reference

Every configuration field can be set from the command line. Explicit flags are
convenience aliases; `--set section.key=value` is the universal escape hatch and
works for any TOML field, including arrays.

Precedence: config file → `--set` (in order) → explicit flags. Validation runs
after all overrides.

All options apply to every network (`regtest`, `signet`, `testnet4`, `mainnet`).
Values scale with the real hardware (RAM, CPUs, disk hint); the examples below
are just starting points.

## Commands

```text
init             validate network/genesis against Core and create the database
doctor           check config, Core, disk, ports, database and memory
doctor history <scripthash>
                 history entries and height range of one script (Electrum hash,
                 as a wallet error shows it); one point read, read-only, works
                 while e-lite runs
doctor history-top [N]
                 the N scripts with the most history entries (default 20); one
                 full read-only scan: minutes to an hour on mainnet
index            index the active chain (--no-follow stops at tip)
serve            serve Electrum from an already indexed database (works offline)
run              index and serve in one process; waits for Core RPC
status           print health (HTTP if running, database if stopped)
compact          rewrite every SST at the bottommost level with Zstd and drop
                 obsolete versions (stop e-lite first; needs free space)
core status      show the Core supervisor state and RPC reachability
core logs        print the last 50 lines of a Core launched by e-lite
onion show       show the Tor onion address, ports and managed-Tor state
onion reset      generate a new onion address (stop e-lite first)
cache status     size, limits and free space of the rawtx cache (the only
                 on-disk cache: verified transactions and repair blocks)
privacy check    validate privacy.toml and print the effective values, where
                 each comes from (preset, file, --set) and its range
                 (--json for scripts); never starts anything
cache clear      delete the rawtx cache (needs --yes; --dry-run previews it).
                 Never touches the index, Core, TLS or Tor; restart e-lite to
                 release the in-memory block cache as well
export-snapshot  print the canonical digest or write --output
                 (--with-core bundles the network's Core chain data with a
                 SHA-256 per file; index stored, Core gzip 3; --compress-level sets both)
export-identity  write the TLS identity (CA + leaf), the onion keys, decoy.key
                 and the three configuration files to --output (0600; private
                 keys, not encrypted; refuses while e-lite runs)
import-identity  restore them from --input; files that differ are kept unless
                 --yes; on a host with no config yet the archived config.toml
                 says where the data dir is (--data-dir still wins)
import-snapshot  restore --input into an empty target (staged, then renamed
                 after the archive/index/manifest checks pass)
                 (the recorded per-file hashes are always checked; --verify=full
                 then starts the restored Core and runs a bounded verifychain on
                 the target that is already in place -- a failure there does not
                 roll the restore back;
                 --expect-digest <hex> refuses an archive that is not yours)
version          print version
```

The one-shot commands (everything but `run`, `serve` and `index`) behave like
any Unix tool when their output is closed early: `e-lite status --json | head -1`
ends the command quietly by SIGPIPE (shell status 141). `run`, `serve` and
`index` ignore SIGPIPE: they keep running when the terminal goes away.

## Common options

| Flag | Meaning |
|---|---|
| `--config <path>` | TOML file (default `~/.config/e-lite/config.toml`) |
| `--public-servers <path>` | provider list (default: `public-servers.toml` next to the config) |
| `--network <name>` | `auto`, `regtest`, `signet`, `testnet4`, `mainnet` |
| `--data-dir <path>` | index directory (default `~/e-lite/<network>`) |
| `--core-rpc <url>` | Core RPC URL (HTTP; use SSH/VPN for WAN) |
| `--set core.require_loopback_rpc=true` | refuse a non-loopback Core RPC endpoint |
| `--rpc-user`, `--rpc-password`, `--cookie-file` | Core credentials |
| `--core-datadir <path>`, `--set core.blocks_dir=<path>` | Core datadir (default `<data-dir>/bitcoin`) / block files |
| `--set index.block_source=<src>` | `auto`, `rpc`, `files` |
| `--manage <mode>` | `external`, `auto`, `managed` |
| `--prune-mib <n>` | `1` manual (default), `0` full, `>=550` auto + opt-in |
| `--output <path>` | file written by `export-snapshot` / `export-identity` |
| `--input <path>` | file read by `import-snapshot` / `import-identity` |
| `--with-core`, `--no-hash-files`, `--compress-level <n>` | export-snapshot: bundle the Core chain data (`blocks/`, `chainstate/`, `indexes/` only; never wallets, keys or `bitcoin.conf`), with a SHA-256 per file unless `--no-hash-files` (gzip: index 0, Core 3; the flag sets both) |
| `--verify [basic\|full]` | import-snapshot: recorded per-file sizes/hashes are always checked; `full` additionally starts the restored Core and runs `verifychain`. That full check runs after the restore has been renamed into place, so a failure does not roll it back |
| `--expect-digest <hex>` | import-snapshot: refuse unless the recomputed index digest equals the `logical_snapshot_hash` printed by your export |
| `--yes`, `-y` | onion reset / cache clear: do not ask for confirmation (required by `cache clear`) |
| `--dry-run` | cache clear: report what would be removed and delete nothing |
| `--json` | machine-readable output (`status`, `cache status`, `cache clear`) |
| `--set pruning.min_free_gib=<n>`, `--set pruning.critical_free_gib=<n>` | disk guards |
| `--listen <addr>`, `--metrics <addr>` | Electrum plain / metrics listeners |
| `--no-tls` | disable Electrum TLS (on by default) |
| `--tls-listen <addr>`, `--set server.tls_cert=<path>`, `--set server.tls_key=<path>` | TLS listener and PEM files |
| `--allow-mainnet` | required for mainnet |
| `--set <key=value>` | override any TOML field |
| `--help`, `--version` | usage, or the version |
| `--core-arg <arg>` | extra bitcoind argument, appended to `[core] extra_args` (repeatable) |
| `--no-tor`, `--no-rawtx-tor`, `--allow-clearnet` | no managed Tor; direct external fetches; clearnet allowed |
| `--no-supervise`, `--no-follow`, `--no-log-file` | one process; stop when caught up (`index`); no application log |
| `--allow-auto-prune`, `--allow-low-memory`, `--purge`, `--log-level <level>` | explicit permissions and logging |

## Tuning and performance

| Option | TOML field | Default |
|---|---|---|
| `--set index.profile=<name>` | `index.profile` | `auto` |
| `--set index.adaptive=true` / `--set index.adaptive=false` | `index.adaptive` | `true` |
| `--set index.readers=<n>` | `index.readers` | `0` (profile/auto) |
| `--set index.cache_mib=<n>` | `index.cache_mib` | `0` (auto; explicit = maximum) |
| `--set index.write_buffer_mib=<n>` | `index.write_buffer_mib` | `0` (effective/16, 512 MiB..2 GiB) |
| `--set index.memory_reserve_mib=<n>` | `index.memory_reserve_mib` | `0` (clamp(effective/8, 2-4 GiB)) |
| `--set index.memory_fraction=<f>` | `index.memory_fraction` | `0` (0.75 of **effective** RAM) |
| `--allow-low-memory` | `index.allow_low_memory` | `false` (unsupported; CI/regtest only) |
| `--set index.background_jobs=<n>` | `index.background_jobs` | `0` (profile, capped by CPUs; an explicit value is not capped) |
| `--set index.write_buffers=<n>` | `index.write_buffers` | `0` (2 at 2 GiB RAM or less, else 3; max 8) |
| `--set index.compression=<lz4\|zstd>` | `index.compression` | `lz4` above the bottommost level (always Zstd there) |
| `--set index.compaction_rate_mib=<n>` | `index.compaction_rate_mib` | `0` (off; auto-tuned flush+compaction limiter) |
| `--set index.bytes_per_sync_mib=<n>` | `index.bytes_per_sync_mib` | `0` (1 MiB) |
| `--set index.compaction_gate=true` | `index.compaction_gate` | `false` |
| `--set index.level0_trigger=<n>` | `index.level0_trigger` | `0` (4 files) |
| `--set index.level_multiplier=<f>` | `index.level_multiplier` | `0` (10) |
| `--set index.target_file_size_mib=<n>` | `index.target_file_size_mib` | `0` (256 MiB) |
| `--set index.max_bytes_for_level_base_mib=<n>` | `index.max_bytes_for_level_base_mib` | `0` (512 MiB) |
| `--set index.compaction_style=<leveled\|universal>` | `index.compaction_style` | `leveled` |
| `--set index.universal_max_size_amp_percent=<n>` | `index.universal_max_size_amp_percent` | `0` (200) |
| `--set index.commit_interval_ms=<n>` | `index.commit_interval_ms` | `0` (profile; 500..30000) |
| `--set index.commit_sync=<mode>` | `index.commit_sync` | `auto` (`txids` in bulk, `always` live) |
| `--set index.prefetch_blocks=<n>` | `index.prefetch_blocks` | `0` (auto; >0 caps the window) |
| `--set index.max_open_files=<n>` | `index.max_open_files` | `0` (8192; 2048/4096 for 8-16 GB) |
| `--set index.batch_blocks=<n>` | `index.batch_blocks` | `256`/profile, capped at 512 |
| `--set index.reorg_window=<n>` | `index.reorg_window` | `288` |
| `--set index.milestone_blocks=<n>` | `index.milestone_blocks` | `10000` |
| `--set index.milestone_seconds=<n>` | `index.milestone_seconds` | `21600` |

`auto` uses the disk `rotational` hint. Virtual disks and some RAID/USB devices
report it incorrectly; set `--set index.profile=ssd` or `--set index.profile=nvme` when you know the
real hardware.

Explicit readers/commit values lock that knob. `cache_mib` is a **maximum**: the
memory policy can lower it for safety and grow back up to it. The automatic
plan is fitted to `MemAvailable`, not to installed RAM: 8 GiB machines get about
2 GiB of cache, 16 GiB about 4 GiB and 32 GiB up to 8 GiB, always subject to
what the OS has free. See [`TUNING.md`](TUNING.md#memory-budget-fitted-to-available-ram).

### Examples

Normal PC with NVMe and 16-32 GiB RAM:

```bash
e-lite run --network mainnet --allow-mainnet --set index.profile=nvme
```

Normal PC with SATA SSD:

```bash
e-lite run --network mainnet --allow-mainnet --set index.profile=ssd
```

Laptop/HDD or a disk that reports `rotational=1`:

```bash
e-lite run --network signet --set index.profile=hdd
```

Low-RAM machine or container (1-4 GiB):

```bash
e-lite run --network signet --set index.profile=hdd \
  --set index.cache_mib=256 --set index.write_buffer_mib=128 --set index.background_jobs=2
```

Fixed values, no controller:

```bash
e-lite run --network mainnet --allow-mainnet \
  --set index.profile=ssd --set index.adaptive=false --set index.readers=4 --set index.cache_mib=1024 --set index.commit_interval_ms=3000
```

Snapshot backup of one network, restored on another host (run per network;
stop e-lite and Core first — the export refuses otherwise):

```bash
e-lite export-snapshot --network mainnet --allow-mainnet \
  --output /backups/full-mainnet-<tip>.tar.gz --with-core

e-lite import-snapshot --network mainnet --allow-mainnet \
  --data-dir ~/e-lite/mainnet --input /backups/full-mainnet-<tip>.tar.gz \
  --verify=full --expect-digest <logical_snapshot_hash from the export>
```

## Pruning and Core

| Option | TOML field | Default |
|---|---|---|
| `--set pruning.max_core_lag_blocks=<n>` | `pruning.max_core_lag_blocks` | `192` (auto-prune only) |
| `--set pruning.max_bulk_lag_gib=<n>` | `pruning.max_bulk_lag_gib` | `30` |
| `--set pruning.pause_core_during_bulk=true` | `pruning.pause_core_during_bulk` | `true` |
| `--set pruning.pause_core_during_bulk=false` | same | disable the full bulk pause |
| `--set pruning.core_resume_ahead_gib=<n>` | `pruning.core_resume_ahead_gib` | `7` |
| `--set pruning.prune_defer_free_gib=<n>` | `pruning.prune_defer_free_gib` | `20` |
| `--set pruning.min_gain_blocks=<n>` | `pruning.min_gain_blocks` | `5000` |
| `--set pruning.min_gain_live_blocks=<n>` | once fully synced, prune every N safe blocks (0 = `min_gain_blocks`) | `144` |
| `--set pruning.min_free_gib=<n>` | `pruning.min_free_gib` (pause Core downloads below it) | `10` |
| `--set pruning.critical_free_gib=<n>` | `pruning.critical_free_gib` (pause indexing below it) | `1` |
| `--set pruning.prune_interval_seconds=<n>` | `pruning.prune_interval_seconds` | `30` |
| `--set pruning.poll_seconds=<n>` | `pruning.poll_seconds` | `10` |
| `--set pruning.repair_max_gap_blocks=<n>` | `pruning.repair_max_gap_blocks` | `2048` |
| `--allow-auto-prune` | `pruning.allow_auto_prune` | `false` |
| `--core-arg <arg>` | `core.extra_args` (appended) | none |
| `--set core.io_priority=<0-7>` | `core.io_priority` | unset (opt-in ionice) |
| `--set core.stop_on_exit=true` / `--set core.stop_on_exit=false` | `core.stop_on_exit` | `true` |
| `--set core.restart=true` / `--set core.restart=false` | `core.restart` | `true` |

By default (`pause_core_during_bulk = true`), a long bulk catch-up pauses
Core's P2P when the unindexed backlog reaches `max_bulk_lag_gib` (30 GiB) and
resumes it at `core_resume_ahead_gib` (7 GiB). The backlog is
`lag_blocks × avg_block_bytes`, so the threshold means the same disk footprint
at 100k and at 800k; blocks are not comparable across heights.
`max_bulk_lag_gib` must be at least 1.

`commit_sync = auto` relaxes the RocksDB fsync during bulk/IBD (`txids.dat` is
still fsynced, so a crash only reindexes the last interval) and returns to
strict `sync=true` when live. Use `always` or `txids` to force a policy.

Normal pruning keeps a 20 GiB free-space margin by default
(`prune_defer_free_gib = 20`); the 5k-block gain and 30 s interval still apply.
Low disk bypasses the deferral.
Set a positive value to defer normal pruning on a large disk.

Low-RAM Core example:

```bash
e-lite run --network mainnet --allow-mainnet \
  --core-arg=-dbcache=128 --core-arg=-maxmempool=64
```

## Rawtx, server and TLS

| Option | TOML field | Default |
|---|---|---|
| `--set server.max_clients=<n>` | `server.max_clients` | `32` |
| `--set server.rate_limit=<n>` | `server.rate_limit` | `200` for every client; `0` disables |
| `--set server.rate_burst=<n>` | `server.rate_burst` | `5000` |
| `--set server.banner_file=<path>` | `server.banner_file` | built-in templates |
| `--set rawtx.p2p_peers=<a,b>` | `rawtx.p2p_peers` | discovered from Core |
| `--set rawtx.use_p2p=false` | `rawtx.use_p2p=false` | enabled |
| `--set rawtx.use_esplora=false` | `rawtx.use_esplora=false` | enabled |
| `--set rawtx.decoys=<n>` | `rawtx.decoys` | `1` per wallet load, served one at a time in the background |
| `--set rawtx.cache_mib=<n>` | `rawtx.cache_mib` | `256` |
| `--set rawtx.cache_dir=<path>` | `rawtx.cache_dir` | `<data-dir>/rawtx-cache`; tmpfs keeps it off disk |
| `--set rawtx.tor_socks=<addr>` | `rawtx.tor_socks` | `127.0.0.1:9050` |
| `--allow-clearnet` | `rawtx.allow_clearnet` | `false` |
| `--no-rawtx-tor` / `--set rawtx.use_tor=true` | `rawtx.use_tor`: fetch wallet data directly (no Tor; your IP is visible) or through Tor | `true` |
| `--set rawtx.tor_fallback_clearnet=true` | use clearnet when Tor fails (exposes your IP to the provider) | `false` |
| `--set rawtx.prefetch=false` | disable the background history prefetch (on by default; it owes decoys like a wallet request) | `true` |
| `--plain-lan` / `--set server.plain_lan=true` | plain Electrum on `0.0.0.0` | `false` |
| `--set server.advertise_electrumx_compat=true` | `server.version` banner `e-lite X (electrumx-compatible)`, so Sparrow uses JSON-RPC batches; hot-reloadable | `false` |
| `--set core.network=auto\|private\|clearnet` | P2P networks of a Core started by e-lite | `auto` |
| `--set core.private_broadcast=true` | broadcast wallet transactions over short-lived Tor/I2P connections (experimental in Core) | `false` |
| `--set core.i2p_sam=auto\|host:port` , `--set core.cjdns=true` | extra private networks for Core | `auto`, `false` |
| `--set rawtx.request_timeout_seconds=<n>` | per-provider block timeout, direct (clearnet) | `8` |
| `--set rawtx.tor_request_timeout_seconds=<n>` | absolute per-attempt budget through Tor (new circuit + whole block) | `60` |
| `--set rawtx.provider_cooldown_seconds=<n>` | cool down a failed provider (Tor or direct) | `300` |
| `--set rawtx.max_parallel_fetches=<n>` | concurrent external block downloads | `16` |
| `--set rawtx.path=auto\|tx\|block` | how a pruned transaction is resolved: race the block (auto), txid first (tx) or block only | `auto` |
| `--set rawtx.wallet_deadline_seconds=<n>` | total per wallet request (queue + network), 3-300 | `45` |
| `--set rawtx.txid_attempt_seconds=<n>` | replace a per-txid provider that misses this | `3` |
| `--set rawtx.txid_race=<bool>` | in `auto`, give the per-txid path only 2.5 s before the block starts | `false` |
| `--set rawtx.decoy_sessions=same_round\|background` | decoy wallets in the same round or one in the background | `same_round` |
| `--set rawtx.sessions_total=<n>` | concurrent per-txid sessions | `16` |
| `--set rawtx.jitter_ms=<n>` | random delay before a session (0-250) | `50` |
| `--set rawtx.prefetch_history_blocks=<n>` | blocks queued per history response; 0 = auto (block mode prefetches, per-txid mode on demand) | `0` |
| `--set rawtx.p2p_blocks_per_peer=<n>` | blocks in flight with one P2P peer | `3` |
| `--set rawtx.provider_quota=<n>` | long-term per-provider quota as a multiple of the fair share; 0 disables rotation | `1.5` |
| `--set rawtx.tor_streams=<n>` | open Tor streams at once: each race attempt, Electrum session and Esplora-tx request holds one while connected | `8` |
| `--set rawtx.privacy_file=<path>` | `privacy.toml` location (empty: next to config.toml) | empty |
| `--set privacy.<section>.<key>=<v>` | override one `privacy.toml` value for this run (range-checked, see `docs/PRIVACY-TUNING.md`) | — |
| `--set rawtx.p2p_timeout_seconds=<n>` | P2P connect/handshake/block timeout | `8` |
| `--set public_servers.require_ready=false` | start without a ready provider | `true` |
| `--set public_servers.probe_timeout_seconds=<n>` | per-provider probe timeout (parallel probe; Tor attempts get at least `rawtx.tor_request_timeout_seconds`) | `5` |
| `--set public_servers.ready_timeout_seconds=<n>` | one readiness round before it is logged and retried | `60` |
| `--set public_servers.open_without_provider=true` | pruned Core: open Electrum with local data after `ready_timeout_seconds` if no provider answered | `false` |
| `--set rawtx.enabled=false` | `rawtx.enabled=false` | enabled |
| `--no-tls` | `server.tls` | `true` |
| `--tls-listen <addr>` | `server.tls_listen` | host of `listen` + network TLS port |
| `--set server.tls_cert=<path>`, `--set server.tls_key=<path>` | `server.tls_cert`, `server.tls_key` | auto-generated local CA + leaf |
| `--set server.tls_auto_cert=false` | `server.tls_auto_cert` | `true` |

### Wallet request budgets

- A per-txid **round** asks up to 3 servers; a provider that misses
  `txid_attempt_seconds` (3 s) is replaced. If the round fails and the wallet
  still has time, up to 3 rounds run two seconds apart (up to nine servers).
- `auto` gives the per-txid path a head start of twice `txid_attempt_seconds`
  (6 s) before starting a block, and only while enough distinct operators
  qualify; `txid_race = true` shortens that to 2.5 s. A block download already
  in flight for the same block is joined immediately, and if the txid routes
  do not qualify the block starts at once.
- A wallet request gets **45 s** total (`wallet_deadline_seconds`, queue plus
  network). The block gets up to 20 s of network once it has a slot; a failed
  block is remembered for 10 s and retried inside the deadline. Waiters on the
  same transaction or block share one job, each with its own deadline, and the
  first verified answer wins.
- The batch size per server is **adaptive**: 50 by default and halved (down to
  2) when a provider closes the connection.
- Decoy wallets use a quarter of the session slots; real sessions go first.

## Listener defaults per network

Empty values are filled from the active network, so several e-lite instances
(one per chain) can run at once:

| Network | Plain | TLS | Metrics (loopback) | Default data dir | Default Core datadir |
|---|---:|---:|---:|---|---|
| mainnet | 55011 | 55022 | 55084 | `~/e-lite/mainnet` | `~/e-lite/mainnet/bitcoin` |
| testnet4 | 55111 | 55122 | 55184 | `~/e-lite/testnet4` | `~/e-lite/testnet4/bitcoin` |
| signet | 55211 | 55222 | 55284 | `~/e-lite/signet` | `~/e-lite/signet/bitcoin` |
| regtest | 55311 | 55322 | 55384 | `~/e-lite/regtest` | `~/e-lite/regtest/bitcoin` |

By default TLS binds `0.0.0.0` and the plain listener `127.0.0.1` (wallets on
this host and the onion service). `--plain-lan` / `[server] plain_lan = true`
puts plain on `0.0.0.0` too. An explicit `listen` is used as given and the TLS
listener then copies its host, so `[server] listen = "127.0.0.1:55011"` keeps
TLS on loopback. With TLS disabled (`tls = false`/`--no-tls`) and no explicit
`listen`, plain binds `0.0.0.0`; set both if you want a local-only plain
service. `--listen`,
`--tls-listen` and `--metrics` override the ports.

Neither TLS nor Tor authenticates the wallet: the rate limiter is a throttle,
not access control. Restrict access with a firewall, SSH/VPN or the onion.

The default data directory only applies to new installs. An existing
`~/.local/share/e-lite/<network>` is still used until it is moved. A single
legacy Core datadir (`~/.bitcoin` or `~/e-lite/bitcoin`) with chain data is
detected automatically; if two candidates exist, set `[core] core_datadir`
explicitly. Each network must use its own Core datadir: Bitcoin Core cannot
serve two chains from the same datadir at once.

Requests above `server.rate_limit` **wait for the next token** instead of
returning an error, so a wallet's initial gap scan is not aborted.

## Tor and onion

| Option | TOML field | Default |
|---|---|---|
| `--set tor.mode=<mode>` | `tor.mode` | `managed` |
| `--no-tor` | `tor.mode=off` | — |
| `--set tor.plain=true` / `--set tor.plain=false` | `tor.plain` | `true` |
| `--set tor.tls=true` / `--set tor.tls=false` | `tor.tls` | `true` |
| `--set tor.tls_auto_cert=true` / `--set tor.tls_auto_cert=false` | `tor.tls_auto_cert` | `true` |
| `--set tor.onion_port=<n>` | `tor.onion_port` | `0` (same as `server.listen`) |
| `--set tor.onion_tls_port=<n>` | `tor.onion_tls_port` | `0` (same as `server.tls_listen`) |
| `--set tor.socks_port=<n>` | `tor.socks_port` | `0` (per-network: 9050 mainnet, 55150/55250/55350; then 19050+) |
| `--set tor.binary=<path>` | `tor.binary` | installer bundle, then PATH |
| `--set tor.target_plain=<addr>` | `tor.target_plain` | `server.listen` (wildcard mapped to loopback) |
| `--set tor.target_tls=<addr>` | `tor.target_tls` | `server.tls_listen` (wildcard mapped to loopback) |

`mode = managed` starts e-lite's own Tor and publishes Electrum as an onion
service. `--set rawtx.tor_socks=<addr>` (in the previous table) remains the rawtx proxy;
the managed Tor overrides it only when it is unset or still the default
`127.0.0.1:9050`.

```bash
e-lite onion show  --network mainnet --allow-mainnet
e-lite onion reset --network mainnet --allow-mainnet --yes
e-lite onion reset --network mainnet --allow-mainnet --yes --purge   # delete instead of onion.prev
e-lite run --network mainnet --allow-mainnet --no-tor
```

See [`TOR.md`](TOR.md) for installation, ports, the generated TLS certificate (local CA + leaf),
reset semantics and security.

## Rawtx cache maintenance (`cache`)

The rawtx cache is the **only** memoised data e-lite keeps on disk: verified
transactions with their merkle branch (`tx/<xx>/<txid>.tx`) and whole validated
blocks kept for prune-gap repair (`*.blk`). It lives in
`<data-dir>/rawtx-cache` unless `[rawtx] cache_dir` points elsewhere (tmpfs is a
supported choice), and it is bounded by `[rawtx] cache_mib` (256 MiB: a quarter
for whole blocks, 1-64 MiB, the rest for transactions).

```bash
e-lite cache status [--json] [--network <n>]
e-lite cache clear  [--yes] [--dry-run] [--json] [--network <n>]
```

- `status` prints the directory, the files/bytes held, the configured limits and
  the free space of that filesystem. The directory walk is explicit (it is the
  only command that reads the cache on demand).
- `clear` deletes **only** regular `*.blk` files in the cache root and `*.tx`
  files under a two-hex `tx/<xx>/` shard. Empty shards are removed; anything
  else is reported as skipped and left in place. Without `--yes` it only says
  what it would delete; `--dry-run` does the same explicitly.
- It refuses (non-zero exit, nothing deleted) when the resolved path is the data
  directory, contains it, is a filesystem root, holds a RocksDB `CURRENT`, or
  is/contains `index/`, `bitcoin/`, `tls/` or `tor/`. The index, Core's datadir,
  the TLS identity and the onion keys are never touched.
- It works with the daemon running (a vanished file is a cache miss), but the
  in-memory block cache is only released by restarting e-lite.
- It does not need Core: `network = auto` resolves from the existing data
  directories; pass `--network` when several exist.

JSON contract (used by the Umbrel app):

```json
{"network":"mainnet","path":"/data/networks/mainnet/e-lite/rawtx-cache",
 "enabled":true,"capacity_bytes":268435456,
 "blocks":{"files":3,"bytes":2097152,"limit_bytes":67108864},
 "txs":{"files":812,"bytes":4308992,"limit_bytes":201326592},
 "total":{"files":815,"bytes":6406144},"skipped":0,"free_bytes":13316915200}
```

`clear --yes --json` returns `removed` and `remaining` (same shape as `total`),
`skipped` and `free_bytes_before`/`free_bytes_after`.

## Wallet banner

`server.banner` returns a dynamic banner. Built-in templates show `INDEXING`
with height/percent/bar/ETA, or `READY`/`FULLY SYNCED` with the Electrum
endpoints. A wallet that prefixes its own label (Sparrow prints
`Server Banner: `) gets a clean layout because both built-in templates start
with a blank line:

```text
Server Banner:
==================================================
   e-lite (Electrum-Lite)
   FULLY SYNCED · mainnet
   height 976,591 / 976,591  (100.0%)
   Electrum 0.0.0.0:55011 · SSL 0.0.0.0:55022
   Wallet ready to use. Enjoy and be careful.
==================================================
```

The `INDEXING` banner has no box; version, state and network are one per line
and it ends with `Be patient my friend...`.

Set `--set server.banner_file=<path>` (or `[server] banner_file`) to customize:

- the file is created with the default template if it does not exist;
- a relative path is resolved inside the network `data-dir`;
- `[indexing]` and `[ready]` sections are used for each state;
- a file without sections is used for both;
- placeholders: `{version}`, `{network}`, `{state}`, `{height}`, `{headers}`,
  `{percent}`, `{bar}`, `{core_height}`, `{core_percent}`, `{lag}`,
  `{blocks_per_sec}`, `{tx_per_sec}`, `{eta}`, `{prune}`, `{pruneheight}`,
  `{listen}`, `{tls}`, `{log_file}`, `{uptime}`, `{ready}`, `{ready_note}`;
- the file is read on each `server.banner` request (max 32 KiB), so edits apply
  without restart; wallets that cache the banner may need to reconnect.

The protocol has no banner push: the authoritative readiness signal is the log
line (`READY`/`FULLY SYNCED`), `/status` and `e-lite status`.

## Performance environment variables

These are escape hatches for measurements, not normal configuration:

| Variable | Effect |
|---|---|
| `E_LITE_NO_SYNC_LOCK=1` | Allow two intensive syncs at once (not recommended) |
| `E_LITE_NO_SUPERVISE=1` | Run `run`/`serve`/`index` as a single process, without the automatic restart after a fatal error (same as `--no-supervise`) |
| `E_LITE_ALLOW_LOW_MEMORY=1` | Bypass the RAM preflight (CI only) |

`/status` exposes the new diagnostics:

- `pipeline.prepared/applied/discarded`: work prepared by readers versus blocks
  actually applied. `discarded` is the in-flight window of the last 512-block
  checkpoint, not one window per 10 s.
- `tor.managed/socks_port/control_port`: effective SOCKS address for external
  requests. `control_port` is always `0`; e-lite does not create one.
- `rocksdb.properties_ok`: `false` means a zero in that block is unknown, not
  empty. `rocksdb.block_cache_bytes` is the real bytes charged to the shared
  cache, read once (with a shared cache every family reports the whole-cache
  usage, so it is not summed; expected ≈ the memory plan's cache capacity).
  `rocksdb.level0_files` is the summed
  level-0 file count: growing `l0` with `running_compactions = 1` is the
  flush/compaction stall signal. `rocksdb.cf` breaks pending compaction,
  memtables, SST and table readers down by column family.
- `machine`: the detected CPU (physical/logical/effective/SMT/quota), memory
  (reserve, page-cache floor), disk class and the resulting knobs. Explicit
  config values are reflected in `plan`. `plan.max_group_bytes` is the raw-byte
  bound for a bulk commit group.
- `tuning.commit_cycle_ms`: real start-to-start commit interval between **full**
  commit groups. Boundary/shutdown partials are excluded from the EWMA and the
  cycle. `tuning.commit_last_*` exposes the last full group: `ms`, `cycle_ms`,
  `blocks`, `txs`, `bytes`, `txids_us`, `db_us` and `reason`
  (1 blocks, 2 txs, 3 bytes, 4 time, 5 boundary, 6 shutdown).
- `commit_breakdown_us.txids_append_fsync` and `rocksdb_write`: separate the
  flat-file fsync from the RocksDB write.
- `scheduler`: `backlog_bytes` (`lag × average raw block size`),
  `avg_block_bytes`, `high_bytes`, `low_bytes`, `phase` (`indexing` while Core
  downloads, `draining` while Core is paused), `phase_blocks` and
  `phase_elapsed_ms`.
- `tuning.prefetch_p50_ms`, `prefetch_p95_ms`, `prefetch_max_ms`,
  `wait_p50_ms` and `wait_p95_ms`: the cache controller uses p95, not the
  tail-dominated EWMA.

## Logging

| Option | TOML field | Default |
|---|---|---|
| `--set logging.file=<path>` | `logging.file` | `<data-dir>/e-lite.log` |
| `--set logging.max_mib=<n>` | `logging.max_mib` | `16` (0 disables rotation) |
| `--log-level <level>` | `logging.level` | `debug` (alpha; stable: `info`) |
| `--no-log-file` | — | logging enabled |
| `--no-supervise` | `[safety] supervise = false` (`E_LITE_NO_SUPERVISE=1`) | automatic restart enabled |

`logging.level` selects how much extra detail is logged:
`info` < `debug` < `trace`. The historical `[e-lite]` lines are INFO and are
always printed with an unchanged format; the extra detail prints as
`[e-lite] debug:` / `[e-lite] trace:` lines and the level is hot-reloadable
(SIGUSR1) like the other hot fields.

- `debug`: per-family RocksDB counters (`rocksdb-cf`), per-level file counts
  (`rocksdb-levels`), live RocksDB statistics with cache hit ratio and
  WAL-sync latency (`rocksdb-stats`), Linux I/O pressure and the ZFS ARC hit
  rate next to every memory sample (`io-pressure`), the cache controller's
  decision with its inputs (`cache-controller`), the byte-window arithmetic
  at every scheduler phase change (`scheduler:`) and the wallet-session
  diagnostics (`wallet:`, `wallet session:` — counts and milliseconds only,
  never a hash, script or txid).
- `trace`: additionally one line per commit group with its txids/db split.

The file receives exactly the same lines as the console (stdout + stderr),
including progress, milestones, tuning and TLS messages. Rotation keeps one
backup (`e-lite.log.1`) and the file mode is `0640`. Logs are per network because
the default path lives in the network data directory. `e-lite core logs` still
shows Core's own log.

## Retired flags (use `--set`)

Since 0.1.0-alpha.29.19.0 the command line keeps only the options of daily
use (`e-lite --help`); every other setting is a config key, set in
`config.toml` or with `--set section.key=value`. The old flags below still
work for now: each one acts exactly like its `--set` in the same position
(so a later `--set` of the same key wins) and prints one line naming the
replacement. Their removal is scheduled and still pending (the original
"two releases after 29.19.0" target has passed); see
[`ROADMAP.md`](ROADMAP.md#cleanup-scheduled).

| Old flag | Use instead |
|---|---|
| `--blocks-dir <v>` | `--set core.blocks_dir=<v>` |
| `--block-source <v>` | `--set index.block_source=<v>` |
| `--tls-cert <v>` | `--set server.tls_cert=<v>` |
| `--tls-key <v>` | `--set server.tls_key=<v>` |
| `--profile <v>` | `--set index.profile=<v>` |
| `--commit-sync <v>` | `--set index.commit_sync=<v>` |
| `--scheduler <v>` | accepted and ignored: the setting was removed |
| `--banner-file <v>` | `--set server.banner_file=<v>` |
| `--tor-socks <v>` | `--set rawtx.tor_socks=<v>` |
| `--tor-mode <v>` | `--set tor.mode=<v>` |
| `--tor-binary <v>` | `--set tor.binary=<v>` |
| `--tor-target-plain <v>` | `--set tor.target_plain=<v>` |
| `--tor-target-tls <v>` | `--set tor.target_tls=<v>` |
| `--log-file <v>` | `--set logging.file=<v>` |
| `--readers <v>` | `--set index.readers=<v>` |
| `--bulk-readers <v>` | `--set index.readers=<v>` |
| `--batch <v>` | `--set index.batch_blocks=<v>` |
| `--reorg-window <v>` | `--set index.reorg_window=<v>` |
| `--min-free-gib <v>` | `--set pruning.min_free_gib=<v>` |
| `--cache-mib <v>` | `--set index.cache_mib=<v>` |
| `--commit-interval-ms <v>` | `--set index.commit_interval_ms=<v>` |
| `--prefetch-blocks <v>` | `--set index.prefetch_blocks=<v>` |
| `--write-buffer-mib <v>` | `--set index.write_buffer_mib=<v>` |
| `--prefetch-deadline-ms <v>` | accepted and ignored: the setting was removed |
| `--max-open-files <v>` | `--set index.max_open_files=<v>` |
| `--memory-reserve-mib <v>` | `--set index.memory_reserve_mib=<v>` |
| `--memory-fraction <v>` | `--set index.memory_fraction=<v>` |
| `--background-jobs <v>` | `--set index.background_jobs=<v>` |
| `--milestone-blocks <v>` | `--set index.milestone_blocks=<v>` |
| `--milestone-seconds <v>` | `--set index.milestone_seconds=<v>` |
| `--max-core-lag-blocks <v>` | `--set pruning.max_core_lag_blocks=<v>` |
| `--max-bulk-lag-blocks <v>` | accepted and ignored: the setting was removed |
| `--max-bulk-lag-gib <v>` | `--set pruning.max_bulk_lag_gib=<v>` |
| `--core-resume-ahead-blocks <v>` | accepted and ignored: the setting was removed |
| `--core-resume-ahead-gib <v>` | `--set pruning.core_resume_ahead_gib=<v>` |
| `--prune-defer-free-gib <v>` | `--set pruning.prune_defer_free_gib=<v>` |
| `--min-gain-blocks <v>` | `--set pruning.min_gain_blocks=<v>` |
| `--prune-interval-seconds <v>` | `--set pruning.prune_interval_seconds=<v>` |
| `--poll-seconds <v>` | `--set pruning.poll_seconds=<v>` |
| `--repair-max-gap-blocks <v>` | `--set pruning.repair_max_gap_blocks=<v>` |
| `--critical-free-gib <v>` | `--set pruning.critical_free_gib=<v>` |
| `--max-clients <v>` | `--set server.max_clients=<v>` |
| `--core-io-priority <v>` | `--set core.io_priority=<v>` |
| `--core-cgroup-io-weight <v>` | accepted and ignored: the setting was removed |
| `--decoys <v>` | `--set rawtx.decoys=<v>` |
| `--rawtx-cache-mib <v>` | `--set rawtx.cache_mib=<v>` |
| `--tor-onion-port <v>` | `--set tor.onion_port=<v>` |
| `--tor-onion-tls-port <v>` | `--set tor.onion_tls_port=<v>` |
| `--tor-socks-port <v>` | `--set tor.socks_port=<v>` |
| `--log-max-mib <v>` | `--set logging.max_mib=<v>` |
| `--p2p-peers <a,b>` | `--set 'rawtx.p2p_peers=["a","b"]'` |
| `--tls` | `--set server.tls=true` |
| `--adaptive-memtables` | accepted and ignored: the setting was removed |
| `--no-adaptive-memtables` | accepted and ignored: the setting was removed |
| `--pause-core-during-bulk` | `--set pruning.pause_core_during_bulk=true` |
| `--no-pause-core-during-bulk` | `--set pruning.pause_core_during_bulk=false` |
| `--tor-plain` | `--set tor.plain=true` |
| `--no-tor-plain` | `--set tor.plain=false` |
| `--tor-tls` | `--set tor.tls=true` |
| `--no-tor-tls` | `--set tor.tls=false` |
| `--tor-auto-cert` | `--set tor.tls_auto_cert=true` |
| `--no-tor-auto-cert` | `--set tor.tls_auto_cert=false` |
| `--adaptive` | `--set index.adaptive=true` |
| `--no-adaptive` | `--set index.adaptive=false` |
| `--no-p2p` | `--set rawtx.use_p2p=false` |
| `--no-esplora` | `--set rawtx.use_esplora=false` |
| `--stop-on-exit` | `--set core.stop_on_exit=true` |
| `--no-stop-on-exit` | `--set core.stop_on_exit=false` |
| `--restart` | `--set core.restart=true` |
| `--no-restart` | `--set core.restart=false` |
| `--rawtx-tor` | `--set rawtx.use_tor=true` |
| `--no-rawtx` | `--set rawtx.enabled=false` |

## `--set` examples

```bash
# Any tuning field
e-lite run --set index.profile=nvme --set index.cache_mib=4096

# Arrays and nested values (TOML syntax)
e-lite run --set 'rawtx.p2p_peers=["203.0.113.10:8333","[2001:db8::1]:8333"]'
e-lite run --set 'core.extra_args=["-dbcache=256","-maxmempool=128"]'

# Pruning and server fields
e-lite run --set pruning.max_bulk_lag_gib=40 --set pruning.core_resume_ahead_gib=10
e-lite serve --set server.max_clients=64
```

Bare words are treated as strings (`--set index.profile=ssd`); `true`, numbers
and TOML arrays are parsed as TOML.

## Progress output

`run`/`index` print a line after each commit with:

- indexed height and percentage of Core's `headers`;
- Core blocks/headers and percentage, plus verification progress during IBD;
- lag, blocks/s, tx/s, elapsed time and read/decode/prefetch/wait/apply/commit
  metrics, plus `commit/blk`;
- `phase X b/s` is the average since the phase changed (the whole session if
  it never changes). `recent` is the rate over the last 60 s of full commit
  groups — the honest "right now" — and `eta` is `lag / recent` when caught
  up is still ahead;
- a milestone line every `milestone_blocks` or `milestone_seconds` (whichever
  happens first) with interval throughput and disk usage for e-lite and Core.

The percentage never rounds up to 100.0 % while blocks remain (it caps at
99.9 %); the catch-up completes with two explicit lines, printed once:

```text
[e-lite] READY: index caught up to Core at height 975411 (975411 headers; Core caught up; session 23m 18s); ...
[e-lite] FULLY SYNCED: height 975411/975411; session 23m 18s (indexing and serving since the start); ...
```

`READY` also requires Core to be out of IBD; `FULLY SYNCED` additionally
requires Core's headers at the same height. `/status.ready` and
`/status.fully_synced` expose the same flags for the UI.

Start and stop timestamps are printed in local time. `SIGTERM`/`Ctrl+C` stops
mempool and notification threads before stopping Core, so the shutdown log has
no connection errors.
