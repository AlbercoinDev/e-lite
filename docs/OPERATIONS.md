# Operations and troubleshooting

## First run from zero (signet example)

```bash
export PATH="$HOME/.local/bin:$PATH"

# Defaults: ~/e-lite/signet for the index/TLS/Tor/logs and
# ~/e-lite/signet/bitcoin for Core. No path flags are needed.
e-lite doctor --network signet
e-lite run --network signet --prune-mib 1
```

- `run` starts Core if needed, waits for RPC, initializes the DB and indexes.
- `prune_mib=1` is manual pruning: Core never deletes on its own; e-lite’s prune
  gate keeps the cut below `index - 288`.
- Electrum: `0.0.0.0:55022` (TLS) and loopback-only `127.0.0.1:55011` (plain)
  for mainnet (`plain_lan = true` puts plain on `0.0.0.0` as well);
  testnet4 uses `55111`/`55122`, signet `55211`/`55222`, regtest `55311`/`55322`.
  TLS is on by default and uses a generated local CA + leaf certificate unless
  `[server] tls_cert/tls_key` are set. Status/metrics: `127.0.0.1:55084`
  (`55184`, `55284`, `55384`).
- Stop with Ctrl+C/SIGTERM. With `stop_on_exit=true`, a Core started by e-lite is
  stopped too.

Disk guidance: the acceptance harness needs ≥15 GiB on signet and ≥20 GiB on
testnet4 for a from-zero **test**; those are test thresholds, not a capacity
guarantee. The v1 mainnet index was ~260 GiB before Core's own datadir; the
schema v2 list layout is pending its from-zero measurement. Use
`[pruning] min_free_gib` and a separate index disk for production.

## Modes

### All-in-one with a local Core

```bash
# Default data dir; an external Core datadir (optional)
e-lite run --network signet --manage auto
```

`auto` uses a running Core read-only; otherwise starts it. Use `managed` when
e-lite must own pause/prune/stop authority.

### Split index/serve

```bash
# Same data dir for both commands (the default ~/e-lite/signet)
e-lite index --network signet --no-follow
e-lite serve --network signet
```

`serve` can run while Core is down; cached history/balances remain available.

### External local Core

```toml
[core]
manage = "external"
rpc_url = "http://127.0.0.1:38332"
cookie_file = "/home/USER/.bitcoin/signet/.cookie"
```

Never pauses/prunes/stops a Core it did not start.

### LAN Core

```toml
[core]
manage = "external"
rpc_url = "http://192.168.1.20:38332"
rpc_user = "..."
rpc_password = "..."
```

RPC-only; no remote block files. First pruned IBD is not supported against a
remote pruned node; use a full node/local owned Core, or restore a full
snapshot (`export-snapshot --with-core`) that already contains the chain.

### WAN Core

```bash
ssh -N -L 38332:127.0.0.1:38332 user@host
```

```toml
[core]
manage = "external"
rpc_url = "http://127.0.0.1:38332"
```

Maintenance only; never expose Core RPC directly to the Internet. e-lite warns
when `rpc_url` is non-loopback. Set `[core] require_loopback_rpc = true` to make
that a fatal error and force the tunnel:

```toml
[core]
require_loopback_rpc = true
```

## Startup and shutdown

`e-lite run` starts (or adopts) Core, waits for its RPC to answer (including the
`Loading block index…`/`Verifying blocks…` phase), and only then starts peer
discovery, mempool, notifications and the Electrum listeners. This avoids the
old `Connection refused` / `p2p discovery failed` noise. `e-lite serve` is the
offline mode: it serves an existing index even when Core is down, and it never
starts or stops Core.

`Ctrl+C`/`SIGTERM` stops mempool and notification threads, flushes the index and
then stops a Core owned by e-lite. The log ends with a local-time
`stopped at … (uptime …)` line.

### Automatic restart (no init system needed)

`run`, `serve` and `index` run as two processes of the same binary: a small
parent that only watches, and the node as its child. If the node ends
abnormally, the parent starts it again; nothing else (systemd, a container
policy, a wrapper script) is required for that.

