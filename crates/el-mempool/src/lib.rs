//! Reconstructible mempool overlay.
//!
//! Core remains the source of truth. We poll the txid list (`getrawmempool
//! false`) and, only when it changed, fetch the entry and raw transaction of
//! each **new** txid in batches (AUD-138: the verbose listing of the whole
//! mempool every 3 s was tens of MB of JSON on mainnet). Confirmed prevouts
//! are cached while the index tip is unchanged. Then we build:
//! - per-script history and balance deltas,
//! - mempool UTXOs and spent outpoints (including chained transactions),
//! - a fee histogram for Electrum.
//!
//! Nothing is persisted: the overlay is rebuilt from Core after a restart.

use el_model::{Hash32, Outpoint, ScriptHash};
use el_rpc::CoreClient;
use el_store::Store;
use std::collections::{HashMap, HashSet};
use std::fmt;

#[derive(Debug)]
pub struct MempoolError(pub String);

impl fmt::Display for MempoolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "mempool: {}", self.0)
    }
}

impl std::error::Error for MempoolError {}

impl From<el_rpc::CoreError> for MempoolError {
    fn from(e: el_rpc::CoreError) -> Self {
        MempoolError(e.to_string())
    }
}

impl From<el_store::StoreError> for MempoolError {
    fn from(e: el_store::StoreError) -> Self {
        MempoolError(e.to_string())
    }
}

pub type Result<T> = std::result::Result<T, MempoolError>;

#[derive(Clone)]
pub struct MempoolTx {
    pub txid: Hash32,
    pub fee_sat: u64,
    pub vsize: u64,
    /// Core's `getrawmempool true` entry time (epoch seconds); 0 if unknown.
    pub time: u64,
    /// Per-script (received_sat, spent_sat) for this transaction.
    pub effects: HashMap<ScriptHash, (u64, u64)>,
    pub outputs: Vec<(Outpoint, ScriptHash, u64)>,
    /// Electrum height: 0 when all inputs are confirmed, -1 when the tx
    /// depends on another unconfirmed transaction.
    pub height: i32,
}

#[derive(Clone, Default)]
pub struct Mempool {
    txs: HashMap<Hash32, MempoolTx>,
    /// Raw transactions retained between polls so new entries are incremental.
    raw: HashMap<Hash32, bitcoin::Transaction>,
    /// Core's per-transaction data, retained like `raw`: (vsize, fee, time).
    meta: HashMap<Hash32, (u64, u64, u64)>,
    /// Confirmed prevouts already read from the index, valid for `prevouts_tip`.
    prevouts: HashMap<Outpoint, (ScriptHash, u64)>,
    prevouts_tip: Option<(u32, Hash32)>,
    by_script: HashMap<ScriptHash, Vec<Hash32>>,
    spending: HashSet<Outpoint>,
    /// Reverse map for `blockchain.outpoint.*`: outpoint -> spending txid.
    spent_by: HashMap<Outpoint, Hash32>,
    histogram: Vec<(f64, u64)>,
    version: u64,
    unresolved_inputs: u64,
    /// Scripts whose mempool view changed in the last refresh.
    last_touched: HashSet<ScriptHash>,
}

impl Mempool {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn version(&self) -> u64 {
        self.version
    }

    pub fn len(&self) -> usize {
        self.txs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.txs.is_empty()
    }

    pub fn fee_histogram(&self) -> Vec<(f64, u64)> {
        self.histogram.clone()
    }

    pub fn unresolved_inputs(&self) -> u64 {
        self.unresolved_inputs
    }

    /// Scripts whose mempool history/balance changed in the last successful
    /// refresh. Used by the notifier dirty-set.
    pub fn last_touched(&self) -> &HashSet<ScriptHash> {
        &self.last_touched
    }

    /// Confirmed UTXOs spent by a mempool transaction must not be listed as
    /// unspent, and their value is part of the unconfirmed delta.
    pub fn is_spent(&self, op: &Outpoint) -> bool {
        self.spending.contains(op)
    }

