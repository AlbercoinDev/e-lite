# Benchmarks

Dated measurements, not capacity claims. Each document records its host,
build profile and corpus, so results are comparable only on the same machine.
Use `tests/bench/bench_ibd.sh` and `tests/bench/bench_index.sh` to reproduce
the synthetic runs, and `tests/bench/bench_node.sh` against a real node or
index.

| Document | Date | What it measures |
|---|---|---|
| [F0](F0.md) | 2026-11-01 | Storage, ingest and RPC on an 8 vCPU / 7.7 GiB HDD VM (regtest). |
| [F1](F1.md) | 2026-11-02 | Bulk `blk*.dat` ingest on the F0 host (one coinbase per block). |
| [F2](F2.md) | 2026-11-02 | From-zero startup, Core launch/wait and local pruned IBD (Spanish, alpha.10 base). |
| [Provider qualification](provider-qualification.md) | 2026-11-19 | Published 29.26.1 and 29.26.2, 239 synthetic transactions, fresh caches and simulated providers. |
| [Schema v2 on testnet4](schema-v2-testnet4.md) | 2026-12-09 | From-zero v1 vs v2 index at the same testnet4 tip: per-family SST and disk, processor/UTXO split. |
| [Schema v3](schema-v3.md) | 2026-12-10 | Settled v2 measurements, v3 layout and the measured encoding deltas; from-zero mainnet pending. |
| [Cold load with a pruned Core](cold-load-pruned-core.md) | 2026-12-09 | Cold Sparrow load with `prune_mib = 1` on testnet4: defaults vs history prefetch, JSON-RPC batches, Tor streams and block-only mode. |
| [Mainnet IBD I/O](mainnet-ibd-io.md) | 2026-12-10 | Live from-zero mainnet bulk catch-up on the SATA N100: per-phase throughput, write amplification, flush stalls and the ranked list of app changes it implies. |

Mainnet numbers live in the release notes and in `docs/TUNING.md` when they are
measured on a real pruned node; they are not extrapolated from these files.
