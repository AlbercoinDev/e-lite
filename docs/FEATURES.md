# Current functionality

Status values: **stable** (tested and supported), **experimental** (works but
not production-hardened), **gate** (explicit error, not implemented), **not
available**.

## Core and ingest

| Feature | Status | Notes |
|---|---|---|
| Networks: regtest, signet, testnet4, mainnet | experimental | mainnet requires explicit opt-in |
| Core `external`, `auto`, `managed` | experimental | only owned Core can be paused/pruned/stopped |
| Local Core, LAN Core, WAN via SSH/VPN | experimental | RPC-only for LAN/WAN; no remote block files |
| Core P2P networks | experimental | `[core] network = auto` (clearnet + onion via the managed Tor, + I2P/CJDNS when available), `private` (only those networks, fail-closed) or `clearnet`; opt-in `private_broadcast` (`-privatebroadcast`, needs Core 30+) |
| Core RPC exposure guard | experimental | warns on non-loopback; `require_loopback_rpc` makes it fatal; no native TLS |
| Block source `files`, `rpc`, `auto` | experimental | files reads `blk*.dat`, XOR aware, read-only |
| From-zero pruned IBD with `prune_mib=1` | experimental | manual prune gate; default 5k safe-block gain |
| Full node `prune_mib=0` | experimental | no pruning |
| Automatic pruning `>=550` + opt-in | experimental | hard lag cap + verified gap repair |
| Parallel decode/txid/Merkle | experimental | readers prepare blocks; apply does UTXO/batch |
| Commit sync policy | experimental | `auto` (txids in bulk, strict live), `always`, `txids` |
| Per-network defaults | experimental | plain/TLS/metrics ports and `<data-dir>/bitcoin` per chain; multiple instances |
| Prune cadence and deferral | experimental | every 5k safe blocks; 20 GiB free-space deferral while Core downloads or the index drains; once caught up, one prune to the safe maximum then every `min_gain_live_blocks` (144, ~1 day) |
| Core bulk pause + peer warm-up | experimental | pause above 30 GiB backlog; resume at 7 GiB; legacy 5k-block fallback |
| Disk guard with download/index split | experimental | cgroup/LXC aware |
| Adaptive profiles and hot reload | experimental | `auto/hdd/ssd/nvme/manual`, `SIGUSR1` |
| Machine plan | experimental | physical cores + cgroup quota + disk class: readers and RocksDB jobs = physical cores clamped to 2..cap per disk (jobs: SSD/NVMe 8, ZFS/virtual 4, HDD 2) |
| Log levels and diagnostics | experimental | `info < debug < trace` (alpha default `debug`), hot-reloadable; height line with `recent` rate and `eta`; one startup line with the served banner, cache inventory and provider limits; per-connection `client "<name>" protocol <v>`, `first batch N items`, session/window summary with batches, cache hits/puts/fetch and `tx.get` failure causes (counts and latencies only, never hashes); one `rawtx summary` line at shutdown |
| Global RocksDB memory budget | experimental | effective `MemAvailable` budget; memtables `effective/16`; opt-in adaptive memtables; adaptive cache; CPU-capped jobs |
| Reorg recovery within undo window | experimental | deeper reorg fails clearly |
| Snapshots export/import | experimental | optional; not required from zero |

## Index and Electrum 1.4–1.7