    /// The transaction spending `op`, if it is still unconfirmed.
    pub fn spender(&self, op: &Outpoint) -> Option<(Hash32, i32)> {
        self.spent_by
            .get(op)
            .and_then(|txid| self.txs.get(txid).map(|tx| (*txid, tx.height)))
    }

    /// Look up a mempool transaction by txid.
    pub fn tx(&self, txid: &Hash32) -> Option<&MempoolTx> {
        self.txs.get(txid)
    }

    /// The raw transaction in the published mempool view. Do not use a raw
    /// entry that has not made it into the coherent derived view yet.
    pub fn raw_tx(&self, txid: &Hash32) -> Option<&bitcoin::Transaction> {
        self.txs.get(txid)?;
        self.raw.get(txid)
    }

    /// The last `limit` transactions to enter the mempool, newest first.
    pub fn recent(&self, limit: usize) -> Vec<(Hash32, u64, u64)> {
        let mut out: Vec<(Hash32, u64, u64, u64)> = self
            .txs
            .values()
            .map(|tx| (tx.txid, tx.fee_sat, tx.vsize, tx.time))
            .collect();
        out.sort_by(|a, b| b.3.cmp(&a.3).then_with(|| a.0.cmp(&b.0)));
        out.truncate(limit);
        out.into_iter()
            .map(|(txid, fee, vsize, _)| (txid, fee, vsize))
            .collect()
    }

