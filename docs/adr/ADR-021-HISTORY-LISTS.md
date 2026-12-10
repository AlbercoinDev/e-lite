# ADR-021 — History as per-script append lists (schema v2)

- Status: implemented on branch `schema-v2-merge-history` (2026-12-09), not
  released; the from-zero size measurement is pending.
- Supersedes the `scripthash[0..16]` plan sketched in AUD-130.

## Context

The v1 index stored one row per `(script, transaction)`:

- `history` key `script(32) + height(4) + tx_pos(4)` (40 B) + value 18 B.
- `tx_occurrences` key `txid(32) + height(4) + tx_pos(4)` (40 B).

On mainnet that is ~260 GiB, which dominates the minimal-disk goal (AUD-130).
The obvious saving was truncating the script hash to 16 bytes, but two
features read the full hash back from the key: the decoy-wallet picker
(`script_at_or_after`, AUD-163) and `e-lite doctor history <hash>`. A truncated
key would also stop the reader from proving that a row belongs to the
requested script. Keeping the full hash and packing the list instead is the
design Fulcrum uses at mainnet scale.

## Decision

`history` becomes one row per script, appended with a RocksDB associative
merge operator (concatenation):

- Key: the full 32-byte script hash (decoy selection, doctor and exact
  attribution keep working unchanged).
- Value: a list of 6-byte entries in transaction order. Entry = `txnum`
  (40 bits, big-endian) + one flags byte. Bit 0 is "this transaction spent
  from the script", the only bit `outpoint_status` needs; `received_sat` and
  `spent_sat` are not stored (the oracle checks amounts through the UTXO set).
- The writer appends one merge per touched script per block. There is no
  read-modify-write in the forward path, so a 512-block commit batch is safe:
  RocksDB keeps the operands in order and merges them at read/compaction time.
- Rewind truncates each touched script's list at the block's `txnum_base`
  (`truncate_history_before`); entries are ordered, so the cut is a tail
  truncation. `rewind_to` commits one block at a time, so the read sees the
  previous commit.
- `txnum -> (height, tx_pos)` comes from `blkinfo`, an in-memory
  `Vec<u64>` of `txnum_base` per height loaded from `blocks` on open and
  updated on commit/rewind (~34 MB at 4M blocks).

`tx_occurrences` becomes `txid[0..8] + txnum(5)` (13 B, row per occurrence).
Keys are verified against `txids.dat` on every read, which resolves prefix
collisions and BIP30 exactly without storing the txid twice.

`utxo` and `utxo_by_script` are unchanged in this v2 decision: their key is the
exact outpoint and the script hash is needed to apply a block. Schema v3
(unreleased) keeps the `history` layout but keys `utxo_by_script` by creation
txnum and drops the coinbase flag (see ADR-014); zstd on the bottommost level is
the measured follow-up.

Schema version is 2. There is **no migration**: a v1 database, a v1 snapshot
manifest and a read-only doctor open all refuse with an actionable message.
A new index is built from zero.

## Consequences

- History reads are a point `get` plus decoding (bounded by the wallet limit
  or `MAX_DECOY_HISTORY`); `doctor history` is O(1) and `history-top` scans
  scripts, not entries.
- The merge operator must be registered on **every** open, including the
  read-only `HistoryReader`; otherwise RocksDB fails on keys with pending
  operands.
- A hot script's value grows with its history (AUD-198's 1.3M-entry script is
  ~7.8 MB). Reads are bounded after loading the value; chunking is a separate
  change if the measurement asks for it.
- During the IBD the LSM may hold unmerged operands; the size must be
  measured at the tip after compaction, not mid-sync.
- The 35 % gate from AUD-130 is now a measurement of the v2 index vs v1 on
  testnet4, plus per-family SST bytes from `/status.rocksdb.cf`.

## Evidence

- Fulcrum `src/Storage.h` documents `scripthash_history` as
  `scripthash_raw_bytes (32 bytes) -> ordered 6-byte txNums`; `src/Storage.cpp`
  appends with `batch.Merge()` and a `ConcatOperator`. Its README reported
  133 GB in Aug 2023; a 2026 report at ~961k puts it at ~190 GB. e-lite's own
  measurements are in [`benchmarks/schema-v3.md`](../benchmarks/schema-v3.md).
- rust-rocksdb 0.24 exposes `set_merge_operator_associative`
  (`src/db_options.rs`), the associative concatenation case.
- Unit tests: `el-store` merge order/reopen/compaction, digest independent of
  merge grouping, occurrence prefix collision + BIP30, old-schema refusal;
  `el-index` reorg rewind and 100k-transaction oracle parity.
