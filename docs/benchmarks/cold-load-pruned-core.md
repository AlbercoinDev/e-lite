# Wallet first load with a pruned Core (testnet4, 2026-12-09)

How long a cold Sparrow load takes when every wallet transaction is below
Core's prune point, and which external-fetch settings change it. The index is
not the bottleneck: `get_history` answers in ~100 us. The whole cost is the
external recovery of pruned transactions.

## Host and method

- debian-n100: Debian 13, Intel N100 (4 cores), 31 GiB RAM, index on the SATA
  SSD (`/mnt/ssd`), e-lite `0.1.1-alpha.1.0`, Core 32.1.0.
- Managed Core with `prune_mib = 1`; `pruneheight` 153,731 at the time of the
  runs. The wallet's transactions sit at heights 24,958-155,363, so 293 of them
  must come from external sources.
- Managed Tor, `rawtx.tor_streams = 8` unless noted, `path = "auto"` (txid
  first, block fallback) unless noted, privacy preset `balanced` (3 decoy
  wallets, 3 txid operators required).
- `public_servers.require_ready = false` is only the AUD-203 workaround for the
  provider gate with a pruned Core; it is not part of the measurement.
- Each run: a **new Sparrow wallet file** from the same seed (same 293
  transactions), the rawtx cache **emptied** (`e-lite cache clear --yes`) and a
  **fresh e-lite process** (new Tor circuits, in-memory block cache and
  provider qualification). Sparrow is closed before the run and the wallet is
  opened without using Test Connection, so no prefetch runs before the load.
- Hours and provider conditions differ between runs (testnet4 has few public
  servers); each measured configuration is reported with the number of
  qualified txid operators at the start.
- Wall time is measured from `wallet: conn=N opened` to the last `tx.get` of
  that connection. Sparrow keeps the connection open afterwards, so the
  connection-close time is longer and is not used.

## Results

| Run | Configuration | txid ops | Wall | txid | block | joined | local | cache |
|---|---|---:|---:|---:|---:|---:|---:|---:|
| 0-a | defaults | 2 | 709 s | 55 / 176 s | 63 / 361 s | — | 28 | 147 |
| 0-b | defaults | 3 | 620 s | 46 / 160 s | 81 / 453 s | — | 28 | 138 |
| 1-a | `prefetch_history_blocks = 16` (Test Connection first) | 3 | 285 s | 29 / 103 s | 34 / 175 s | — | 23 | 207 |
| 1-b | `prefetch_history_blocks = 16` | 3 | **254 s** | 23 / 69 s | 21 / 85 s | 36 / 92 s | 75 | 138 |
| 4-a | 1-b + `advertise_electrumx_compat = true` | 3 | 261 s | 47 / 301 s | 22 / 203 s | 197 / 1315 s | 27 | 1 |
| 5-a | 1-b + `tor_streams = 16`, `max_parallel_fetches = 24` | 3 | 296 s | 11 / 41 s | 26 / 138 s | 28 / 111 s | 80 | 148 |
| 7-a | `path = "block"` + `prefetch_history_blocks = 16` | 0 | 267 s | — | 31 / 153 s | 39 / 108 s | 94 | 129 |
| 7-b | `path = "block"` (prefetch default) | 0 | **257 s** | — | 34 / 144 s | 46 / 107 s | 92 | 121 |

`joined` means the wallet's `transaction.get` joined a block download the
prefetcher already had in flight instead of starting a second one. `local`
means the transaction came from a block already downloaded for another
transaction of the same block.

## Reading

- **Background history prefetch is the lever.** With it, the cold load drops
  from 620-709 s to 254-267 s (**-59 %**). It queues the blocks of the served
  history; the wallet's later `transaction.get` calls hit the block cache or
  runs in the block cache or
  join an in-flight download (36 joined in 1-b, 39-46 in block mode).
- **The load is serial.** Sum of `tx.get` latencies tracks the wall time
  (613 s over 620 s in 0-b; 245 s over 254 s in 1-b), so the only thing that
  helps is fewer and earlier external answers, not more request parallelism.
- **JSON-RPC batches do not help** (261 s): 81 batches with up to 35 items ran
  in parallel, but they share the same Tor capacity. Average `tx.get` latency
  rose from 0.8 s to 6.2 s and external jobs grew from 177 to 419.
- **16 Tor streams are worse** (296 s). The governor reached 16 without
  pausing, but 59 prefetch downloads and 11 Esplora attempts were aborted: a
  home Tor saturates above ~8.
- **Block-only mode is as fast and sends no txid.** 267 s with
  `prefetch_history_blocks = 16`, 257 s with the default window, and the load
  no longer depends on having three qualified txid operators (testnet4 only
  had 2-3, the cause of the 96 `txid_operators_insufficient` block starts in
  0-a).
- All prefetch runs downloaded ~155 blocks (~75 MiB) and verified them. The
  default 256-block window queues more jobs than the 16 window (403 versus 161
  prefetch jobs after de-duplication) but skips the ones whose transactions are
  already cached: **the traffic is the same**. The window does not need
  changing; it is not a bandwidth knob.

## Recommendation

On a pruned Core whose wallet transactions are below the prune point:

```toml
[rawtx]
path = "block"                 # whole blocks only: no wallet txid leaves the node
prefetch_history_blocks = 16   # start the history blocks early
```

Measured at 267 s on testnet4 versus 620-709 s with the defaults, with the
strongest privacy setting of the three external paths. The default window
(256) measures the same and needs no change.

Absolute times are testnet4-specific (scarce, slow public servers). Mainnet has
more qualified txid operators, so the txid-first default should close the gap
there; the mainnet cold load is still pending.