    /// Unconfirmed transactions touching `script`: (txid, fee, electrum height).    ///
    /// The order is the canonical Electrum status order: `(-height, txid)`, so
    /// height 0 (all inputs confirmed) comes before height -1 (unconfirmed
    /// parent), then by txid.  The status hash and `get_mempool` must agree.
    pub fn history(&self, script: ScriptHash) -> Vec<(Hash32, u64, i32)> {
        let mut out: Vec<(Hash32, u64, i32)> = self
            .by_script
            .get(&script)
            .map(|v| {
                v.iter()
                    .filter_map(|txid| {
                        self.txs
                            .get(txid)
                            .map(|tx| (tx.txid, tx.fee_sat, tx.height))
                    })
                    .collect()
            })
            .unwrap_or_default();
        out.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.0.cmp(&b.0)));
        out
    }

    /// Net unconfirmed balance change for `script` (received - spent).
    pub fn balance_delta(&self, script: ScriptHash) -> i64 {
        let mut delta = 0i64;
        for tx in self
            .by_script
            .get(&script)
            .into_iter()
            .flatten()
            .filter_map(|id| self.txs.get(id))
        {
            if let Some((recv, spent)) = tx.effects.get(&script) {
                delta += *recv as i64 - *spent as i64;
            }
        }
        delta
    }

    /// Mempool outputs for `script` that are not spent by another mempool tx.
    pub fn utxos(&self, script: ScriptHash) -> Vec<(Outpoint, u64)> {
        let mut out = Vec::new();
        for tx in self
            .by_script
            .get(&script)
            .into_iter()
            .flatten()
            .filter_map(|id| self.txs.get(id))
        {
            for (op, sh, value) in &tx.outputs {
                if *sh == script && !self.spending.contains(op) {
                    out.push((*op, *value));
                }
            }
        }
        out.sort_by_key(|(op, _)| *op);
        out
    }

    /// Whether Core's txid list differs from the current overlay. Cheap: no
    /// clone, no RPC.
    pub fn differs_from(&self, ids: &HashSet<Hash32>) -> bool {
        ids.len() != self.txs.len() || ids.iter().any(|id| !self.txs.contains_key(id))
    }

    /// Poll Core and rebuild the overlay if the mempool changed.
    pub fn refresh(&mut self, core: &CoreClient, store: &Store) -> Result<bool> {
        self.refresh_while(core, store, &|| false)
    }

    /// Like `refresh`, stopping between RPC chunks and rebuild passes when
    /// `stop` returns true. A stopped refresh changes nothing and returns
    /// `Ok(false)`.
    pub fn refresh_while(
        &mut self,
        core: &CoreClient,
        store: &Store,
        stop: &dyn Fn() -> bool,
    ) -> Result<bool> {
        if stop() {
            return Ok(false);
        }
        let ids = mempool_ids(core)?;
        self.refresh_with_ids_while(&ids, core, store, stop)
    }

    /// Like `refresh`, with the txid list already fetched by the caller.
    pub fn refresh_with_ids(
        &mut self,
        ids: &HashSet<Hash32>,
        core: &CoreClient,
        store: &Store,
    ) -> Result<bool> {
        self.refresh_with_ids_while(ids, core, store, &|| false)
    }

    /// Like `refresh_with_ids`, stopping between RPC chunks and rebuild passes.
    pub fn refresh_with_ids_while(
        &mut self,
        ids: &HashSet<Hash32>,
        core: &CoreClient,
        store: &Store,
        stop: &dyn Fn() -> bool,
    ) -> Result<bool> {
        if stop() {
            return Ok(false);
        }
        if !self.differs_from(ids) {
            self.last_touched.clear();
            return Ok(false);
        }
        // Fetch the new transactions before touching the overlay: a stop
        // between chunks leaves the published state as it was.
        let missing: Vec<String> = ids
            .iter()
            .filter(|t| !self.raw.contains_key(*t))
            .map(|t| t.to_hex())
            .collect();
        let mut fetched_raw: HashMap<Hash32, bitcoin::Transaction> = HashMap::new();
        let mut fetched_meta: HashMap<Hash32, (u64, u64, u64)> = HashMap::new();
        for chunk in missing.chunks(100) {
            if stop() {
                return Ok(false);
            }
            let entries = core.batch_mempool_entries(chunk)?;
            if stop() {
                return Ok(false);
            }
            let hexes = core.batch_raw_transactions(chunk)?;
            if stop() {
                return Ok(false);
            }
            for ((txid_hex, entry), maybe_hex) in chunk.iter().zip(entries).zip(hexes) {
                // Left the mempool between the listing and this call.
                let (Some(entry), Some(hex)) = (entry, maybe_hex) else {
                    continue;
                };
                let Ok(bytes) = hex::decode(&hex) else {
                    continue;
                };
                let Ok(tx) = bitcoin::consensus::deserialize::<bitcoin::Transaction>(&bytes) else {
                    continue;
                };
                let Ok(txid) = Hash32::from_hex(txid_hex) else {
                    continue;
                };
                let fee_sat = entry
                    .fees
                    .as_ref()
                    .map(|f| (f.base * 100_000_000.0).round() as u64)
                    .unwrap_or(0);
                fetched_meta.insert(txid, (entry.vsize, fee_sat, entry.time));
                fetched_raw.insert(txid, tx);
            }
        }
        if stop() {
            return Ok(false);
        }
        let tip = store
            .committed_tip()
            .ok()
            .flatten()
            .map(|t| (t.height, t.block_hash));
        if stop() {
            return Ok(false);
        }
        if tip != self.prevouts_tip {
            self.prevouts.clear();
            self.prevouts_tip = tip;
        }
        let inputs: Vec<(Hash32, &bitcoin::Transaction, (u64, u64, u64))> = {
            let mut inputs = Vec::with_capacity(ids.len());
            for (txid, tx) in &self.raw {
                if !ids.contains(txid) {
                    continue;
                }
                let meta = self
                    .meta
                    .get(txid)
                    .copied()
                    .or_else(|| fetched_meta.get(txid).copied())
                    .unwrap_or((0, 0, 0));
                inputs.push((*txid, tx, meta));
            }
            for (txid, tx) in &fetched_raw {
                let meta = fetched_meta
                    .get(txid)
                    .copied()
                    .or_else(|| self.meta.get(txid).copied())
                    .unwrap_or((0, 0, 0));
                inputs.push((*txid, tx, meta));
            }
            inputs
        };
        let Some(views) = build_views(&inputs, &mut self.prevouts, store, stop) else {
            return Ok(false);
        };
        drop(inputs);
        // Drop vanished transactions, fetch only the new ones (in batches).
        self.raw.retain(|txid, _| ids.contains(txid));
        self.meta.retain(|txid, _| ids.contains(txid));
        self.raw.extend(fetched_raw);
        self.meta.extend(fetched_meta);
        self.publish_views(views);
        Ok(true)
    }

    /// Rebuild the derived views from `raw` + `meta`. Confirmed prevouts are
    /// read from the index once and reused while its tip does not change.
    #[cfg(test)]
    fn rebuild(&mut self, store: &Store) {
        let tip = store
            .committed_tip()
            .ok()
            .flatten()
            .map(|t| (t.height, t.block_hash));
        if tip != self.prevouts_tip {
            self.prevouts.clear();
            self.prevouts_tip = tip;
        }
        let inputs: Vec<(Hash32, &bitcoin::Transaction, (u64, u64, u64))> = self
            .raw
            .iter()
            .map(|(txid, tx)| (*txid, tx, self.meta.get(txid).copied().unwrap_or((0, 0, 0))))
            .collect();
        if let Some(views) = build_views(&inputs, &mut self.prevouts, store, &|| false) {
            drop(inputs);
            self.publish_views(views);
        }
    }

    fn publish_views(&mut self, views: Views) {
        self.last_touched = touched_scripts(&self.txs, &views.txs);
        // Keep only prevouts still spent by a mempool transaction.
        self.prevouts.retain(|op, _| views.spending.contains(op));
        self.txs = views.txs;
        self.by_script = views.by_script;
        self.spending = views.spending;
        self.spent_by = views.spent_by;
        self.unresolved_inputs = views.unresolved;
        self.histogram = build_histogram(&self.txs);
        self.version += 1;
    }
}