- **Restarted**: the node was killed by a signal nobody sent to stop it: the
  deliberate abort after a fatal internal error (`FATAL: internal error ...`,
  SIGABRT), a crash, or SIGKILL from the kernel's out-of-memory killer. The
  index recovers from its log, a managed Core is left running and adopted
  again, and the managed Tor is started again.
- **Never restarted**: a clean stop, and any exit with an error code
  (configuration error, port in use, `NEEDS_RECOVERY`, integrity error): it
  would fail the same way again.
- Restarts wait 1 s, doubling up to 60 s. After 5 abnormal ends within 10
  minutes the parent stops with one line saying so; a node that ran 10 minutes
  starts over at 1 s. A managed Core is never restarted by this: it keeps
  running when the parent gives up, and the next `e-lite run` adopts it.
- A restart starts the binary that is installed at that moment, so after an
  in-place update the restarted node is the new version.
- Send signals to the **parent** (the older of the two processes, the pid your
  shell or script started): it passes `SIGTERM`/`SIGINT`/`SIGUSR1` on and a
  stop is final. `kill -9` on the parent stops the node at once too.
- The console shows `supervisor: the node ended abnormally (...); restarting
  in N s`; the new node's first line, also in `e-lite.log`, is `restarted
  automatically after the previous run ended abnormally (<cause>); restart N`.
- `/status.supervisor` shows `supervised`, `restarts` and `last_reason` (the
  end of the previous node); `/metrics` has `e_lite_restarts_total` and
  `e_lite_supervised`.
- `--no-supervise`, `[safety] supervise = false` or `E_LITE_NO_SUPERVISE=1`
  runs a single process, as
  before, for operators who already have their own supervisor.
  `index --no-follow` (a one-shot run) is never supervised.

Starting e-lite when the machine boots is not part of this: use whatever the
host has (`cron @reboot`, a container restart policy, runit, a unit file).

Progress is printed after each commit: indexed height and percentage of Core's
`headers`, Core blocks/headers and percentage, lag, throughput and tuning
metrics. Every `[index] milestone_blocks` (default 10,000) or
`milestone_seconds` (default 6 h), whichever comes first, a line reports the
interval throughput and the disk usage of the e-lite index and Core datadir.
This works on every network, including small regtest/signet chains.

## Multiple instances (one per network)

Each network has its own data directory, Core datadir, TLS certificate, onion
key and ports, so four instances can run at once:

```bash
e-lite run --network mainnet  --allow-mainnet
e-lite run --network testnet4
e-lite run --network signet
e-lite run --network regtest
```

| Network | Plain | TLS | Metrics | Data / Core datadir |
|---|---:|---:|---:|---|
| mainnet | 55011 | 55022 | 55084 | `~/e-lite/mainnet` + `/bitcoin` |
| testnet4 | 55111 | 55122 | 55184 | `~/e-lite/testnet4` + `/bitcoin` |
| signet | 55211 | 55222 | 55284 | `~/e-lite/signet` + `/bitcoin` |
| regtest | 55311 | 55322 | 55384 | `~/e-lite/regtest` + `/bitcoin` |

**Bitcoin Core cannot serve two chains from the same datadir at once.** With
`manage = auto`/`managed`, each instance starts its own Core in
`<data-dir>/bitcoin`. To use an external Core per network, set
`[core] core_datadir` and `[core] rpc_url` in each instance (different RPC
ports). Never point two instances at the same Core datadir.

A managed Tor uses a per-network SOCKS port so instances can start together:
9050 on mainnet and 55150/55250/55350 on testnet4/signet/regtest. If the
preferred port is busy, e-lite falls back to 9050 and then 19050-19100. Set
`[tor] socks_port` to pin one explicitly.

Moving an existing installation: stop e-lite, then move the index and the Core
datadir into the new per-network folder (same filesystem, so it is a rename):

```bash
mkdir -p ~/e-lite
mv ~/.local/share/e-lite/signet ~/e-lite/signet        # if it exists
mv ~/e-lite/bitcoin ~/e-lite/signet/bitcoin            # Core signet datadir
```

Two legacy Core candidates (`~/.bitcoin` and `~/e-lite/bitcoin`) are treated as
ambiguous; e-lite then refuses to guess and asks for an explicit
`[core] core_datadir` instead of starting a fresh download.

## Electrum TLS

TLS is **on by default** on a separate listener. Without operator PEMs e-lite
generates a local CA and a leaf in `<data-dir>/tls/`; wallets trust **`ca.crt`**.
The identity, the SANs, Java wallets and verification are explained in
[`TOR.md`](TOR.md#tls-certificate-and-wallet-trust). Disable TLS with
`tls = false` or `--no-tls`; without an explicit `listen`, plain then binds
`0.0.0.0`, so set `listen = "127.0.0.1:<port>"` too if the service must stay
local. This section covers the listeners and an operator-managed certificate.

```toml
[server]
listen = ""                   # empty = 127.0.0.1:<network plain port> (loopback only)
plain_lan = false             # true = plain on 0.0.0.0 as well
tls = true
tls_listen = ""               # empty = 0.0.0.0:<network TLS port>; with an explicit
                              # `listen`, empty = host of listen + TLS port