| Feature | Status | Notes |
|---|---|---|
| Headers and header subscription | experimental | checkpoint proof support |
| Script history, balance, UTXOs | experimental | history capped at 100k entries/script |
| Scripthash subscribe/unsubscribe | experimental | dirty-set notifications |
| Mempool history/UTXOs/fees | experimental | overlay from Core (txid-list polling, only new transactions fetched); fee histogram |
| Merkle proofs, tx id-from-pos | experimental | local index |
| Block stats | experimental | local |
| Broadcast | experimental | via Core |
| Raw transaction get | experimental | transaction cache -> recent/local Core block -> per-txid (Electrum/Esplora, default) and whole block (P2P/Esplora) as fallback; `auto` joins a block already downloading and otherwise starts one after the txid head start |
| Electrum 1.4–1.7 negotiation | experimental | negotiates 1.4–1.7 numerically; 1.6 clients get `headers` arrays; 1.7 adds scriptpubkey/outpoint/ping shapes; future/skipped versions fall back to the newest implemented version below |
| Broadcast package | experimental | Core `submitpackage`, stable success/errors result; protocol 1.6 |
| Outpoint status/subscriptions | experimental | protocol 1.7; on-demand history scan, no extra index writes |
| Scriptpubkey methods | experimental | protocol 1.7; scripthash logic with dict results and `10001` |
| TLS Electrum | experimental | on by default (`server.tls`); auto-generated local CA + leaf, or operator PEM; reload on change; no client auth; with `tls = false`/`--no-tls` and no explicit `listen`, plain binds `0.0.0.0` |
| Rate limiting | experimental | per-client token bucket, 200 req/s burst 5000 for every client; over-budget requests wait instead of failing; no client auth |
| Plain listener on loopback | experimental | plain Electrum binds `127.0.0.1` by default (same-host wallets, onion target); `plain_lan`/`--plain-lan` or an explicit `listen` exposes it; TLS binds `0.0.0.0` (AUD-147) |
| JSON-RPC batches | experimental | an array of requests on one line gets one array of responses in order (max 1000 per batch); items run in parallel (8) unless the batch has `server.version` or an unsubscribe. Sparrow only sends batches to servers it recognises by name: `[server] advertise_electrumx_compat = true` (opt-in) makes the banner `e-lite X (electrumx-compatible)`, which Sparrow recognises |
| Silent payments BIP352 | **gate** | explicit error; no indexer |

### Electrum methods currently implemented

`server.version`, `server.features`, `server.ping`, `server.banner`,
`server.donation_address`, `server.peers.subscribe`, `server.add_peer`,
`blockchain.headers.subscribe`, `blockchain.block.header`,
`blockchain.block.headers`, `blockchain.scripthash.get_history`,
`blockchain.scripthash.get_balance`, `blockchain.scripthash.listunspent`,
`blockchain.scripthash.subscribe`, `blockchain.scripthash.unsubscribe`,
`blockchain.scripthash.get_mempool`, `mempool.get_fee_histogram`,
`mempool.get_info`, `mempool.recent`, `blockchain.relayfee`, `blockchain.estimatefee`,
`blockchain.block.stats`, `blockchain.transaction.get`,
`blockchain.transaction.get_merkle`, `blockchain.transaction.id_from_pos`,
`blockchain.transaction.broadcast`,
`blockchain.transaction.broadcast_package` (protocol 1.6),
`blockchain.transaction.testmempoolaccept`,
`blockchain.scriptpubkey.*` (protocol 1.7),
`blockchain.outpoint.*` (protocol 1.7),
`blockchain.silentpayments.subscribe`/`unsubscribe` (explicit gate error).

## Privacy and external data