struct Views {
    txs: HashMap<Hash32, MempoolTx>,
    by_script: HashMap<ScriptHash, Vec<Hash32>>,
    spending: HashSet<Outpoint>,
    spent_by: HashMap<Outpoint, Hash32>,
    unresolved: u64,
}

/// Build the derived mempool views from a snapshot of `(txid, tx, meta)`.
/// Returns `None` when `stop` asks to abandon the rebuild.
fn build_views(
    inputs: &[(Hash32, &bitcoin::Transaction, (u64, u64, u64))],
    prevouts: &mut HashMap<Outpoint, (ScriptHash, u64)>,
    store: &Store,
    stop: &dyn Fn() -> bool,
) -> Option<Views> {
    if stop() {
        return None;
    }
    // All mempool outputs, so chained transactions resolve regardless of order.
    let mut outputs: HashMap<Outpoint, (ScriptHash, u64)> = HashMap::new();
    for (i, (txid, tx, _)) in inputs.iter().enumerate() {
        if i % 64 == 0 && stop() {
            return None;
        }
        for (vout, out) in tx.output.iter().enumerate() {
            outputs.insert(
                Outpoint {
                    txid: *txid,
                    vout: vout as u32,
                },
                (
                    ScriptHash::from_script(out.script_pubkey.as_bytes()),
                    out.value.to_sat(),
                ),
            );
        }
    }

    let mut txs: HashMap<Hash32, MempoolTx> = HashMap::new();
    let mut spending = HashSet::new();
    let mut spent_by: HashMap<Outpoint, Hash32> = HashMap::new();
    let mut unresolved = 0u64;
    for (i, (txid, tx, (vsize, fee_sat, time))) in inputs.iter().enumerate() {
        if i % 64 == 0 && stop() {
            return None;
        }
        let (vsize, fee_sat, time) = (*vsize, *fee_sat, *time);
        let mut effects: HashMap<ScriptHash, (u64, u64)> = HashMap::new();
        let mut all_inputs_confirmed = true;
        for input in &tx.input {
            if input.previous_output.is_null() {
                continue;
            }
            let op = Outpoint {
                txid: Hash32::from_hex(&input.previous_output.txid.to_string())
                    .unwrap_or(Hash32::ZERO),
                vout: input.previous_output.vout,
            };
            spent_by.insert(op, *txid);
            let from_mempool = outputs.get(&op).copied();
            let prev = from_mempool
                .or_else(|| prevouts.get(&op).copied())
                .or_else(|| {
                    let found = store
                        .get_utxo(&op)
                        .ok()
                        .flatten()
                        .map(|u| (u.script_hash, u.value_sat));
                    if let Some(v) = found {
                        prevouts.insert(op, v);
                    }
                    found
                });
            match prev {
                Some((script, value)) => {
                    if from_mempool.is_some() {
                        all_inputs_confirmed = false;
                    }
                    let e = effects.entry(script).or_default();
                    e.1 = e.1.saturating_add(value);
                    spending.insert(op);
                }
                None => {
                    all_inputs_confirmed = false;
                    unresolved += 1;
                }
            }
        }
        let mut tx_outputs = Vec::new();
        for (vout, out) in tx.output.iter().enumerate() {
            let script = ScriptHash::from_script(out.script_pubkey.as_bytes());
            let value = out.value.to_sat();
            let op = Outpoint {
                txid: *txid,
                vout: vout as u32,
            };
            let e = effects.entry(script).or_default();
            e.0 = e.0.saturating_add(value);
            tx_outputs.push((op, script, value));
        }
        txs.insert(
            *txid,
            MempoolTx {
                txid: *txid,
                fee_sat,
                vsize,
                time,
                effects,
                outputs: tx_outputs,
                height: if all_inputs_confirmed { 0 } else { -1 },
            },
        );
    }

    if stop() {
        return None;
    }
    let mut by_script: HashMap<ScriptHash, Vec<Hash32>> = HashMap::new();
    for (i, tx) in txs.values().enumerate() {
        if i % 64 == 0 && stop() {
            return None;
        }
        for script in tx.effects.keys() {
            by_script.entry(*script).or_default().push(tx.txid);
        }
    }
    for v in by_script.values_mut() {
        v.sort();
        v.dedup();
    }
    Some(Views {
        txs,
        by_script,
        spending,
        spent_by,
        unresolved,
    })
}

