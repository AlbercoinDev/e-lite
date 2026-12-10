# ADR-014 — Two UTXO indexes, no `balances` table

**Date:** 2026-11-01 · **Status:** accepted

## Context
The original schema keyed `utxo` by `(txid, vout)` and kept a materialized
`balances` table. Spending needs the outpoint lookup, but `listunspent` and
`get_balance` need enumeration **by script**, which the outpoint index cannot do.
The balance table also duplicated writes and could diverge from the UTXO set.

## Decision
- `utxo (txid, vout) -> value, script_hash, creation_txnum` (45 bytes).
- `utxo_by_script (script_hash, creation_txnum, vout) -> value` (41-byte key,
  8-byte value); height and position are derived from the in-memory `blkinfo`.
- `get_balance` sums the script range without resolving txids; `listunspent`
  iterates it and resolves the outpoint through `txids.dat`.
- No `balances` table. Balance is always derived from spendable coins.
- **BIP30 guard:** the historical duplicate coinbases (blocks 91,812/91,842
  and 91,722/91,880) share txid, script and vout and are unspent. Because the
  script key now contains the txnum, the writer must delete the old script row
  and push the overwritten UTXO into the block's undo `spent` list before it
  creates the new one; otherwise `balance`/`listunspent` would count 100 BTC.
  `revert_block` deletes created rows first and restores spent rows after, so a
  reorg restores the original coinbase. Covered by
  `duplicate_coinbase_replaces_the_utxo_row_and_survives_reorg`.

## Consequences
- Two writes and two deletes per output (the second value is 8 bytes; schema v3
  keys it by the creation txnum).
- No divergence invariant to maintain.
- Balance for scripts with very many UTXOs is O(n); a cache can be added later
  if measurements demand it.

## Evidence
Oracle parity over 100k occurrences (balances and UTXO sets compared per
script); `blockchain.scripthash.get_balance` fixture.