| Feature | Status | Notes |
|---|---|---|
| Local-first rawtx | experimental | Core/cache before external |
| External fetch mode | experimental | default `balanced`: loose transactions by txid (Electrum/Esplora) with decoy wallets, verified against the index; `preset = "max"`: whole blocks by hash only, never txid |
| Tor SOCKS5h, fail-closed | experimental | Tor only by default (`rawtx.use_tor`); opt-in `tor_fallback_clearnet` uses clearnet if Tor fails; `allow_clearnet` forces it; `use_tor = false` (`--no-rawtx-tor`) is the explicit direct opt-out and is independent of the onion listener (`/status.rawtx.path`) |
| Managed Tor + onion service | experimental | network plain/TLS ports; `e-lite onion show/reset`; Tor ends with e-lite however e-lite ends, and a Tor left by an older run is stopped at start |
| Auto-generated TLS identity (local CA + leaf) | experimental | generated without Tor; SAN includes localhost, hostname and onion; reloaded on change |
| Decoys and random source order | experimental | `decoys=1` per real external download (wallet or prefetch), served one at a time by a background thread outside the wallet's download slots, paused while a provider rate-limits; a decoy failure never cools a provider/peer; at most 32 owed (`/status.rawtx.decoys_pending`) |
| History lists (schema v3) | experimental | one RocksDB row per script (full 32-byte key) with 6-byte `txnum`+flags entries appended by a merge operator; `tx_occurrences` is a 10-byte key (5-byte prefix) verified against `txids.dat`; `utxo_by_script` is keyed by `script + creation_txnum + vout` (41 B) with the height derived from `blkinfo`; the unused `coinbase` flag is gone; the BIP30 duplicate-coinbase guard is covered by tests; from-zero index, no migration |
| Rawtx cache | experimental | 256 MiB default; verified transactions with merkle branch (whole blocks only for prune repair, max 64 MiB); last 8 external blocks in memory; `cache_dir` can point at tmpfs to avoid disk |
| Electrum rate limit | experimental | 200 req/s, burst 5000 for every client; over-budget requests wait, never error; `0` disables |
| Block hash/header/Merkle/witness validation | experimental | before serving/caching |
| Configurable Esplora endpoints | experimental | editable `public-servers.toml`; shipped defaults; fail-closed if no provider and `require_ready` |
| Provider readiness gate | experimental | startup check only: probes every provider in parallel (own Tor circuit, one request: the genesis raw block by hash) and opens Electrum 2 s after the first healthy one when Core is pruned (an unpruned Core skips it); `require_ready`, opt-in `open_without_provider` after `ready_timeout_seconds`, 60 s re-probe, latency/state in `/status`. Wallet admission afterwards is the separate qualification row below |
| Provider health cooldown | experimental | by failure type: timeout/stall/5xx back off 5 s doubling to 60 s, 429/503 honour `Retry-After` (15 s doubling, max 120 s), a wrong answer gets `provider_cooldown_seconds` (300 s); an endpoint that never answers backs off 5 s doubling to 10 min; over Tor a 429 pauses the provider only after 3 limited circuits in 60 s; a success clears it; random order among healthy providers (none preferred); forced attempt on the provider whose pause ends first when all are cooling |
| Tor request timeouts | experimental | Esplora through Tor: `tor_connect_timeout_seconds` (10 s) circuit + connection, `tor_stall_timeout_seconds` (12 s) without a byte (both doubled for `.onion`), `tor_request_timeout_seconds` (60 s) absolute per attempt; a live transfer is not cut. Prefetch and repair block downloads have one budget of 60 s of network time from the moment they get a slot; a wallet's block fallback gets 20 s instead (slot wait up to 120 s more); shared waiters follow it |
| Recent failure memory | experimental | a block whose download failed is answered with that failure for 10 s (no repeated round over every source while a wallet retries) |
| `doctor history` / `history-top` | experimental | history entries and height range of one script (one point read), or the scripts with the most entries; the index is opened read-only, so it works beside a running e-lite |
| Wallet-load `debug:` lines | experimental | per `transaction.get` (path and time), per Tor stream, per block download and per-txid session, plus a governor summary every 10 s; objects are an opaque per-process tag (`obj=…`), never a txid or hash |
| `transaction.get` failure causes | experimental | `/status.rawtx.tx_get_failures` counts `not_found`, `no_source`, `external_failed`, `verify_failed`, `internal`; a `debug: tx.get failed: <cause>` line at most every 5 s per cause (no txid or hash) |
| Per-txid fetch with decoy wallets | experimental, default (`privacy.toml` preset `balanced`) | AUD-163: Electrum batches and one isolated stream per Esplora `/tx/:txid/raw` request, with bounded background admission after local history reads. Only pruned heights qualify; a wallet can promote a pending fetch. Verified against the index (txid, position, Merkle branch); a standalone response does not authenticate the SegWit witness. Three stable decoy wallets by default. The first verified result from a shared transaction or block job unblocks the wallet; a ready batch and a queued block download take turns at a freed Tor stream (AUD-201); a failed round is retried while the request still has time; `preset = "max"` and `rawtx.path = "block"` send no txid. `/status.rawtx.tx_mode` |
| External wallet route qualification | experimental | separate from the startup readiness gate: a recent, fast public probe is required for each wallet route, transport and operation. Expired or repeatedly failing routes receive no wallet traffic until a successful probe passes; if fewer distinct operators qualify than `min_servers`/`ceil(1/max_share)`, the txid path sends nothing and a qualified block route may answer instead. `/status.rawtx.qualification` |
| `privacy.toml` | experimental | own file next to `config.toml`, created from the template and never overwritten; presets `balanced`/`max`/`fast`; every parameter optional, range-checked at startup (file, key, range in the error); `--set privacy.*`; `e-lite privacy check [--json]`; docs in `docs/PRIVACY-TUNING.md` |
| Server pauses removed | experimental | AUD-164..166: 10 ms socket polls while background answers are pending (was a 250 ms lock wait per answer); prefetch failures never returned to a wallet; prefetch downloads upgraded when a wallet joins them and wallets served first for download slots; one verification and one decoy per shared download; local Core blocks kept in memory (24); txids of the last 64 blocks cached for merkle proofs |
| Block download race | experimental | AUD-160: every external block download races its endpoints (providers over Tor, P2P peers): up to 3 attempts at once, the next on a failure, on 6 s without a byte, below 96 KB/s after 5 s or at 15 s (direct 2 s / 256 KB/s / 6 s); first verified block wins, the rest are aborted; one retry per Tor provider on a new circuit; the clearnet fallback tier only after every Tor attempt; waits up to 15 s for a paused endpoint before failing; at most 12 attempts per block; `/status.rawtx.race` |
| Per-connection pipelining | experimental | AUD-160: `transaction.get` lines run beside the connection reader (up to 4 per connection), so a slow download never holds later requests or the wallet's retry; `server.version` waits for them; batches with `transaction.get` use up to 32 workers |
| In-flight block dedup | experimental | concurrent tx/prefetch of the same block share one download; `max_parallel_fetches=16` |
| Rawtx cache maintenance | experimental | `e-lite cache status` / `cache clear [--yes]` (`--json` for the app): reports files/bytes/limits/free space and deletes only the memoised cache (`*.blk`, `tx/<xx>/*.tx`). Refuses the data dir, a RocksDB `CURRENT`, `index/`, `bitcoin/`, `tls/` or `tor/`; never touches the index, Core, TLS or the onion keys. Works while serving; restart releases the in-memory block cache |
| History block prefetch | experimental, on by default (`rawtx.prefetch`) | background fetch of confirmed history blocks before `transaction.get`; `max_parallel_fetches - 1` workers; auto = 256 blocks per history response in block mode, on-demand only in per-txid mode (`rawtx.prefetch_history_blocks` overrides, 0..4096); queue `clamp(per_history * 4, 256, 4096)`; owes decoys like a wallet request and never takes the last free download slot; skips blocks already in the transaction cache |
| P2P peers auto/config | experimental | outbound Core peers with `NODE_NETWORK`+`NODE_WITNESS`, onion first, no inbound/I2P/CJDNS; `MSG_WITNESS_BLOCK`; random order; per-peer backoff (30 s doubling); the Tor pause only on a local proxy failure (15 s); BIP324 v2 (skipped for peers Core reports as v1) + v1 only after an established connection; `p2p_tor_timeout_seconds` (30 s) per attempt with its own connect phase (10 s Tor, 20 s onion, 4 s direct) and stall (12 s / 6 s); a peer that never answers or refuses backs off 30 s doubling to 10 min |
| Prune-gap repair from verified sources | experimental | bounded by `repair_max_gap_blocks` |
| Silent payments privacy | **not available** | gate only |