/// Core's current mempool txids (`getrawmempool false`).
pub fn mempool_ids(core: &CoreClient) -> Result<HashSet<Hash32>> {
    Ok(core
        .mempool_txids()?
        .iter()
        .filter_map(|t| Hash32::from_hex(t).ok())
        .collect())
}

/// Scripts whose mempool view changed between two snapshots: transactions
/// added/removed, and transactions whose Electrum height changed (an
/// unconfirmed parent became confirmed).
fn touched_scripts(
    old: &HashMap<Hash32, MempoolTx>,
    new: &HashMap<Hash32, MempoolTx>,
) -> HashSet<ScriptHash> {
    let mut touched = HashSet::new();
    for (txid, old_tx) in old {
        match new.get(txid) {
            Some(new_tx) if old_tx.height != new_tx.height => {
                touched.extend(new_tx.effects.keys().copied());
            }
            Some(_) => {}
            None => {
                touched.extend(old_tx.effects.keys().copied());
            }
        }
    }
    for (txid, new_tx) in new {
        if !old.contains_key(txid) {
            touched.extend(new_tx.effects.keys().copied());
        }
    }
    touched
}

fn build_histogram(txs: &HashMap<Hash32, MempoolTx>) -> Vec<(f64, u64)> {
    let mut buckets: HashMap<u64, u64> = HashMap::new();
    for tx in txs.values() {
        if tx.vsize == 0 {
            continue;
        }
        let rate = tx.fee_sat as f64 / tx.vsize as f64;
        // 0.1 sat/vB granularity, capped at 10_000 sat/vB.
        let key = ((rate * 10.0).round() as u64).min(100_000);
        *buckets.entry(key).or_insert(0) += tx.vsize;
    }
    let mut out: Vec<(f64, u64)> = buckets
        .into_iter()
        .map(|(k, v)| (k as f64 / 10.0, v))
        .collect();
    out.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    out.truncate(200);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use bitcoin::absolute::LockTime;
    use bitcoin::transaction::Version;
    use bitcoin::{
        Amount, OutPoint as BOutPoint, ScriptBuf, Sequence, Transaction, TxIn, TxOut, Witness,
    };
    use el_model::{IndexedTip, UtxoValue};
    use el_store::Store;
    use std::path::PathBuf;
    use std::time::SystemTime;

    fn tmp(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "e-lite-mempool-{name}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }

    fn make_tx(spends: &[(String, u32)], outputs: &[(u64, u8)]) -> Transaction {
        Transaction {
            version: Version::TWO,
            lock_time: LockTime::ZERO,
            input: spends
                .iter()
                .map(|(txid, vout)| TxIn {
                    previous_output: BOutPoint {
                        txid: txid.parse().unwrap(),
                        vout: *vout,
                    },
                    script_sig: ScriptBuf::new(),
                    sequence: Sequence::MAX,
                    witness: Witness::new(),
                })
                .collect(),
            output: outputs
                .iter()
                .map(|(value, byte)| TxOut {
                    value: Amount::from_sat(*value),
                    script_pubkey: ScriptBuf::from_bytes(vec![*byte]),
                })
                .collect(),
        }
    }

    fn fake_tx(txid: Hash32, scripts: &[ScriptHash], height: i32) -> MempoolTx {
        let mut effects = HashMap::new();
        for script in scripts {
            effects.insert(*script, (1, 0));
        }
        MempoolTx {
            txid,
            fee_sat: 1,
            vsize: 1,
            time: 0,
            effects,
            outputs: Vec::new(),
            height,
        }
    }

    #[test]
    fn history_orders_mempool_by_height_then_txid() {
        let script = ScriptHash::from_script(b"order");
        let tx0a = Hash32([0x0a; 32]);
        let tx0b = Hash32([0x0b; 32]);
        let txm1 = Hash32([0x01; 32]);

        let mut mem = Mempool::new();
        mem.txs.insert(txm1, fake_tx(txm1, &[script], -1));
        mem.txs.insert(tx0a, fake_tx(tx0a, &[script], 0));
        mem.txs.insert(tx0b, fake_tx(tx0b, &[script], 0));
        // Deliberately out of order: `history` must canonicalise it.
        mem.by_script.insert(script, vec![txm1, tx0a, tx0b]);

        let order: Vec<Hash32> = mem
            .history(script)
            .into_iter()
            .map(|(txid, _, _)| txid)
            .collect();
        assert_eq!(order, vec![tx0a, tx0b, txm1]);
    }

    #[test]
    fn dirty_set_tracks_add_remove_and_height_change() {
        let a = ScriptHash::from_script(b"a");
        let b = ScriptHash::from_script(b"b");
        let c = ScriptHash::from_script(b"c");
        let t1 = Hash32([1; 32]);
        let t2 = Hash32([2; 32]);
        let t3 = Hash32([3; 32]);

        let old = HashMap::from([(t1, fake_tx(t1, &[a], 0)), (t2, fake_tx(t2, &[b], -1))]);
        let new = HashMap::from([
            (t1, fake_tx(t1, &[a], 0)),
            (t2, fake_tx(t2, &[b], 0)),
            (t3, fake_tx(t3, &[c], 0)),
        ]);
        let touched = touched_scripts(&old, &new);
        assert!(touched.contains(&b), "height change must be dirty");
        assert!(touched.contains(&c), "added tx must be dirty");
        assert!(!touched.contains(&a), "unchanged tx must stay clean");

        let removed = touched_scripts(&new, &old);
        assert!(removed.contains(&c), "removed tx must be dirty");
    }

    #[test]
    fn indexes_chained_mempool_transactions() {
        let dir = tmp("chain");
        let store = Store::open(&dir).unwrap();
        let script_a = ScriptHash::from_script(&[0xaa]);
        let script_b = ScriptHash::from_script(&[0xbb]);
        let confirmed = Outpoint {
            txid: Hash32([0x11; 32]),
            vout: 0,
        };
        let mut batch = Store::batch();
        store
            .put_utxo(
                &mut batch,
                &confirmed,
                &UtxoValue {
                    value_sat: 1000,
                    script_hash: script_a,
                    creation_txnum: 1,
                },
            )
            .unwrap();
        store
            .commit_tip_only(
                batch,
                &IndexedTip {
                    height: 1,
                    block_hash: Hash32([0x22; 32]),
                    schema_version: el_model::codec::SCHEMA_VERSION,
                    txnum: 0,
                },
            )
            .unwrap();

        let parent = make_tx(&[("11".repeat(32), 0)], &[(900, 0xbb)]);
        let parent_id = Hash32::from_hex(&parent.compute_txid().to_string()).unwrap();
        let parent_hex = parent_id.to_hex();
        let child = make_tx(&[(parent_hex, 0)], &[(800, 0xaa)]);
        let child_id = Hash32::from_hex(&child.compute_txid().to_string()).unwrap();

        // Build the overlay through the same code path as refresh, injecting raw
        // transactions and Core's entry data instead of calling Core.
        let mut m = Mempool::new();
        m.raw = HashMap::from([(parent_id, parent), (child_id, child)]);
        m.meta = HashMap::from([(parent_id, (200, 100, 0)), (child_id, (200, 100, 0))]);
        m.rebuild(&store);
        assert!(!m.differs_from(&HashSet::from([parent_id, child_id])));
        assert!(m.differs_from(&HashSet::from([parent_id])));

        assert_eq!(m.len(), 2);
        assert!(m.is_spent(&confirmed));
        assert_eq!(m.balance_delta(script_a), -200);
        assert_eq!(m.balance_delta(script_b), 0);
        assert_eq!(m.utxos(script_a).len(), 1);
        assert_eq!(m.utxos(script_b).len(), 0);
        let hist = m.history(script_a);
        assert_eq!(hist.len(), 2);
        // The child spends an unconfirmed parent, so its Electrum height is -1.
        assert!(hist.iter().any(|(_, _, h)| *h == -1));
        assert!(hist.iter().any(|(_, _, h)| *h == 0));
        assert!(!m.fee_histogram().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn confirmed_prevouts_are_cached_until_the_tip_moves() {
        // AUD-138: a rebuild must not re-read every confirmed prevout from
        // the index while the tip is unchanged, and must re-read after.
        let dir = tmp("prevout-cache");
        let store = Store::open(&dir).unwrap();
        let script = ScriptHash::from_script(&[0xaa]);
        let confirmed = Outpoint {
            txid: Hash32([0x11; 32]),
            vout: 0,
        };
        let value = UtxoValue {
            value_sat: 1000,
            script_hash: script,
            creation_txnum: 1,
        };
        let tip = |h: u32| IndexedTip {
            height: h,
            block_hash: Hash32([h as u8; 32]),
            schema_version: el_model::codec::SCHEMA_VERSION,
            txnum: 0,
        };
        let mut batch = Store::batch();
        store.put_utxo(&mut batch, &confirmed, &value).unwrap();
        store.commit_tip_only(batch, &tip(1)).unwrap();

        let tx = make_tx(&[("11".repeat(32), 0)], &[(900, 0xbb)]);
        let txid = Hash32::from_hex(&tx.compute_txid().to_string()).unwrap();
        let mut m = Mempool::new();
        m.raw = HashMap::from([(txid, tx)]);
        m.meta = HashMap::from([(txid, (150, 100, 7))]);
        m.rebuild(&store);
        assert_eq!(m.balance_delta(script), -1000);
        assert_eq!(m.tx(&txid).unwrap().time, 7);

        // Remove the UTXO from the index without moving the tip: the cached
        // prevout still resolves, so the index was not read again.
        let mut batch = Store::batch();
        store
            .delete_utxo(&mut batch, &confirmed, script, 1)
            .unwrap();
        store.commit_tip_only(batch, &tip(1)).unwrap();
        m.rebuild(&store);
        assert_eq!(m.balance_delta(script), -1000);
        assert_eq!(m.unresolved_inputs(), 0);

        // A new tip invalidates the cache: the prevout is read again.
        store.commit_tip_only(Store::batch(), &tip(2)).unwrap();
        m.rebuild(&store);
        assert_eq!(m.unresolved_inputs(), 1);
        assert_eq!(m.balance_delta(script), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn read_http_body(stream: &mut std::net::TcpStream) -> Vec<u8> {
        use std::io::Read;
        let mut buf = Vec::new();
        let mut tmp = [0u8; 4096];
        let header_end = loop {
            let n = stream.read(&mut tmp).unwrap();
            assert!(n > 0);
            buf.extend_from_slice(&tmp[..n]);
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break pos + 4;
            }
        };
        let headers = String::from_utf8_lossy(&buf[..header_end]).to_ascii_lowercase();
        let length = headers
            .lines()
            .find_map(|line| line.strip_prefix("content-length:"))
            .and_then(|v| v.trim().parse::<usize>().ok())
            .unwrap_or(0);
        while buf.len() < header_end + length {
            let n = stream.read(&mut tmp).unwrap();
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&tmp[..n]);
        }
        buf[header_end..].to_vec()
    }

    #[test]
    fn refresh_while_stops_between_rpc_chunks() {
        use el_rpc::CoreConfig;
        use std::io::Write;
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use std::sync::Arc;
        use std::time::Duration;

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_server = Arc::clone(&stop);
        let requests = Arc::new(AtomicUsize::new(0));
        let requests_server = Arc::clone(&requests);
        let txids: Vec<String> = (1..=101u64).map(|i| format!("{i:064x}")).collect();
        let ids_json = txids
            .iter()
            .map(|t| format!("\"{t}\""))
            .collect::<Vec<_>>()
            .join(",");
        let null_batch = (0..100)
            .map(|i| format!("{{\"result\":null,\"error\":null,\"id\":{i}}}"))
            .collect::<Vec<_>>()
            .join(",");
        let null_batch = format!("[{null_batch}]");
        let server = std::thread::spawn(move || {
            let mut idle_after_stop = None;
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            while std::time::Instant::now() < deadline {
                match listener.accept() {
                    Ok((mut sock, _)) => {
                        sock.set_nonblocking(false).unwrap();
                        sock.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
                        let body = String::from_utf8_lossy(&read_http_body(&mut sock)).to_string();
                        let n = requests_server.fetch_add(1, Ordering::SeqCst) + 1;
                        let (resp_body, is_stop) = if body.contains("getrawmempool") {
                            (
                                format!(
                                    "{{\"result\":[{ids_json}],\"error\":null,\"id\":\"e-lite\"}}"
                                ),
                                false,
                            )
                        } else {
                            (null_batch.clone(), n >= 3)
                        };
                        if is_stop {
                            stop_server.store(true, Ordering::Release);
                            idle_after_stop = Some(std::time::Instant::now());
                        }
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                            resp_body.len(),
                            resp_body
                        );
                        sock.write_all(resp.as_bytes()).unwrap();
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        if idle_after_stop
                            .is_some_and(|at| at.elapsed() > Duration::from_millis(200))
                        {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });

        let dir = tmp("refresh-stop");
        let store = Store::open(&dir).unwrap();
        let core = CoreClient::connect(&CoreConfig {
            rpc_url: format!("http://127.0.0.1:{port}"),
            cookie_file: None,
            core_datadir: None,
            rpc_user: Some("user".to_string()),
            rpc_password: Some("pass".to_string()),
            chain: el_model::Chain::Regtest,
            timeout: Duration::from_secs(2),
        })
        .unwrap();
        let mut mem = Mempool::new();
        let stop_client = Arc::clone(&stop);
        let started = std::time::Instant::now();
        let changed = mem
            .refresh_while(&core, &store, &|| stop_client.load(Ordering::Acquire))
            .unwrap();
        assert!(!changed);
        assert_eq!(
            requests.load(Ordering::SeqCst),
            3,
            "second chunk was skipped"
        );
        assert_eq!(mem.len(), 0);
        assert_eq!(mem.version(), 0);
        assert!(started.elapsed() < Duration::from_secs(2));
        server.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
