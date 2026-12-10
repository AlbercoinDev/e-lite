# Schema v3 — layout, settled size and expectations (2026-12-10)

Status: **branch `perf/size-compaction`, no from-zero mainnet run yet.** This
document records the measurements that exist and separates them from the
estimates. It does not claim a mainnet IBD time or size.

## What v3 changes

| Family | v2 | v3 |
|---|---|---|
| `history` | one row per script; 6-byte `txnum`+flags entries | **unchanged** |
| `tx_occurrences` | `txid[0..8] + txnum` (13 B) | `txid[0..5] + txnum` (10 B) |
| `utxo` | `txid+vout -> value(8)+script(32)+height(4)+coinbase(1)` = 45 B | `txid+vout -> value(8)+script(32)+creation_txnum(5)` = 45 B |
| `utxo_by_script` | `script+txid+vout -> value+height` (68+12 B) | `script+creation_txnum+vout -> value` (41+8 B) |
| `coinbase` | stored in the UTXO values | removed (no reader used it) |

The UTXO script key now carries the creation txnum, so the height and position
come from the in-memory `blkinfo`; `listunspent` resolves the txid through
`txids.dat` and `balance` sums values without resolving outpoints. The BIP30
duplicate coinbases (blocks 91,812/91,842 and 91,722/91,880) are handled by
deleting the old script row and recording it in undo before the new one is
created. `meta.layout` refuses an intermediate v3 layout.

## Testnet4, measured on the v2 index (165,633 blocks, 14.97 M txs)

The published v2 index was **not settled**: it still had ~453 MB of obsolete
level-5 files/tombstones. Re-running the same database with a full forced
bottommost compaction gives:

| CF | published (LZ4, unsettled) | settled LZ4 | settled + Zstd bottommost |
|---|---:|---:|---:|
| blocks | 22.49 MB | 20.95 | 18.39 |
| tx_occurrences | 253.40 | 251.73 | **205.71** |
| history | 598.83 | 595.85 | **436.19** |
| utxo | 986.31 | 849.63 | **799.10** |
| utxo_by_script | 1,024.73 | 714.69 | **647.88** |
| undo | 0.61 | 0.61 | 0.51 |
| **SST total** | **2,886.39** | **2,433.45** | **2,107.77** |

`e-lite compact` on the same data (testnet4, 4 jobs) freed
**778,620,056 B (26.98 %)** in 368 s and left the committed tip unchanged.
With `txids.dat` (479.13 MB) the settled+Zstd total is ~2.59 GB.

Measured encoding deltas on the same data:

| Change | Result |
|---|---|
| `tx_occurrences` 8→5 B prefix | 205.71 → **156.02 MB** with Zstd (−24.2 %); 87 colliding prefixes, max 2, in 14.97 M rows |
| `history` 6→5 B packed entry | **+4.47 %** with Zstd (455.69 vs 436.18 MB) — rejected |
| `history` 5 B + separate bitmap | +0.71 % with Zstd — rejected |
| UTXO `txnum` | not measured from zero; the removed 32-byte txid is random, so the estimated testnet4 saving is ~390-430 MB and the mainnet saving ~4.5-5.0 GB |
| `coinbase` removal | ~2 B per UTXO in the two families plus 1 B in undo |

## Mainnet reference (8 Dec 2026)

- 1,492,856,374 transactions and 163,143,414 UTXOs (blockchain.info).
- The v2 settled+Zstd projection is ~125-140 GB of index; the safe v3 changes
  (`tx_occurrences` 5 B, UTXO txnum, no `coinbase`) bring it to roughly
  **115-130 GB**. These are estimates, not a from-zero measurement.
- The floor is structural: `txids.dat` is ~47.8 GB (32 B/tx) and the `history`
  keys are 32 B per script; dropping either changes the product (offline serve
  or the full-hash attribution that decoys and `doctor history` need).

## Fulcrum

Fulcrum's README says **133 GB for BTC as of Aug 2023** and requires
`txindex=1`; a 2026 report with the chain at ~961k puts it at **~190 GB**.
Its `scripthash_history` is the same 32-byte-key/6-byte-txnum design, but it
stores `scripthash_unspent` with a txnum+varint key and does not compress.
The old "102-135 GB" line is a 2022-2023 figure, not a current e-lite target.

## Pending

- From-zero testnet4 and mainnet with schema v3 (size and IBD time).
- The settled v1→v2 comparison (the published v2 number was unsettled).
- Wallet cold load on mainnet with the v3 index.