# tls_cert = "/etc/e-lite/tls/fullchain.pem"   # optional, operator-managed
# tls_key = "/etc/e-lite/tls/privkey.pem"
```

The certificate is validated against the name the wallet uses, not the server
IP:

- a public-domain certificate works when the wallet connects to
  `electrum.example.com:55022`. On a LAN, use split-DNS so that name resolves to
  the LAN address;
- connecting to `192.168.x.x` or `127.0.0.1` with a public-domain certificate
  fails with a name mismatch (public CAs do not issue certificates for private
  IPs);
- loopback wallets can use plain `127.0.0.1:55011` or trust the generated
  certificate for `127.0.0.1:55022`.

A self-signed or internal-CA certificate also works if the wallet trusts it
(Sparrow uses the Java trust store, so importing a private CA is possible but
more work).

### Reusing a Let's Encrypt certificate

certbot's `privkey.pem` is usually `600 root`. Copy the files to a path e-lite can
read, or grant access explicitly. Example deploy hook:

```bash
certbot renew --deploy-hook 'install -d -m 700 /etc/e-lite/tls && \
  install -m 644 /etc/letsencrypt/live/electrum.example.com/fullchain.pem /etc/e-lite/tls/fullchain.pem && \
  install -m 600 /etc/letsencrypt/live/electrum.example.com/privkey.pem /etc/e-lite/tls/privkey.pem'
```

e-lite checks the PEM files every 60 s and reloads them when they change, so a
renewal does not need a restart. If the new PEM is invalid, it keeps the previous
certificate and logs a warning. Changing `tls_listen` or the configured paths
requires a restart; only the file contents are reloaded automatically.

### Verify and test

```bash
openssl s_client -connect electrum.example.com:55022 \
  -servername electrum.example.com </dev/null
```

In Sparrow/Electrum use the host and `55022` and enable SSL. There is **no client
authentication**: TLS encrypts the connection but does not restrict who can
connect. Use a firewall, SSH/VPN or Tor in front of any non-loopback listener.

### TLS reverse proxy alternative

If TLS is already terminated by nginx/haproxy/stunnel, leave e-lite plain on
loopback and proxy to it:

```nginx
stream {
    server {
        listen 55022 ssl;
        proxy_pass 127.0.0.1:55011;
        ssl_certificate     /etc/letsencrypt/live/electrum.example.com/fullchain.pem;
        ssl_certificate_key /etc/letsencrypt/live/electrum.example.com/privkey.pem;
    }
}
```

## Tor onion (managed)

`[tor] mode = "managed"` (the default) runs e-lite's own Tor and publishes the
plain and TLS listeners as a stable onion service, created on the first
`run`/`serve`. `e-lite onion show` prints the address; `e-lite onion reset`
(with e-lite stopped) moves the keys aside so the next start creates a new one.
The onion has **no client authentication**; the per-client rate limiter is a
throttle, not access control. `tor/` and `tls/` are excluded from snapshots;
back them up with `e-lite export-identity`. Installation, ports, the bundled Tor,
troubleshooting and the security model are in [`TOR.md`](TOR.md).

## Pruning

| `prune_mib` | Behaviour |
|---|---|
| `0` | full node, no pruning |
| `1` | manual pruning; e-lite is the only pruner (default from zero) |
| `>=550` | Core automatic pruning; requires `allow_auto_prune = true` |

Manual mode: the prune gate uses min(`index - 288`, readers, `tip - 288`) and
throttles requests. By default it evaluates pruning every **5,000** safe blocks
(`min_gain_blocks`) and keeps a 20 GiB free-space margin
(`prune_defer_free_gib = 20`). Low disk still triggers an emergency prune.
Core may return a lower height because it prunes whole files.

During a long bulk catch-up, Core is paused by default
(`pause_core_during_bulk`) when the unindexed backlog reaches
`max_bulk_lag_gib` (30 GiB). It resumes early, when the backlog falls to
`core_resume_ahead_gib` (7 GiB), so peers reconnect while e-lite finishes.

Automatic mode: a 224-block lag guard, fast tip checks and a bounded verified
gap-repair path protect the index. It is opt-in.

Snapshots are optional. A snapshot can restore an index on another host but is
not required by the from-zero flow.

### Backing up and restoring index + Core (one network at a time)

```bash
# Backup (stop e-lite and Core first; the export refuses while Core runs)
e-lite export-snapshot --network mainnet --allow-mainnet \
  --output /backups/full-mainnet-<tip>.tar.gz --with-core