## Operations and packaging

| Feature | Status | Notes |
|---|---|---|
| `/status`, `/metrics`, `/healthz` | experimental | loopback by default; memory and TLS counters |
| Application log `e-lite.log` | experimental | tee of console; 16 MiB rotation; `[logging] file`/`--no-log-file` |
| Disk breakdown | experimental | `/status.disk`: index, txids, rawtx cache, log and snapshot bytes |
| Wallet banner | experimental | built-in INDEXING/READY + template file |
| Adaptive memory budget | experimental | fitted to available RAM; hot cache ceiling; 75 % ceiling; reserve |
| READY / FULLY SYNCED status | experimental | log, `/status`, `/metrics`, `e-lite status` |
| Ordered startup/shutdown | experimental | `run` waits for Core; threads joined before Core stop |
| Snapshot export (index only) | experimental | needs the instance stopped (it takes the database lock); a failed export removes its partial archive. `export-snapshot --output`: manifest format 3 (network/genesis/tip/schema/digest; manifest first, index stored, formats 1-2 still import); the nested Core datadir is excluded |
| Snapshot export (index + Core) | experimental | `--with-core`: probes Core (start + RPC + stop), bundles its chain data only (`blocks/`, `chainstate/`, `indexes/`; wallets, keys and config are never copied) with tip/prune/version in the manifest; refuses while Core runs; SHA-256 per file by default (`--no-hash-files`); gzip index 0 / Core 3 (`--compress-level` sets both) |
| Snapshot import + verification | experimental | `import-snapshot`: empty target, staged extraction renamed into place only after the archive, index and manifest checks pass (network/genesis/schema/tip/digest, optional `--expect-digest`, Core coherence `index tip <= Core tip`, 288-block prune margin); the recorded per-file sizes/hashes are always checked; `--verify=full` then starts the restored Core on the target that is already in place and runs a bounded `verifychain`, so a failure there does not roll the restore back |
| Identity backup | experimental | `export-identity` / `import-identity`: TLS CA + leaf, onion keys, `decoy.key` and the three configuration files in a separate `0600` archive (not encrypted: encrypt it yourself), so a restore keeps the onion address, the CA wallets trust and the decoy wallets. Refuses while e-lite runs; never writes outside those files; keeps differing files unless `--yes`. |
| CLI overrides and `--set` | stable | every TOML field; see `docs/CLI.md` |
| Progress percentages and milestones | experimental | height/Core %, 10k blocks or 6 h; disk usage |
| One-line install/update | stable | installer verifies SHA256SUMS; Tor bundle by default |
| Optional official Core install/update | stable | `--with-core` |
| Optional Tor expert bundle | stable | `--with-tor` default; `--without-tor` |
| `.deb`, tarball, release checksums | stable | GitHub Releases |
| All-in-one test harness | experimental | `scripts/e-lite-all-in-one.sh` |
| Automatic restart after a fatal error | experimental | built into `run`/`serve`/`index`, no init system (systemd) required: a watching parent restarts the node after an abnormal end (abort after a fatal internal error, crash, OOM kill) with backoff 1..60 s, and gives up after 5 in 10 minutes; a clean stop or an error exit is final; Core keeps running and is adopted; `--no-supervise`, `[safety] supervise = false` or `E_LITE_NO_SUPERVISE=1` disables it; restarts and the last cause are in `/status.supervisor` and `/metrics`. Boot-time start is left to the host |
| Container image | **not available** | roadmap |

## Compatibility

| Item | Status |
|---|---|
| Debian 12+/LMDE 6+, x86_64 | supported |
| Bitcoin Core 28+ | supported; tested with 32.x |
| Electrum protocol 1.4–1.7 | supported |
| Electrum/Sparrow wallets | tested on regtest; broader matrix pending |
| ARM64 | not published |
| Windows/macOS | not supported |