# Restore into an empty data dir and verify the pair
e-lite import-snapshot --network mainnet --allow-mainnet \
  --data-dir ~/e-lite/mainnet --input /backups/full-mainnet-<tip>.tar.gz \
  --verify=full --expect-digest <logical_snapshot_hash from the export>
```

A snapshot is chain data only: it never carries the TLS identity, the onion
keys or the decoy secret (`import-snapshot` refuses them). Keep those in a
separate, small identity backup, so a restore keeps the same onion address,
the CA your wallets already trust and the same decoy wallets:

```bash
# Backup (e-lite stopped). Holds private keys: encrypt it before it leaves.
e-lite export-identity --network mainnet --output /backups/identity-mainnet.tar.gz
gpg -c /backups/identity-mainnet.tar.gz

# Restore after import-snapshot (works on a host with no config yet)
e-lite import-identity --network mainnet --data-dir ~/e-lite/mainnet \
  --input /backups/identity-mainnet.tar.gz
```

It contains `<data-dir>/tls/`, the onion service directory, `decoy.key`,
`config.toml`, `public-servers.toml` and `privacy.toml`, with their modes.
Nothing else is ever written on import; a file that exists with different
contents is kept unless you pass `--yes`.

- `--with-core` bundles the network's Core **chain data** (`<data-dir>/bitcoin`)
  under `bitcoin/` in the archive: only `blocks/`, `chainstate/` and
  `indexes/` of that network. Wallets (whatever their name), Core's onion/I2P
  private keys, `bitcoin.conf`, `settings.json`, mempool/peers/cookie/log
  files and other networks' subdirectories are never copied; the export
  prints them as "not copied" so you can back them up separately. A probe Core records tip, prune height and version in the
  manifest; the pair rules are enforced on both sides (`index tip <= Core
  tip`, `prune_height <= index tip - 288` undo window).
- Without `--with-core` the archive is index-only and never contains the
  Core datadir. The index section is stored (gzip level 0: its files are
  already compressed) and the Core section uses level 3; `--compress-level
  0..9` sets both. A SHA-256 per Core file is recorded by default
  (`--no-hash-files` skips it) and checked on import. Archives are manifest
  **format 3**: the manifest is also the first entry, so an archive for
  another network or a newer schema is refused before anything is extracted.
  Format 3 needs e-lite alpha.29.12.0 or later to import; formats 1 and 2
  still import.
- The export prints `logical_snapshot_hash`. Store it **apart from the
  archive** (password manager, notes): the digest inside the archive only
  detects corruption, while `--expect-digest` also detects an archive that
  was replaced or tampered with. Only restore snapshots you made yourself.
- The import extracts into a hidden `.<name>.import-partial` directory next
  to the target and renames it into place only after the archive, index and
  manifest checks passed, so a failed or interrupted import leaves the target
  untouched; the next import removes the leftover.
- The import always checks the recorded per-file sizes/hashes. `--verify`
  only states it; `--verify=full` runs **after** the rename: it starts the
  restored Core isolated (`-connect=0 -listen=0`), checks both tips and runs a
  bounded `verifychain(2, 288)`. A failure there reports an error but the
  restored directory stays in place; treat it as unverified and do not start
  serving from it.
- Run the command once per network: `mainnet`, `testnet4` and `signet` each
  produce their own archive with their own manifest identity checks.
- A restored instance starts with a new onion address (`tor/` is excluded)
  and a new TLS identity (`tls/` is excluded too): wallets must be pointed at
  the new onion and import the new `ca.crt`. To keep both, copy
  `<data-dir>/tor/` and `<data-dir>/tls/` yourself (they are secrets: keep
  them off shared storage) and put them back before the first start.

## Disks and LXC

- Below `min_free_gib`, Core downloads pause; indexing continues so the prune
  gate can free space.
- Below `critical_free_gib`, indexing also pauses.
- Memory/cgroups control the adaptive cache/readers. In LXC, check:

```bash
cat /sys/fs/cgroup/memory.max /sys/fs/cgroup/memory.current
dmesg -T | grep -i -E 'oom|killed process'
```

If the process is OOM-killed, lower `cache_mib`/`readers` or set
`adaptive = false` while testing.

### Schema v2: a fresh index is required

Schema v2 stores `history` as one append list per script (ADR-021). **There is
no migration.** A v1 database, a v1 snapshot and `doctor` on a v1 database fail
with a message that says so; nothing is rewritten. To move a node to v2:

1. Stop e-lite (and the managed Core, if any).
2. Move or delete `<data-dir>/<network>/` (the index and `txids.dat`). Keep
   Core's datadir and every key: they are outside the index.
3. Start e-lite and index from zero. The time and size are the from-zero
   measurements the release is waiting for.
4. To go back, use the v1 binary and a v1 index or snapshot; a v2 index is
   refused by v1.

`e-lite status` while stopped prints the schema error instead of guessing.

## Tuning

```toml
[index]
profile = "auto"       # auto | hdd | ssd | nvme | manual
adaptive = true
readers = 0            # explicit value locks adaptive readers
cache_mib = 0
commit_interval_ms = 0
```

Hot reload:

```bash
pkill -USR1 -o -f 'e-lite run'   # -o: the watching parent, which passes it on
```

Cold fields (`prune_mib`, `block_source`, `reorg_window`, data dir/network,
and the RocksDB layout knobs `write_buffer_mib`, `write_buffers`,
`compression`, `level0_trigger`, `level_multiplier`, `target_file_size_mib`,
`compaction_rate_mib`, `bytes_per_sync_mib`, `compaction_gate`,
`max_bytes_for_level_base_mib`, `compaction_style`,
`universal_max_size_amp_percent`) require a
restart; changing the compaction geometry on an existing index triggers a
re-levelling storm. Full details in [`TUNING.md`](TUNING.md).

## Settling compaction

A from-zero index can finish with obsolete versions and level-5 files that
RocksDB has not reclaimed even when `pending_compaction_bytes` is 0. Stop
e-lite and run:

```bash
e-lite compact --network mainnet --allow-mainnet
```

It forces a bottommost rewrite of every family with the current options
(Zstd at the bottommost level, and Zstd or LZ4 above according to
`index.compression`), so old files are recompressed and
tombstones are dropped. On testnet4 (2.9 GB, 4 jobs) it took 5-6 minutes and
reduced the SSTs by 15.7 % with LZ4 and 27.0 % with the bottommost Zstd
default; on mainnet it is hours and I/O-bound. It needs free space for the
rewritten files (roughly the largest family) and takes the database lock, so
the service must be stopped. A plain `compact_range` would be a trivial move
on files already at the last level; the command forces it.

The command prints per-family before/after bytes and refuses to continue if
the committed tip changes.

## Logs

`run`, `index` and `serve` write the same lines shown on screen to
`<data-dir>/e-lite.log` (per network). Rotation keeps `e-lite.log.1` at 16 MiB by
default. Override with `[logging] file`, `[logging] max_mib` or `--no-log-file`, or:

```toml
[logging]
file = "/var/log/e-lite/e-lite.log"
max_mib = 16
```

Core's own log is separate: `<data-dir>/bitcoind.log` (or `[core] log_file`), and
`e-lite core logs` prints its tail.

`server.banner` uses built-in INDEXING/READY templates. Configure
`[server] banner_file` (or `--set server.banner_file=<path>`) to customize the wallet banner; the
file is created with the default `[indexing]`/`[ready]` sections if missing.
The protocol has no banner push, so a connected wallet may need to reconnect.

### Reading a debug log for a wallet measurement

With `[logging] level = "debug"` (the alpha default) a log is self-describing;
no command is needed to interpret a wallet run:

```text
debug: server: banner "e-lite X (electrumx-compatible)" | electrumx compat on (opt-in) | ...
debug: rawtx cache: /data/.../rawtx-cache | blocks 3 files 2.0 MiB / 64 MiB | txs 812 files 4.1 MiB / 192 MiB
debug: rawtx: probe 5s (tor >= 24s), ready 60s, tor connect/stall/attempt 10/12/60s (onion x2), p2p 8s (tor 30s), race 3 (hedge tor 6/15s, direct 2/6s), prefetch on, decoys 1, max_parallel 8, ...
debug: wallet: client "Sparrow 2.x" protocol 1.7 (banner e-lite X (electrumx-compatible))
debug: wallet: first batch, 100 items (parallel JSON-RPC)
debug: wallet session: 60s, history 80 (497 us avg, 6 ms max), tx.get 377 (31 ms avg, 109 ms max), batches 12 (1200 items, max 100), cache hits 348 puts 29 fetch 0, tx.get failed none
debug: wallet: closed after 140s (history 120, tx.get 654; batches 12 (1200 items, max 100); cache hits 640 puts 12 fetch 2; tx.get failed none)
debug: rawtx summary: fetch 2 (0.3 MiB), cache hits 640 puts 12, decoys 2 (pending 0), tx.get failed none, batches 12 (1200 items, max 100), cache now 3 blocks / 812 txs (4.1 MiB)
```

How to read it: the banner line proves whether `advertise_electrumx_compat`
reached the process; `batches 0` during a scan means the wallet is not batching
(it sends one request per line) regardless of the banner; the startup cache
inventory plus the per-session `cache hits`/`fetch` tell a cold run (fetches,
no hits) from a warm one. `first tx.get … after the first get_history` is the
scan phase; server-side latencies are the `avg`/`max` figures.

### Following one wallet load through the external path

A pruned node resolves old transactions outside. Each step has its own
`debug:` line. `obj=` is an opaque tag (6 hex digits of a keyed hash, with a
new key every run): it ties together the lines of one transaction or block
without printing its txid or hash (AUD-132).

```text
debug: tx.get obj=4be210 height 715428: txid, 812 ms
debug: tx.get obj=09c7de height 607985: block (joined), 2410 ms
debug: stream session src=electrum ep=electrum.example:50002:t lane=wallet items 50 (12 real), wait 4 ms, 640 ms, connected: ok, 50 returned, 0 not sent
debug: stream block obj=a3f91c src=esplora ep=tor:https://blockstream.info/api lane=wallet first wait 0 ms, 3210 ms, 1874 KiB: ok
debug: stream block obj=a3f91c src=p2p ep=tor:203.0.113.7:8333 lane=wallet hedge wait 0 ms, 3300 ms, 0 KiB: aborted (lost the race)
debug: block obj=a3f91c lane=wallet queued 120 ms, race 3215 ms: ok (verified)
debug: tor governor 10s: streams 8/8 (peak 8), pauses 0; wallet 41 granted (12 waited, avg 380 ms), 0 timed out, 3 queued; decoy 6 granted (6 waited, avg 1900 ms), 2 timed out, 0 queued
debug: tor governor: pause 1000 ms (p2p: local tor socks proxy refused); streams 8/8, pause #3
```

How to read it:

- **`tx.get`**: the path that answered, and the total time the wallet waited.
  `cache` lines are what the background (`want_history`) already brought in.
- **`stream session`**: one line when an admitted session finishes. `wait`
  includes its time staged in the scheduler; a slot is held for the actual
  network work, not that wait. `stream block` shows each block attempt. A
  ready batch and a queued block download take turns at a freed stream
  (AUD-201), so `queued` on the wallet lane can be non-zero while `txid`
  answers still arrive: that is the fallback waiting, not Tor.
- A temporary confirmed-transaction expiry closes the wallet connection
  without an individual RPC answer. Reconnect and retry rather than clearing
  the transaction cache or changing the index.
- **`tor governor` summary**: streams in use against `rawtx.tor_streams`. A
  `waited` average close to 3 s, or `timed out` on the `wallet` lane, means
  Tor is the bottleneck.
- **`pause`**: only the local Tor refusing a connection pauses every stream.

`/status.rawtx.tor_governor` carries the same counters (cumulative, with
`peak` and per lane).

Debug and trace lines begin with the event date and time in UTC
(`2026-11-19T08:10:08Z`). Convert the timestamp if Sparrow uses local time.
Follow `conn=` for the request and connection summaries. `wallet block:`
reports whether a block job started or was joined, why, how long recovery
had already waited, and how many distinct txid operators were eligible versus
the required count at log time. `index_miss mempool_view_miss core_rpc_code=-5`
means that neither local view located the transaction and Core did not have it
via `getrawtransaction`; it is not evidence that a transaction was unconfirmed.
Fields retain the existing wallet-data redaction. INFO format is unchanged.

### External wallet route qualification

The startup `/block/<genesis>/raw` readiness probe is not admission to
serve a wallet. The resolver checks each Electrum, Esplora-tx, Esplora-block
and P2P-block route separately. HTTPS and onion status are independent, as
are direct and Tor. Tests use public fixtures from the active index, never
wallet history: at most four old txids (one for Esplora), or a representative
historical block. The worker runs one probe at a time with spare Tor
capacity and leaves a stream free. Block mode does not send txid probes.

Txid probes must return the expected transactions in 2.5 s. Blocks must
verify, start answering within 6 s over Tor (2 s direct) and finish within
20 s (8 s direct), or the source's stricter configured limits. Approval
lasts 180 s and can be refreshed by a fast, verified response in that
operation. Two slow or failed real sessions pause the route; a failed
verification or explicit rate limit pauses it at once. Public probes retry
with backoff from 5 to 60 s, subject to a bounded HTTP `Retry-After`.
A downloaded-but-invalid answer is never cached or served.

If diversity falls below `sessions.min_servers` or the number implied by
`sessions.max_share`, the txid path does not send work. The verified block
fallback can still serve it if a block route is qualified. At startup or
during an outage some external data can therefore be unavailable until a
probe passes; local data and indexing are unaffected. The optional manual
Umbrel probe remains diagnostic, not an admission override.
`provider_status` is the legacy startup diagnostic; current wallet admission
is reported separately under `rawtx.qualification`. Index repair, when
needed, keeps its separate recovery path.

For a cold-load comparison, use a disposable node or separate test caches.
Keep the wallet, Tor settings and providers fixed. Compare multiple runs
of the same Sparrow load (time to first batch and `Finished loading`), and
take `/status.rawtx.qualification` before/after: `probe_streams`,
`probe_passes`, `probe_slow`, `probe_failures`, `skipped`, `paused` and
`failed_streams`. `tor_governor` separates queued time from network attempts;
`tx_mode.items_by_operator` lets you check that traffic did not concentrate.
Do not reset the production index or its transaction cache for the test.

### A script with too many history rows

A wallet that subscribes a script with more than 100,000 index rows gets
`-32000 history for script hash <hash> has more than 100000 entries`. Copy the
hash from the wallet's error and run:

```bash
e-lite doctor history <hash> --network mainnet
e-lite doctor history-top 20 --network mainnet   # full scan, minutes to an hour
```

Both open the index read-only and work while e-lite is running. Compare the
row count with a public explorer for the same address. A script that is
empty there but has rows here points at the index, not at the wallet
(AUD-198).

### A first-load measurement (disposable instance only)

`get_history` has no cache (it is computed from the index every time); what can
hide the cost of a first load is the on-disk transaction cache. Measure on a
disposable instance or a separate test cache, never by clearing the cache of a
live production node:

```bash
e-lite cache status --network mainnet
e-lite cache clear  --network mainnet --yes   # disposable node only
# then restart and restore the wallet from the xpub
```

Restarting e-lite also releases the in-memory block cache; clearing the disk
cache alone does not reduce RAM. Never delete the data directory: the index,
Core, TLS and the onion keys live there. `e-lite cache clear` only removes the
rawtx cache and refuses any other path.

### A pruned Core and the wallet's first load

When the wallet's transactions are below Core's `pruneheight`, every
`transaction.get` is an external recovery, and the first load is bounded by
Tor. Measured on testnet4 with `prune_mib = 1` (see
[benchmarks/cold-load-pruned-core.md](benchmarks/cold-load-pruned-core.md)):

| Configuration | First load |
|---|---:|
| Defaults (txid first, no history prefetch) | 620-709 s |
| `prefetch_history_blocks = 16` | 254 s |
| `path = "block"` + `prefetch_history_blocks = 16` | 267 s, no txid leaves |
| `advertise_electrumx_compat = true` (batches) | 261 s (no gain) |
| `tor_streams = 16` | 296 s (Tor saturates) |

For a pruned node, prefer whole-block recovery with history prefetch: it is as
fast as the txid-first default and sends no wallet txid to public servers.

```toml
[rawtx]
path = "block"
prefetch_history_blocks = 16
```

Do not raise `tor_streams` above 8 on a home Tor: the governor allows it but
downloads start aborting. The default 256-block prefetch window needs no
change; it measures the same as 16 (it queues more jobs, not more traffic).


## Monitoring

```bash
e-lite status
e-lite status --json
e-lite core status
curl -s http://127.0.0.1:55084/status | python3 -m json.tool
curl -s http://127.0.0.1:55084/metrics | grep -E 'e_lite_(lag|tuning|tx_per_sec|commit)'
```

Useful fields: `state`, `ready`, `at_core_tip`, `fully_synced`, `offline`,
`indexed_height`, `core_height`, `lag_blocks`, `retention_blocks`,
`core.pruneheight`, `disk_free_bytes`, `disk_low`, `memory`, `tuning`
(`read_ms_ewma`, `decode_ms_ewma`, `wait_ms_ewma`, `apply_ms_ewma`,
`commit_ms_ewma`, `tx_per_sec`, `blocks_per_sec`).

## Troubleshooting

### `Killed` / OOM in LXC

Check `dmesg`/`journalctl -k`. Set explicit `readers`/`cache_mib`, or
`adaptive = false`. Automatic readers use physical cores clamped to the disk
class cap (NVMe 8, SATA SSD/ZFS/virtual 4, HDD/network 2); see
[`TUNING.md`](TUNING.md#machine-plan-cpu-ram-disk).

### Index lags behind Core

If Core is in IBD, it can download faster than e-lite indexes. With manual
pruning this is safe: `pruneheight` stays below the index. It is not a gap. Wait
for Core to finish, or improve disk/CPU; see [`TUNING.md`](TUNING.md).

### Prune gap / `NEEDS_RECOVERY`

With `prune_mib=1` this should not happen. If it does (or an external pruned
Core), e-lite can repair a bounded gap from verified cache/P2P/Esplora if a
source is configured. Otherwise use a full node or restore a snapshot.
Do not delete the index first.

### Raw transaction unavailable

The block may be pruned and no external source/Tor is available. History,
balances and UTXOs still work. Configure `[rawtx]` sources/Tor or use a full
node.

### Core unavailable

e-lite keeps serving cached history and retries Core. `e-lite serve` works
offline. `WAITING_FOR_CORE` means no index initialization has happened yet.

### Electrum cannot connect

Check `127.0.0.1:55011`, that the SSL checkbox is off for the plain port, and the
firewall. For TLS use the configured `tls_listen` port, enable SSL, and connect
to the certificate's hostname (not a private IP). Do not expose the plain port to
the Internet: it has no TLS or authentication. The TLS listener also has no
client authentication.
