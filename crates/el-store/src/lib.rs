//! RocksDB-backed storage for e-lite.
//!
//! One column family per logical family. Keys are fixed-size and big-endian so
//! lexicographic order equals numeric order. `txids.dat` is a flat append-only
//! file of 32-byte display-order TXIDs at `txnum * 32`.

use el_model::codec::{self, SCHEMA_VERSION};
use el_model::{
    BlockRecord, Chain, Hash32, IndexedTip, NetworkIdentity, Outpoint, ScriptHash, UndoRecord,
    UtxoValue,
};
use rocksdb::statistics::{Histogram, StatsLevel, Ticker};
use rocksdb::{
    BlockBasedOptions, BottommostLevelCompaction, Cache, ColumnFamilyDescriptor, CompactOptions,
    DBCompactionStyle, DBCompressionType, DBIteratorWithThreadMode, Direction, IteratorMode,
    MergeOperands, Options, ReadOptions, SliceTransform, UniversalCompactOptions, WriteBatch,
    WriteBufferManager, WriteOptions, DB,
};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::RwLock;
use std::time::Instant;

pub mod failpoints {
    //! Deterministic failure injection for crash tests (no env races).
    use std::sync::atomic::{AtomicU8, Ordering};
    pub const NONE: u8 = 0;
    pub const BEFORE_COMMIT: u8 = 1;
    pub const AFTER_COMMIT: u8 = 2;
    static STATE: AtomicU8 = AtomicU8::new(NONE);
    pub fn set(v: u8) {
        STATE.store(v, Ordering::SeqCst);
    }
    pub fn get() -> u8 {
        STATE.load(Ordering::SeqCst)
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct CompactionStats {
    pub pending_compaction_bytes: u64,
    pub running_compactions: u64,
    pub memtable_bytes: u64,
    pub block_cache_bytes: u64,
    pub sst_files_bytes: u64,
    pub table_readers_bytes: u64,
    /// Summed L0 file count across every column family. A growing value with
    /// one running compaction is the real flush/compaction stall signal.
    pub level0_files: u64,
    /// False when any per-CF property was unsupported or failed; a zero is
    /// then "unknown", not "empty".
    pub properties_ok: bool,
}

/// Descriptor plan for the RocksDB instance.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FdPlan {
    pub requested: i32,
    /// Value actually handed to RocksDB.
    pub effective: i32,
    /// Process soft `RLIMIT_NOFILE`, if it is finite.
    pub soft_limit: Option<u64>,
    /// Descriptors kept free for sockets, logs, RPC, providers and threads.
    pub reserve: u64,
    /// True when the requested value had to be reduced.
    pub capped: bool,
}

impl FdPlan {
    pub fn below_recommended(&self) -> bool {
        self.capped && self.effective < 2048
    }
}

/// Cap RocksDB's open-file target to what the process can really open.
///
/// `RLIMIT_NOFILE` can be `RLIM_INFINITY` (u64::MAX); casting that to a signed
/// integer yields -1 and used to collapse the target to the minimum. The
/// reserve covers client sockets, RPC, provider connections and log files, so
/// it must never be subtracted twice or overridden by a floor.
pub fn fd_plan(requested: i32, reserve: u64) -> FdPlan {
    fd_plan_with(requested, reserve, process_soft_nofile())
}

/// Process `RLIMIT_NOFILE`, or `None` when it is unlimited or unreadable.
fn process_soft_nofile() -> Option<u64> {
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // `rlim_t` is u64 on 64-bit and u32 on 32-bit; the conversion is only
    // redundant on the former.
    #[allow(clippy::useless_conversion)]
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) } == 0 {
        Some(u64::from(limit.rlim_cur))
    } else {
        None
    }
}

/// Pure form of [`fd_plan`], testable without touching process limits.
pub fn fd_plan_with(requested: i32, reserve: u64, soft: Option<u64>) -> FdPlan {
    let requested = requested.max(20);
    let (effective, capped) = match soft {
        // RLIM_INFINITY or an absurdly large limit: keep the request.
        None => (requested, false),
        Some(soft) if soft >= u64::MAX / 2 => (requested, false),
        Some(soft) => {
            let room = soft.saturating_sub(reserve);
            // RocksDB itself reserves 10 descriptors; never exceed the limit.
            let target = room.min(requested as u64).min(soft.saturating_sub(10));
            let target = target as i32;
            // RocksDB clamps anything below 20 up to 20, which would exceed a
            // tiny limit; in that case fail loudly instead of lying.
            (target.max(1), target < requested)
        }
    };
    FdPlan {
        requested,
        effective,
        soft_limit: soft.filter(|v| *v < u64::MAX / 2),
        reserve,
        capped,
    }
}

pub const CF_NAMES: [&str; 7] = [
    "meta",
    "blocks",
    "tx_occurrences",
    "history",
    "utxo",
    "utxo_by_script",
    "undo",
];

/// Flush and compaction pressure, read from RocksDB properties at a commit
/// boundary. The indexing gate uses it to decide which of the two heavy
/// writers (flush or compaction) gets the device.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct IoPressure {
    /// Immutable memtables waiting for a flush, summed across families.
    pub immutable_memtables: u64,
    /// Flushes currently running (DB-wide property, read once).
    pub running_flushes: u64,
    /// Summed L0 file count across every family.
    pub level0_files: u64,
    pub pending_compaction_bytes: u64,
}

impl IoPressure {
    /// A flush is in progress or queued: its bytes cannot wait without
    /// stopping the writers, so compaction should yield.
    pub fn flush_pending(&self) -> bool {
        self.immutable_memtables > 0 || self.running_flushes > 0
    }
}

/// Layout marker inside `meta`. It catches an index built with a different
/// width under the same SCHEMA_VERSION (the v3 branch changed the UTXO and
/// occurrence layouts before release).
const LAYOUT: &[u8] = b"v3-utxo45-occ10";

/// Largest data file. Bigger files mean fewer runs and less compaction
/// overhead during a bulk ingest; 256 MiB keeps the level fan-out small
/// without delaying the first compaction for too long.
const TARGET_FILE_SIZE_BASE: u64 = 256 * 1024 * 1024;

/// Upper levels stay on LZ4 for write throughput; the bottommost level holds
/// most of the bytes and is written once, so it uses Zstd. RocksDB reads a
/// database with mixed compression, so this is not a schema change.
const BOTTOMMOST_COMPRESSION: DBCompressionType = DBCompressionType::Zstd;

/// Families read by a prefix: the family and the prefix length. They get a
/// fixed-prefix extractor so the bloom filter answers "this key has no rows in
/// this SST" without a disk read (AUD-129). `history` is now a point lookup by
/// the whole 32-byte script hash, so it uses the default whole-key filter.
pub const PREFIX_CFS: [(&str, usize); 2] = [
    ("tx_occurrences", codec::OCCURRENCE_PREFIX_LEN),
    ("utxo_by_script", 32),
];

/// One confirmed history entry, with height and position resolved from
/// `blkinfo` (schema v2 stores only the transaction number and the flags).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HistoryEntry {
    pub height: u32,
    pub tx_pos: u32,
    pub spent: bool,
    pub flags: u8,
}

/// History rows of one script, in transaction order.
pub type HistoryRows = Vec<HistoryEntry>;

/// Merge operator that appends history entries. Concatenation is associative,
/// which is what `set_merge_operator_associative` needs.
const HISTORY_MERGE_NAME: &str = "e-lite-history-v2";

fn history_concat(
    _key: &[u8],
    existing: Option<&[u8]>,
    operands: &MergeOperands,
) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(existing.map_or(0, <[u8]>::len) + 6 * operands.len());
    if let Some(value) = existing {
        out.extend_from_slice(value);
    }
    for operand in operands {
        out.extend_from_slice(operand);
    }
    Some(out)
}

/// `txnum -> (height, tx_pos)`: one base per block, loaded from the `blocks`
/// family and kept in memory. A 40-bit transaction number is not enough to
/// recover the block on its own.
#[derive(Debug, Default)]
struct BlkInfo {
    bases: Vec<u64>,
    counts: Vec<u32>,
}

impl BlkInfo {
    fn push(&mut self, base: u64, count: u32) {
        self.bases.push(base);
        self.counts.push(count);
    }

    fn truncate(&mut self, heights: usize) {
        self.bases.truncate(heights);
        self.counts.truncate(heights);
    }

    fn locate(&self, txnum: u64) -> Option<(u32, u32)> {
        if self.bases.is_empty() {
            return None;
        }
        let idx = self.bases.partition_point(|base| *base <= txnum);
        if idx == 0 {
            return None;
        }
        let height = (idx - 1) as u32;
        let pos = txnum.checked_sub(self.bases[idx - 1])?;
        if pos >= self.counts[idx - 1] as u64 || pos > u32::MAX as u64 {
            return None;
        }
        Some((height, pos as u32))
    }
}

/// Rows of one script in the history family.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HistoryCount {
    pub rows: u64,
    pub first_height: u32,
    pub last_height: u32,
}

/// Result of a full scan of the history family.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HistoryTop {
    pub rows: u64,
    pub scripts: u64,
    /// Keys that are not `script(32) + height(4) + tx_pos(4)`.
    pub malformed: u64,
    /// Scripts with the most rows, largest first.
    pub top: Vec<(ScriptHash, HistoryCount)>,
}

/// Relative write pressure of each family. `utxo` and `history` dominate an
/// IBD; giving them a larger memtable avoids frequent flushes and commit
/// stalls. The total is still bounded by the shared WriteBufferManager.
const CF_WEIGHTS: [u32; 7] = [1, 2, 1, 4, 6, 4, 1];

fn weighted_write_buffer(total_bytes: usize, name: &str, max_buffers: usize) -> usize {
    let idx = CF_NAMES.iter().position(|n| *n == name).unwrap_or(0);
    let sum: u32 = CF_WEIGHTS.iter().sum();
    let budget = total_bytes / max_buffers.max(1);
    // The shared WriteBufferManager is the real total cap; per-CF sizes are
    // flush thresholds. The old 64 MiB clamp made `memtables_mib` a promise
    // the store could not keep (7 CFs x 64 MiB < 2 GiB).
    (budget.saturating_mul(CF_WEIGHTS[idx] as usize) / sum as usize).max(1)
}

#[derive(Debug)]
pub struct StoreError(pub String);

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "store error: {}", self.0)
    }
}

impl std::error::Error for StoreError {}

impl StoreError {
    /// RocksDB could not take its lock: another process still holds the
    /// database (typically a previous instance that was just killed and has
    /// not finished exiting). The open fails before touching any data, so a
    /// bounded retry is safe; every other error is final.
    pub fn is_lock_busy(&self) -> bool {
        self.0.contains("While lock file")
            || (self.0.contains("LOCK") && self.0.contains("Resource temporarily unavailable"))
    }
}

impl From<String> for StoreError {
    fn from(s: String) -> Self {
        StoreError(s)
    }
}

impl From<rocksdb::Error> for StoreError {
    fn from(e: rocksdb::Error) -> Self {
        StoreError(format!("rocksdb: {e}"))
    }
}

impl From<io::Error> for StoreError {
    fn from(e: io::Error) -> Self {
        StoreError(format!("io: {e}"))
    }
}

impl From<el_model::CodecError> for StoreError {
    fn from(e: el_model::CodecError) -> Self {
        StoreError(e.to_string())
    }
}

pub type Result<T> = std::result::Result<T, StoreError>;

fn err<T>(msg: impl Into<String>) -> Result<T> {
    Err(StoreError(msg.into()))
}

pub struct Store {
    db: DB,
    /// Kept so the block-cache capacity can be changed at runtime.
    cache: Cache,
    path: PathBuf,
    txids_path: PathBuf,
    txids: File,
    /// Keeps the memtable budget alive for the lifetime of the DB.
    write_buffer_manager: WriteBufferManager,
    /// Memtables per CF, used to recompute per-CF write_buffer_size on resize.
    max_write_buffers: usize,
    fd_plan: FdPlan,
    /// Paths that `disk_usage_bytes` must skip (for example a Core datadir
    /// nested inside the data directory).
    exclude: Vec<PathBuf>,
    /// Last commit split: txids append+fsync and RocksDB write.
    commit_txids_us: AtomicU64,
    commit_db_us: AtomicU64,
    /// The options handle with live statistics tickers/histograms (shared
    /// with the DB); kept so the debug log can query them at any time.
    rocksdb_opts: std::sync::Mutex<Options>,
    /// `txnum_base` per block, loaded from `blocks` on open. Schema v2 stores
    /// transaction numbers instead of heights; this is how they are resolved.
    blkinfo: RwLock<BlkInfo>,
}

/// Compression for the levels above the bottommost one. The bottommost level
/// always uses Zstd (`BOTTOMMOST_COMPRESSION`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreCompression {
    Lz4,
    Zstd,
}

impl StoreCompression {
    fn db_type(self) -> DBCompressionType {
        match self {
            StoreCompression::Lz4 => DBCompressionType::Lz4,
            StoreCompression::Zstd => DBCompressionType::Zstd,
        }
    }
}

/// Compaction strategy. Leveled is the default; universal is a candidate for
/// a write-bound single disk (lower write amplification, higher space
/// amplification). Changing it on an existing database re-compacts everything,
/// so it is an explicit opt-in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreCompactionStyle {
    Leveled,
    Universal,
}

/// Tunables for the RocksDB instance. `Store::open` uses conservative
/// defaults; the daemon can raise them from the config.
#[derive(Debug, Clone)]
pub struct StoreOptions {
    pub cache_bytes: usize,
    /// Total memtable budget across every column family (not per CF).
    pub write_buffer_total_bytes: usize,
    /// Memtables per column family.
    pub max_write_buffer_number: usize,
    pub max_total_wal_bytes: usize,
    pub max_open_files: i32,
    /// Descriptors kept free for everything that is not RocksDB.
    pub fd_reserve: u64,
    pub background_jobs: i32,
    /// Compression above the bottommost level. Bulk ingest is bound by the
    /// bytes each compaction rewrites, and the CPU is idle while it waits, so
    /// Zstd can be cheaper overall than LZ4 on a slow device.
    pub compression: StoreCompression,
    /// Cap for flush and compaction writes, in bytes per second (`0` disables
    /// it). The limiter is auto-tuned: it starts at this value and adapts.
    /// Flushes have priority over compactions, so a burst of compaction does
    /// not turn pipeline reads into multi-second waits.
    pub compaction_rate_bytes_per_sec: u64,
    /// `bytes_per_sync` for SST and WAL files.
    pub bytes_per_sync: u64,
    /// L0 files that trigger a compaction. A higher value batches more files
    /// into one job: fewer, larger rewrites and less write amplification, at
    /// the cost of more space amplification and a longer L0 tail.
    pub level0_trigger: i32,
    /// `max_bytes_for_level_multiplier`: how much bigger each level is than
    /// the previous one. Larger means fewer levels and fewer rewrites.
    pub level_multiplier: f64,
    /// `target_file_size_base` for SST files.
    pub target_file_size: u64,
    /// `max_bytes_for_level_base` for the leveled layout.
    pub max_bytes_for_level_base: u64,
    /// Compaction strategy.
    pub compaction_style: StoreCompactionStyle,
    /// Universal compaction: size ratio between sorted runs.
    pub universal_size_ratio: i32,
    /// Universal compaction: max size amplification percentage (100 = 2x the
    /// newest run; the RocksDB default is 200).
    pub universal_max_size_amplification_percent: i32,
    /// Paths skipped by `disk_usage_bytes` (Core datadir, logs, snapshots).
    pub exclude_paths: Vec<PathBuf>,
}

impl Default for StoreOptions {
    fn default() -> Self {
        StoreOptions {
            cache_bytes: 256 * 1024 * 1024,
            write_buffer_total_bytes: 256 * 1024 * 1024,
            max_write_buffer_number: 3,
            max_total_wal_bytes: 256 * 1024 * 1024,
            // Keep every SST reader open: table-cache churn shows up as random
            // read latency in prevout prefetch on large indexes.
            max_open_files: 8192,
            fd_reserve: 320,
            background_jobs: 4,
            compression: StoreCompression::Lz4,
            compaction_rate_bytes_per_sec: 0,
            bytes_per_sync: 1024 * 1024,
            level0_trigger: 4,
            level_multiplier: 10.0,
            target_file_size: TARGET_FILE_SIZE_BASE,
            max_bytes_for_level_base: 512 * 1024 * 1024,
            compaction_style: StoreCompactionStyle::Leveled,
            universal_size_ratio: 1,
            universal_max_size_amplification_percent: 200,
            exclude_paths: Vec::new(),
        }
    }
}

/// Per-column-family memtable size for a total budget. RocksDB applies the
/// write-buffer size to each CF, so multiplying by the number of families and
/// memtables is what actually consumes memory.
pub fn per_cf_write_buffer_bytes(
    total_bytes: usize,
    cf_count: usize,
    max_write_buffer_number: usize,
) -> usize {
    let slots = cf_count
        .max(1)
        .saturating_mul(max_write_buffer_number.max(1));
    let ideal = (total_bytes / slots).max(1);
    // The shared WriteBufferManager enforces the total; a per-CF cap here
    // would make the configured budget unreachable.
    ideal.max(1)
}

fn history_rows_of(value: &[u8]) -> Result<usize> {
    if value.len() % codec::HISTORY_ENTRY_LEN != 0 {
        return err("history value is not a multiple of 6 bytes");
    }
    Ok(value.len() / codec::HISTORY_ENTRY_LEN)
}

fn entry_txnum(value: &[u8], index: usize) -> Result<u64> {
    let off = index * codec::HISTORY_ENTRY_LEN;
    Ok(codec::parse_history_entry(&value[off..off + codec::HISTORY_ENTRY_LEN])?.0)
}

/// Rows of one script. Schema v2 keeps the whole list in one value, so this is
/// a point read instead of a prefix scan.
fn count_history(
    db: &DB,
    cf: &rocksdb::ColumnFamily,
    script: ScriptHash,
    info: &BlkInfo,
) -> Result<HistoryCount> {
    let Some(value) = db.get_cf(cf, codec::history_key(script))? else {
        return Ok(HistoryCount::default());
    };
    let rows = history_rows_of(&value)?;
    if rows == 0 {
        return Ok(HistoryCount::default());
    }
    let first = info
        .locate(entry_txnum(&value, 0)?)
        .ok_or_else(|| StoreError("history txnum is outside the block index".into()))?;
    let last = info
        .locate(entry_txnum(&value, rows - 1)?)
        .ok_or_else(|| StoreError("history txnum is outside the block index".into()))?;
    Ok(HistoryCount {
        rows: rows as u64,
        first_height: first.0,
        last_height: last.0,
    })
}

/// One pass over the whole history family. One row per script means the scan
/// visits scripts, not history entries; memory stays O(`top`).
fn top_history(
    db: &DB,
    cf: &rocksdb::ColumnFamily,
    top: usize,
    info: &BlkInfo,
) -> Result<HistoryTop> {
    let mut opts = ReadOptions::default();
    opts.set_total_order_seek(true);
    // A full scan must not evict the serving working set.
    opts.fill_cache(false);
    let mut out = HistoryTop::default();
    for item in db.iterator_cf_opt(cf, opts, IteratorMode::Start) {
        let (k, v) = item?;
        if k.len() != 32 {
            out.malformed += 1;
            continue;
        }
        let script = codec::parse_history_key(&k)?;
        let Ok(rows) = history_rows_of(&v) else {
            out.malformed += 1;
            continue;
        };
        if rows == 0 {
            out.malformed += 1;
            continue;
        }
        let Ok(first) = entry_txnum(&v, 0).and_then(|t| {
            info.locate(t)
                .ok_or_else(|| StoreError("history txnum is outside the block index".into()))
        }) else {
            out.malformed += 1;
            continue;
        };
        let Ok(last) = entry_txnum(&v, rows - 1).and_then(|t| {
            info.locate(t)
                .ok_or_else(|| StoreError("history txnum is outside the block index".into()))
        }) else {
            out.malformed += 1;
            continue;
        };
        out.rows += rows as u64;
        out.scripts += 1;
        let count = HistoryCount {
            rows: rows as u64,
            first_height: first.0,
            last_height: last.0,
        };
        if top > 0 && (out.top.len() < top || out.top.last().is_some_and(|l| l.1.rows < count.rows))
        {
            out.top.push((script, count));
            out.top.sort_by_key(|entry| std::cmp::Reverse(entry.1.rows));
            out.top.truncate(top);
        }
    }
    Ok(out)
}

/// One entry per block, read straight from the `blocks` family. The index is
/// contiguous by construction; a gap is an integrity error, never silently
/// skipped (heights would be wrong from there on).
fn load_blkinfo(db: &DB) -> Result<BlkInfo> {
    let cf = db
        .cf_handle("blocks")
        .ok_or_else(|| StoreError("missing column family blocks".to_string()))?;
    let mut opts = ReadOptions::default();
    opts.set_total_order_seek(true);
    opts.fill_cache(false);
    let mut info = BlkInfo::default();
    for (index, item) in db
        .iterator_cf_opt(cf, opts, IteratorMode::Start)
        .enumerate()
    {
        let (k, v) = item?;
        if k.len() != 4 {
            return err("blocks key is not 4 bytes");
        }
        let height = u32::from_be_bytes([k[0], k[1], k[2], k[3]]);
        if height as usize != index {
            // A committed database is contiguous; `Store::open` compares the
            // number of heights with the committed tip and rejects a gap.
            // Synthetic test stores are the only callers that reach this.
            break;
        }
        if v.len() != codec::BLOCK_VALUE_LEN {
            return err(format!(
                "block value at height {height} is {} bytes, not {}",
                v.len(),
                codec::BLOCK_VALUE_LEN
            ));
        }
        let mut base = [0u8; 8];
        base.copy_from_slice(&v[116..124]);
        let mut count = [0u8; 4];
        count.copy_from_slice(&v[112..116]);
        info.push(u64::from_be_bytes(base), u32::from_be_bytes(count));
    }
    Ok(info)
}

fn read_meta_format(db: &DB) -> Result<Option<u32>> {
    let Some(cf) = db.cf_handle("meta") else {
        return Ok(None);
    };
    let Some(raw) = db.get_cf(cf, b"format")? else {
        return Ok(None);
    };
    if raw.len() != 4 {
        return err("meta.format is not a u32");
    }
    Ok(Some(u32::from_be_bytes([raw[0], raw[1], raw[2], raw[3]])))
}

fn require_schema(format: Option<u32>, path: &Path) -> Result<()> {
    let Some(format) = format else {
        // An empty database is initialized by `e-lite run`; the tip check in
        // `Store::open` covers a database that has data but no format key.
        return Ok(());
    };
    if format == SCHEMA_VERSION {
        return Ok(());
    }
    Err(StoreError(format!(
        "database schema v{format} but this build requires v{SCHEMA_VERSION}: there is no \
         migration, and v3 shortens tx_occurrences, keys utxo_by_script by creation \
         txnum and drops the unused coinbase flag. This build will not open or modify \
         that index; stop e-lite, move or delete {} and index again",
        path.display()
    )))
}

/// Read-only view of the history family for `e-lite doctor history`. It takes
/// no lock and writes nothing, so it works beside a running e-lite (it sees
/// the data as of its opening). It registers the same merge operator as the
/// writer; without it every history key with pending operands would fail.
pub struct HistoryReader {
    db: DB,
    info: BlkInfo,
}

impl HistoryReader {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let mut opts = Options::default();
        opts.set_max_open_files(256);
        let mut history_opts = Options::default();
        history_opts.set_merge_operator_associative(HISTORY_MERGE_NAME, history_concat);
        let descriptors = vec![
            ColumnFamilyDescriptor::new("meta", Options::default()),
            ColumnFamilyDescriptor::new("blocks", Options::default()),
            ColumnFamilyDescriptor::new("history", history_opts),
        ];
        let db = DB::open_cf_descriptors_read_only(&opts, path, descriptors, false)?;
        require_schema(read_meta_format(&db)?, path)?;
        let info = load_blkinfo(&db)?;
        Ok(HistoryReader { db, info })
    }

    fn history_cf(&self) -> Result<&rocksdb::ColumnFamily> {
        self.db
            .cf_handle("history")
            .ok_or_else(|| StoreError("missing column family history".to_string()))
    }

    pub fn count_for(&self, script: ScriptHash) -> Result<HistoryCount> {
        count_history(&self.db, self.history_cf()?, script, &self.info)
    }

    pub fn top_scripts(&self, top: usize) -> Result<HistoryTop> {
        top_history(&self.db, self.history_cf()?, top, &self.info)
    }
}

impl Store {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        Self::open_with(path, StoreOptions::default())
    }

    pub fn open_with(path: impl AsRef<Path>, store_opts: StoreOptions) -> Result<Self> {
        let path = path.as_ref().to_path_buf();
        std::fs::create_dir_all(&path)?;

        // One shared cache for every CF: the ingest path does point lookups on
        // `utxo` and range scans on `history`, so an 8 MiB per-CF default is
        // useless on mainnet.
        let cache = Cache::new_lru_cache(store_opts.cache_bytes.max(8 * 1024 * 1024));
        let compression = store_opts.compression.db_type();
        let mut opts = Options::default();
        opts.create_if_missing(true);
        opts.create_missing_column_families(true);
        opts.set_compression_type(compression);
        opts.set_bottommost_compression_type(BOTTOMMOST_COMPRESSION);
        // Size the levels from the actual data instead of a fixed fan-out:
        // less space amplification and fewer rewrites once the index is large.
        opts.set_level_compaction_dynamic_level_bytes(true);
        opts.set_target_file_size_base(store_opts.target_file_size.max(1024 * 1024));
        opts.set_level_zero_file_num_compaction_trigger(store_opts.level0_trigger.clamp(2, 64));
        opts.set_max_bytes_for_level_multiplier(store_opts.level_multiplier.clamp(2.0, 50.0));
        opts.set_compaction_style(match store_opts.compaction_style {
            StoreCompactionStyle::Leveled => DBCompactionStyle::Level,
            StoreCompactionStyle::Universal => DBCompactionStyle::Universal,
        });
        let mut uco = UniversalCompactOptions::default();
        uco.set_size_ratio(store_opts.universal_size_ratio.clamp(1, 16));
        uco.set_max_size_amplification_percent(
            store_opts
                .universal_max_size_amplification_percent
                .clamp(25, 1000),
        );
        opts.set_universal_compaction_options(&uco);
        let max_buffers = store_opts.max_write_buffer_number.clamp(1, 6);
        let per_cf_write = per_cf_write_buffer_bytes(
            store_opts.write_buffer_total_bytes,
            CF_NAMES.len(),
            max_buffers,
        );
        opts.set_max_total_wal_size(store_opts.max_total_wal_bytes.max(32 * 1024 * 1024) as u64);
        let plan = fd_plan(store_opts.max_open_files, store_opts.fd_reserve);
        if plan.effective < 20 {
            return err(format!(
                "process file limit ({:?}) leaves no room for RocksDB after reserving {} \
                 descriptors; raise `ulimit -n`",
                plan.soft_limit, plan.reserve
            ));
        }
        opts.set_max_open_files(plan.effective);
        // A shared WriteBufferManager enforces the *total* memtable budget
        // instead of relying on per-CF arithmetic that ignored the CF count.
        let write_buffer_manager = WriteBufferManager::new_write_buffer_manager(
            store_opts.write_buffer_total_bytes,
            false,
        );
        opts.set_write_buffer_manager(&write_buffer_manager);
        opts.set_max_background_jobs(store_opts.background_jobs.max(1));
        // Compaction and flush share the device with the ingest path. A limiter
        // keeps a compaction burst from turning pipeline reads into
        // multi-second waits; the auto-tuned variant adapts to the device.
        // It must be set before `bytes_per_sync`, which the limiter otherwise
        // forces back to 1 MiB.
        if store_opts.compaction_rate_bytes_per_sec > 0 {
            opts.set_auto_tuned_ratelimiter(
                store_opts.compaction_rate_bytes_per_sec as i64,
                100_000,
                10,
            );
        }
        let per_sync = store_opts.bytes_per_sync.max(64 * 1024);
        opts.set_bytes_per_sync(per_sync);
        opts.set_wal_bytes_per_sync(per_sync);
        opts.set_write_buffer_size(per_cf_write);
        opts.set_max_write_buffer_number(max_buffers as i32);
        // Every block writes to most column families in one batch. Flushing them
        // together produces fewer, larger L0 files and much less compaction
        // write amplification than seven independent flushes.
        opts.set_atomic_flush(true);
        let mut descriptors = Vec::new();
        for name in CF_NAMES {
            let mut cf_opts = Options::default();
            cf_opts.set_compression_type(compression);
            cf_opts.set_bottommost_compression_type(BOTTOMMOST_COMPRESSION);
            cf_opts.set_level_compaction_dynamic_level_bytes(true);
            cf_opts.set_target_file_size_base(store_opts.target_file_size.max(1024 * 1024));
            cf_opts
                .set_level_zero_file_num_compaction_trigger(store_opts.level0_trigger.clamp(2, 64));
            cf_opts
                .set_max_bytes_for_level_multiplier(store_opts.level_multiplier.clamp(2.0, 50.0));
            cf_opts.set_compaction_style(match store_opts.compaction_style {
                StoreCompactionStyle::Leveled => DBCompactionStyle::Level,
                StoreCompactionStyle::Universal => DBCompactionStyle::Universal,
            });
            cf_opts.set_universal_compaction_options(&uco);
            cf_opts.set_write_buffer_size(weighted_write_buffer(
                store_opts.write_buffer_total_bytes,
                name,
                max_buffers,
            ));
            cf_opts.set_max_write_buffer_number(max_buffers as i32);
            cf_opts.set_write_buffer_manager(&write_buffer_manager);
            // Bulky sequential ingest: read compaction input in large chunks.
            // With dynamic level bytes the level sizes are derived from the
            // data; this base is still the reference point the dynamic targets
            // are computed from (and the point up to which L0 merges into the
            // bottom level), not a level-1 target.
            cf_opts.set_compaction_readahead_size(2 * 1024 * 1024);
            cf_opts.set_max_bytes_for_level_base(
                store_opts.max_bytes_for_level_base.max(16 * 1024 * 1024),
            );
            let mut table = BlockBasedOptions::default();
            table.set_block_cache(&cache);
            table.set_bloom_filter(10.0, true);
            // Index and bloom filters stay in the table readers instead of
            // competing with data blocks in the block cache. When the cache
            // shrinks under pressure, evicting filters would turn every
            // prevout lookup into an extra disk read.
            table.set_cache_index_and_filter_blocks(false);
            table.set_pin_l0_filter_and_index_blocks_in_cache(true);
            if let Some((_, len)) = PREFIX_CFS.iter().find(|(n, _)| *n == name) {
                // These families are read by prefix, so the filter holds
                // prefixes only (also smaller table readers). `history` is a
                // point lookup by the whole script hash and keeps the default
                // whole-key filter.
                cf_opts.set_prefix_extractor(SliceTransform::create_fixed_prefix(*len));
                table.set_whole_key_filtering(false);
            }
            if name == "history" {
                // Append-only lists: one merge per touched script per block.
                cf_opts.set_merge_operator_associative(HISTORY_MERGE_NAME, history_concat);
            }
            cf_opts.set_block_based_table_factory(&table);
            descriptors.push(ColumnFamilyDescriptor::new(name, cf_opts));
        }
        // Tick counters and the WAL-sync histogram feed the `debug:` statistics
        // line. `ExceptDetailedTimers` keeps the fsync/get/write timers (the
        // numbers the analysis needs) and skips only mutex and compression
        // timers, so the write path is not measured twice.
        opts.enable_statistics();
        opts.set_statistics_level(StatsLevel::ExceptDetailedTimers);
        // The stats object is shared with the opened DB; keeping the options
        // handle lets the log query the live counters without a new handle.
        let rocksdb_opts = std::sync::Mutex::new(opts);
        let db = {
            let guard = rocksdb_opts
                .lock()
                .map_err(|_| "rocksdb options mutex poisoned".to_string())?;
            DB::open_cf_descriptors(&guard, &path, descriptors)?
        };

        let txids_path = path.join("txids.dat");
        let txids = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&txids_path)?;

        let store = Store {
            db,
            cache,
            path,
            txids_path,
            txids,
            write_buffer_manager,
            max_write_buffers: max_buffers,
            fd_plan: plan,
            exclude: store_opts.exclude_paths.clone(),
            commit_txids_us: AtomicU64::new(0),
            commit_db_us: AtomicU64::new(0),
            rocksdb_opts,
            blkinfo: RwLock::new(BlkInfo::default()),
        };
        store.check_schema()?;
        store.reconcile_txids()?;
        let info = load_blkinfo(&store.db)?;
        if let Some(tip) = store.committed_tip()? {
            let expected = tip.height as u64 + 1;
            // A database whose `blocks` family is empty but has a tip is a
            // synthetic store (tests, manifest-only snapshots); reads that
            // need a height fail loudly through `locate`. A non-empty family
            // must cover the tip exactly.
            if !info.bases.is_empty() && info.bases.len() as u64 != expected {
                return err(format!(
                    "blocks family has {} heights but the committed tip is {}",
                    info.bases.len(),
                    tip.height
                ));
            }
        }
        *store
            .blkinfo
            .write()
            .map_err(|_| StoreError("blkinfo lock poisoned".into()))? = info;
        Ok(store)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Change the shared RocksDB block-cache capacity without reopening.
    pub fn set_cache_bytes(&self, bytes: usize) {
        let mut cache = self.cache.clone();
        cache.set_capacity(bytes.max(8 * 1024 * 1024));
    }

    /// Emergency/hot memtable budget. Shrinking can force flush of current
    /// memtables; callers use it only when the OS is already critical or with
    /// an explicit adaptive-memtables opt-in.
    pub fn set_write_buffer_bytes(&self, bytes: usize) -> Result<()> {
        let total = bytes.max(8 * 1024 * 1024);
        self.write_buffer_manager.set_buffer_size(total);
        for name in CF_NAMES {
            let per = weighted_write_buffer(total, name, self.max_write_buffers);
            let value = per.to_string();
            let cf = self.cf(name)?;
            self.db
                .set_options_cf(&cf, &[("write_buffer_size", value.as_str())])?;
        }
        Ok(())
    }

    /// Change mutable DB options at runtime. RocksDB rejects options it
    /// considers immutable; the caller logs and keeps the old value.
    pub fn set_db_option(&self, name: &str, value: &str) -> Result<()> {
        self.db
            .set_options(&[(name, value)])
            .map_err(|e| StoreError(format!("rocksdb set_options {name}: {e}")))
    }

    pub fn set_background_jobs(&self, jobs: usize) -> Result<()> {
        let jobs = jobs.clamp(1, 32);
        self.set_db_option("max_background_jobs", &jobs.to_string())
    }

    fn cf(&self, name: &str) -> Result<&rocksdb::ColumnFamily> {
        self.db
            .cf_handle(name)
            .ok_or_else(|| StoreError(format!("missing column family {name}")))
    }

    /// Rows of one 32-byte prefix in a `PREFIX_CFS` family. The iterator
    /// stops at the end of the prefix and uses the prefix bloom to skip SSTs
    /// that do not contain it. Callers still check the prefix of every key.
    fn prefix_iter<'a>(
        &'a self,
        name: &str,
        prefix: &[u8],
    ) -> Result<DBIteratorWithThreadMode<'a, DB>> {
        let cf = self.cf(name)?;
        let mut opts = ReadOptions::default();
        opts.set_prefix_same_as_start(true);
        Ok(self
            .db
            .iterator_cf_opt(cf, opts, IteratorMode::From(prefix, Direction::Forward)))
    }

    /// Whole family in key order, independent of any prefix extractor. Used
    /// by digests and maintenance scans that must see every key.
    fn full_iter<'a>(&'a self, name: &str) -> Result<DBIteratorWithThreadMode<'a, DB>> {
        let cf = self.cf(name)?;
        let mut opts = ReadOptions::default();
        opts.set_total_order_seek(true);
        Ok(self.db.iterator_cf_opt(cf, opts, IteratorMode::Start))
    }

    // ------------------------------------------------------------------- meta

    pub fn get_meta(&self, key: &str) -> Result<Option<Vec<u8>>> {
        let cf = self.cf("meta")?;
        Ok(self.db.get_cf(&cf, key.as_bytes())?)
    }

    pub fn put_meta(&self, batch: &mut WriteBatch, key: &str, value: &[u8]) -> Result<()> {
        let cf = self.cf("meta")?;
        batch.put_cf(&cf, key.as_bytes(), value);
        Ok(())
    }

    fn check_schema(&self) -> Result<()> {
        let format = match self.get_meta("format")? {
            Some(raw) => {
                if raw.len() != 4 {
                    return err("meta.format is not a u32");
                }
                let mut a = [0u8; 4];
                a.copy_from_slice(&raw);
                Some(u32::from_be_bytes(a))
            }
            None => None,
        };
        require_schema(format, &self.path)?;
        let tip = self.committed_tip()?;
        if let Some(tip) = &tip {
            if tip.schema_version != SCHEMA_VERSION {
                return err(format!(
                    "committed tip schema v{} but this build requires v{SCHEMA_VERSION}: there is no \
                     migration and this build will not open or modify that index; move or \
                     delete {} and index again",
                    tip.schema_version,
                    self.path.display()
                ));
            }
        }
        let has_data = format.is_some() || tip.is_some();
        let layout = self.get_meta("layout")?;
        match layout.as_deref() {
            Some(value) if value == LAYOUT => {}
            Some(value) => {
                return err(format!(
                    "index layout {} but this build requires {}; delete {} and reindex",
                    String::from_utf8_lossy(value),
                    String::from_utf8_lossy(LAYOUT),
                    self.path.display()
                ));
            }
            None if has_data => {
                return err(format!(
                    "index layout is missing (built before the v3 UTXO layout); delete {} and reindex",
                    self.path.display()
                ));
            }
            None => {
                // Brand-new database: record the layout before the first commit.
                let cf = self.cf("meta")?;
                self.db.put_cf(cf, b"layout", LAYOUT)?;
            }
        }
        Ok(())
    }

    /// Resolve a committed transaction number to `(height, tx_pos)`.
    pub fn locate_txnum(&self, txnum: u64) -> Option<(u32, u32)> {
        self.blkinfo.read().ok()?.locate(txnum)
    }

    /// Keep `blkinfo` in step with the committed blocks. A forward commit adds
    /// the height it just wrote; a rewind truncates. Reading a missing block
    /// stops the loop instead of inventing an entry, so `locate` fails loudly
    /// rather than reporting a wrong height.
    fn sync_blkinfo(&self, up_to: u32) {
        let mut info = self
            .blkinfo
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if info.bases.len() as u64 > up_to as u64 + 1 {
            info.truncate(up_to as usize + 1);
        }
        while (info.bases.len() as u32) <= up_to {
            let height = info.bases.len() as u32;
            let Ok(Some(rec)) = self.get_block(height) else {
                break;
            };
            info.push(rec.txnum_base, rec.tx_count);
        }
    }

    /// On open, the flat txid file must match the committed tip exactly; extra
    /// bytes (crash between append and DB commit) are truncated, short files are
    /// a fatal integrity error.
    fn reconcile_txids(&self) -> Result<()> {
        let expected = match self.committed_tip()? {
            Some(tip) => tip.txnum * 32,
            None => 0,
        };
        let actual = self.txids.metadata()?.len();
        if actual < expected {
            return err(format!(
                "txids.dat has {actual} bytes but committed tip requires {expected}"
            ));
        }
        if actual > expected {
            self.txids.set_len(expected)?;
            self.txids.sync_data()?;
        }
        Ok(())
    }

    pub fn init_identity(&self, identity: &NetworkIdentity) -> Result<()> {
        let mut batch = WriteBatch::default();
        self.put_meta(&mut batch, "format", &SCHEMA_VERSION.to_be_bytes())?;
        self.put_meta(&mut batch, "layout", LAYOUT)?;
        self.put_meta(&mut batch, "network", identity.chain.name().as_bytes())?;
        self.put_meta(&mut batch, "genesis", identity.genesis.as_bytes())?;
        if let Some(challenge) = identity.signet_challenge {
            self.put_meta(&mut batch, "signet_challenge", challenge.as_bytes())?;
        }
        self.write_batch(batch, false)?;
        Ok(())
    }

    pub fn network_identity(&self) -> Result<Option<NetworkIdentity>> {
        let Some(name) = self.get_meta("network")? else {
            return Ok(None);
        };
        let name = String::from_utf8(name).map_err(|_| StoreError("bad network name".into()))?;
        let chain = Chain::from_name(&name)
            .ok_or_else(|| StoreError(format!("unknown chain in db: {name}")))?;
        let genesis = self
            .get_meta("genesis")?
            .ok_or_else(|| StoreError("db has network but no genesis".into()))?;
        let genesis = Hash32::from_slice(&genesis)?;
        let signet_challenge = self
            .get_meta("signet_challenge")?
            .map(|b| Hash32::from_slice(&b))
            .transpose()?;
        Ok(Some(NetworkIdentity {
            chain,
            genesis,
            signet_challenge,
        }))
    }

    // -------------------------------------------------------------------- tip

    pub fn committed_tip(&self) -> Result<Option<IndexedTip>> {
        match self.get_meta("committed_tip")? {
            None => Ok(None),
            Some(raw) => Ok(Some(codec::parse_tip_value(&raw)?)),
        }
    }

    fn put_tip(&self, batch: &mut WriteBatch, tip: &IndexedTip) -> Result<()> {
        self.put_meta(batch, "committed_tip", &codec::tip_value(tip))
    }

    // ----------------------------------------------------------------- blocks

    pub fn put_block(&self, batch: &mut WriteBatch, rec: &BlockRecord) -> Result<()> {
        let cf = self.cf("blocks")?;
        batch.put_cf(&cf, codec::block_key(rec.height), codec::block_value(rec));
        Ok(())
    }

    pub fn delete_block(&self, batch: &mut WriteBatch, height: u32) -> Result<()> {
        let cf = self.cf("blocks")?;
        batch.delete_cf(&cf, codec::block_key(height));
        Ok(())
    }

    pub fn get_block(&self, height: u32) -> Result<Option<BlockRecord>> {
        let cf = self.cf("blocks")?;
        match self.db.get_cf(&cf, codec::block_key(height))? {
            None => Ok(None),
            Some(raw) => Ok(Some(codec::parse_block_value(height, &raw)?)),
        }
    }

    // -------------------------------------------------------- occurrences

    pub fn put_occurrence(&self, batch: &mut WriteBatch, txid: Hash32, txnum: u64) -> Result<()> {
        let cf = self.cf("tx_occurrences")?;
        batch.put_cf(&cf, codec::occurrence_key(txid, txnum)?, []);
        Ok(())
    }

    pub fn delete_occurrence(
        &self,
        batch: &mut WriteBatch,
        txid: Hash32,
        txnum: u64,
    ) -> Result<()> {
        let cf = self.cf("tx_occurrences")?;
        batch.delete_cf(&cf, codec::occurrence_key(txid, txnum)?);
        Ok(())
    }

    /// `(height, tx_pos)` of every confirmed occurrence of `txid`, in chain
    /// order. Keys carry only the first 5 bytes of the txid; every candidate
    /// is checked against the flat txid file, so a prefix collision (or the
    /// BIP30 duplicate) never returns another transaction.
    pub fn occurrences(&self, txid: Hash32) -> Result<Vec<(u32, u32)>> {
        let prefix = &txid.as_bytes()[..codec::OCCURRENCE_PREFIX_LEN];
        let mut out = Vec::new();
        for item in self.prefix_iter("tx_occurrences", prefix)? {
            let (k, _) = item?;
            if k.len() < codec::OCCURRENCE_PREFIX_LEN
                || &k[..codec::OCCURRENCE_PREFIX_LEN] != prefix
            {
                break;
            }
            if k.len() != codec::OCCURRENCE_KEY_LEN {
                return err(format!(
                    "tx_occurrences key is {} bytes, expected {}; delete the index and reindex",
                    k.len(),
                    codec::OCCURRENCE_KEY_LEN
                ));
            }
            let (_, txnum) = codec::parse_occurrence_key(&k)?;
            if self.txid_at(txnum)? != txid {
                continue;
            }
            if let Some(loc) = self.locate_txnum(txnum) {
                out.push(loc);
            }
        }
        out.sort();
        Ok(out)
    }

    // ----------------------------------------------------------------- history

    /// Append one block's entries for `script`. `entries` is the concatenation
    /// of 6-byte `(txnum, flags)` values in transaction order; the merge
    /// operator appends it to the script's list without a read.
    pub fn merge_history(
        &self,
        batch: &mut WriteBatch,
        script: ScriptHash,
        entries: &[u8],
    ) -> Result<()> {
        if entries.is_empty() {
            return Ok(());
        }
        if entries.len() % codec::HISTORY_ENTRY_LEN != 0 {
            return err("history entries are not a multiple of 6 bytes");
        }
        let cf = self.cf("history")?;
        batch.merge_cf(&cf, codec::history_key(script), entries);
        Ok(())
    }

    /// Rewind: drop every entry at or above `txnum` from one script's list.
    /// Only called by a reorg, once per touched script per block, and the
    /// entries are ordered, so the cut is a tail truncation.
    pub fn truncate_history_before(
        &self,
        batch: &mut WriteBatch,
        script: ScriptHash,
        txnum: u64,
    ) -> Result<()> {
        let cf = self.cf("history")?;
        let key = codec::history_key(script);
        let Some(value) = self.db.get_cf(&cf, key)? else {
            return Ok(());
        };
        let rows = history_rows_of(&value)?;
        let mut keep = rows;
        for index in (0..rows).rev() {
            if entry_txnum(&value, index)? >= txnum {
                keep = index;
            } else {
                break;
            }
        }
        if keep == rows {
            return Ok(());
        }
        if keep == 0 {
            batch.delete_cf(&cf, key);
        } else {
            batch.put_cf(&cf, key, &value[..keep * codec::HISTORY_ENTRY_LEN]);
        }
        Ok(())
    }

    fn history_rows(&self, script: ScriptHash, max: usize) -> Result<(HistoryRows, bool)> {
        let cf = self.cf("history")?;
        let Some(value) = self.db.get_cf(&cf, codec::history_key(script))? else {
            return Ok((Vec::new(), false));
        };
        let rows = history_rows_of(&value)?;
        let over = rows > max;
        let take = rows.min(max);
        let info = self
            .blkinfo
            .read()
            .map_err(|_| StoreError("blkinfo lock poisoned".into()))?;
        let mut out = Vec::with_capacity(take);
        for index in 0..take {
            let off = index * codec::HISTORY_ENTRY_LEN;
            let (txnum, flags) =
                codec::parse_history_entry(&value[off..off + codec::HISTORY_ENTRY_LEN])?;
            let (height, tx_pos) = info.locate(txnum).ok_or_else(|| {
                StoreError(format!("history txnum {txnum} is outside the block index"))
            })?;
            out.push(HistoryEntry {
                height,
                tx_pos,
                spent: flags & codec::HISTORY_FLAG_SPENT != 0,
                flags,
            });
        }
        Ok((out, over))
    }

    pub fn history_for_script(&self, script: ScriptHash) -> Result<HistoryRows> {
        Ok(self.history_rows(script, usize::MAX)?.0)
    }

    /// `history_for_script`, decoding at most `max` entries; the flag says the
    /// script has more (the value length is known before decoding).
    pub fn history_for_script_bounded(
        &self,
        script: ScriptHash,
        max: usize,
    ) -> Result<(HistoryRows, bool)> {
        self.history_rows(script, max)
    }

    /// Rows of `script` in the history family, with the first and last
    /// height (`e-lite doctor history`). Schema v2 keeps the list in one
    /// value, so this is a point read.
    pub fn history_count_for(&self, script: ScriptHash) -> Result<HistoryCount> {
        let info = self
            .blkinfo
            .read()
            .map_err(|_| StoreError("blkinfo lock poisoned".into()))?;
        count_history(&self.db, self.cf("history")?, script, &info)
    }

    /// One pass over the whole history family: total entries, scripts, and the
    /// `top` scripts with the most entries (`e-lite doctor history-top`).
    pub fn history_top_scripts(&self, top: usize) -> Result<HistoryTop> {
        let info = self
            .blkinfo
            .read()
            .map_err(|_| StoreError("blkinfo lock poisoned".into()))?;
        top_history(&self.db, self.cf("history")?, top, &info)
    }

    /// The first script with history whose hash is at or after `key`,
    /// wrapping to the first one of the family. Script hashes are uniform,
    /// so a random (or keyed-random) `key` picks a script uniformly: the
    /// decoy wallets of the per-txid fetch mode are chosen this way (AUD-163).
    pub fn script_at_or_after(&self, key: &[u8; 32]) -> Result<Option<ScriptHash>> {
        let cf = self.cf("history")?;
        let mut opts = ReadOptions::default();
        opts.set_total_order_seek(true);
        let mut iter =
            self.db
                .iterator_cf_opt(cf, opts, IteratorMode::From(key, Direction::Forward));
        let first = match iter.next() {
            Some(item) => Some(item?),
            None => match self.full_iter("history")?.next() {
                Some(item) => Some(item?),
                None => None,
            },
        };
        match first {
            Some((k, _)) if k.len() == 32 => Ok(Some(codec::parse_history_key(&k)?)),
            _ => Ok(None),
        }
    }

    // -------------------------------------------------------------------- utxo

    pub fn put_utxo(&self, batch: &mut WriteBatch, op: &Outpoint, value: &UtxoValue) -> Result<()> {
        let cf = self.cf("utxo")?;
        batch.put_cf(&cf, codec::utxo_key(op), codec::utxo_value(value));
        let cf = self.cf("utxo_by_script")?;
        batch.put_cf(
            &cf,
            codec::script_utxo_key(value.script_hash, value.creation_txnum, op.vout),
            codec::script_utxo_value(value),
        );
        Ok(())
    }

    pub fn delete_utxo(
        &self,
        batch: &mut WriteBatch,
        op: &Outpoint,
        script: ScriptHash,
        creation_txnum: u64,
    ) -> Result<()> {
        let cf = self.cf("utxo")?;
        batch.delete_cf(&cf, codec::utxo_key(op));
        let cf = self.cf("utxo_by_script")?;
        batch.delete_cf(&cf, codec::script_utxo_key(script, creation_txnum, op.vout));
        Ok(())
    }

    pub fn get_utxo(&self, op: &Outpoint) -> Result<Option<UtxoValue>> {
        let cf = self.cf("utxo")?;
        match self.db.get_cf(&cf, codec::utxo_key(op))? {
            None => Ok(None),
            Some(raw) => Ok(Some(codec::parse_utxo_value(&raw)?)),
        }
    }

    /// Batch point lookup for all prevouts of a block. Missing outpoints are
    /// simply absent from the map; the caller decides whether that is fatal.
    pub fn get_utxos(&self, ops: &[Outpoint]) -> Result<HashMap<Outpoint, UtxoValue>> {
        if ops.is_empty() {
            return Ok(HashMap::new());
        }
        let cf = self.cf("utxo")?;
        // `batched_multi_get_cf` processes point reads in batches for the
        // block-based table (one CF, sorted keys). Duplicates are removed so a
        // block spending the same prevout twice does not read it twice.
        let mut keys: Vec<[u8; 36]> = ops.iter().map(codec::utxo_key).collect();
        keys.sort_unstable();
        keys.dedup();
        let values = self.db.batched_multi_get_cf(cf, keys.iter(), true);
        let mut by_key: HashMap<[u8; 36], UtxoValue> = HashMap::with_capacity(keys.len());
        for (key, value) in keys.iter().zip(values) {
            if let Some(raw) = value? {
                by_key.insert(*key, codec::parse_utxo_value(raw.as_ref())?);
            }
        }
        let mut out = HashMap::with_capacity(ops.len());
        for op in ops {
            if let Some(v) = by_key.get(&codec::utxo_key(op)) {
                out.insert(*op, *v);
            }
        }
        Ok(out)
    }

    /// Confirmed UTXOs of one script, in chain order. The key carries the
    /// creation txnum, so no txid read is needed here; callers that serve
    /// outpoints resolve it with `txid_at`.
    pub fn script_utxos(&self, script: ScriptHash) -> Result<Vec<(u64, u32, u64)>> {
        let prefix = script.0.as_bytes();
        let mut out = Vec::new();
        for item in self.prefix_iter("utxo_by_script", prefix)? {
            let (k, v) = item?;
            if k.len() < 32 || &k[..32] != prefix {
                break;
            }
            if k.len() != 41 {
                return err(format!(
                    "utxo_by_script key is {} bytes, expected 41; delete the index and reindex",
                    k.len()
                ));
            }
            let (_, txnum, vout) = codec::parse_script_utxo_key(&k)?;
            out.push((txnum, vout, codec::parse_script_utxo_value(&v)?));
        }
        Ok(out)
    }

    /// Sum of the confirmed UTXOs of one script. Values only: `balance` must
    /// not pay a txid read per output.
    pub fn balance_for_script(&self, script: ScriptHash) -> Result<u64> {
        Ok(self.script_utxos(script)?.iter().map(|(_, _, v)| *v).sum())
    }

    pub fn utxos_for_script(&self, script: ScriptHash) -> Result<Vec<(Outpoint, u64, u32)>> {
        let mut out = Vec::new();
        for (txnum, vout, value) in self.script_utxos(script)? {
            let txid = self.txid_at(txnum)?;
            let (height, _) = self.locate_txnum(txnum).ok_or_else(|| {
                StoreError(format!("utxo txnum {txnum} is outside the block index"))
            })?;
            out.push((Outpoint { txid, vout }, value, height));
        }
        Ok(out)
    }

    // -------------------------------------------------------------------- undo

    pub fn put_undo(&self, batch: &mut WriteBatch, rec: &UndoRecord) -> Result<()> {
        let cf = self.cf("undo")?;
        batch.put_cf(&cf, codec::block_key(rec.height), codec::undo_value(rec));
        Ok(())
    }

    pub fn get_undo(&self, height: u32) -> Result<Option<UndoRecord>> {
        let cf = self.cf("undo")?;
        match self.db.get_cf(&cf, codec::block_key(height))? {
            None => Ok(None),
            Some(raw) => Ok(Some(codec::parse_undo_value(&raw)?)),
        }
    }

    pub fn delete_undo(&self, batch: &mut WriteBatch, height: u32) -> Result<()> {
        let cf = self.cf("undo")?;
        batch.delete_cf(&cf, codec::block_key(height));
        Ok(())
    }

    /// Delete every undo record below `cutoff`. Undo keys are 4-byte
    /// big-endian heights, so the iterator stops at the first live height.
    /// Returns the number of records queued for deletion.
    pub fn delete_undo_below(&self, cutoff: u32, batch: &mut WriteBatch) -> Result<u32> {
        if cutoff == 0 {
            return Ok(0);
        }
        let cf = self.cf("undo")?;
        let mut deleted = 0u32;
        for item in self.db.iterator_cf(&cf, IteratorMode::Start) {
            let (key, _) = item?;
            if key.len() != 4 {
                return err("undo key is not a u32 height");
            }
            let height = u32::from_be_bytes(key[..4].try_into().unwrap());
            if height >= cutoff {
                break;
            }
            batch.delete_cf(&cf, key);
            deleted += 1;
        }
        Ok(deleted)
    }

    // ------------------------------------------------------------- txids file

    pub fn append_txids(&self, start_txnum: u64, txids: &[Hash32]) -> Result<()> {
        let mut buf = Vec::with_capacity(txids.len() * 32);
        for t in txids {
            buf.extend_from_slice(t.as_bytes());
        }
        self.txids.write_all_at(&buf, start_txnum * 32)?;
        self.txids.sync_data()?;
        Ok(())
    }

    pub fn truncate_txids(&self, txnum: u64) -> Result<()> {
        self.txids.set_len(txnum * 32)?;
        self.txids.sync_data()?;
        Ok(())
    }

    pub fn txid_at(&self, txnum: u64) -> Result<Hash32> {
        let mut buf = [0u8; 32];
        self.txids.read_exact_at(&mut buf, txnum * 32)?;
        Ok(Hash32(buf))
    }

    pub fn block_txids(&self, rec: &BlockRecord) -> Result<Vec<Hash32>> {
        let mut out = Vec::with_capacity(rec.tx_count as usize);
        let mut buf = vec![0u8; rec.tx_count as usize * 32];
        self.txids.read_exact_at(&mut buf, rec.txnum_base * 32)?;
        for chunk in buf.chunks_exact(32) {
            out.push(Hash32::from_slice(chunk)?);
        }
        Ok(out)
    }

    // ----------------------------------------------------------------- commit

    /// Append txids (fsync), then atomically commit the batch plus the new tip.
    pub fn commit(&self, batch: WriteBatch, tip: &IndexedTip, txids: &[Hash32]) -> Result<()> {
        self.commit_with_sync(batch, tip, txids, true)
    }

    /// Durability policy for bulk catch-up: `txids.dat` is always fsynced
    /// before the tip, so a crash can lose the last RocksDB batch but never
    /// corrupt the index. Startup truncates extra txids to the recovered tip.
    pub fn commit_with_sync(
        &self,
        batch: WriteBatch,
        tip: &IndexedTip,
        txids: &[Hash32],
        sync: bool,
    ) -> Result<()> {
        if txids.len() as u64 > tip.txnum {
            return err(format!(
                "commit has {} txids but tip.txnum is {}",
                txids.len(),
                tip.txnum
            ));
        }
        let start = tip.txnum - txids.len() as u64;
        let txids_started = Instant::now();
        self.append_txids(start, txids)?;
        self.commit_txids_us.store(
            txids_started.elapsed().as_micros() as u64,
            Ordering::Relaxed,
        );

        if failpoints::get() == failpoints::BEFORE_COMMIT {
            return err("failpoint: before_commit (txids appended, db unchanged)");
        }

        let mut batch = batch;
        self.put_tip(&mut batch, tip)?;
        let db_started = Instant::now();
        self.write_batch(batch, sync)?;
        self.commit_db_us
            .store(db_started.elapsed().as_micros() as u64, Ordering::Relaxed);
        self.sync_blkinfo(tip.height);

        if failpoints::get() == failpoints::AFTER_COMMIT {
            return err("failpoint: after_commit (db committed)");
        }
        Ok(())
    }

    /// Commit a batch that only changes state (reorg rewind), without txids.
    pub fn commit_tip_only(&self, batch: WriteBatch, tip: &IndexedTip) -> Result<()> {
        let mut batch = batch;
        self.put_tip(&mut batch, tip)?;
        self.write_batch(batch, true)?;
        self.sync_blkinfo(tip.height);
        Ok(())
    }

    fn write_batch(&self, batch: WriteBatch, sync: bool) -> Result<()> {
        let mut wo = WriteOptions::default();
        wo.set_sync(sync);
        self.db.write_opt(batch, &wo)?;
        Ok(())
    }

    pub fn flush(&self) -> Result<()> {
        self.flush_all()
    }

    /// Make every write accepted so far durable in the WAL without forcing
    /// memtables to SST files. A single `WriteBatch` is atomic across column
    /// families and `txids.dat` is fsynced before the batch, so after a
    /// successful `SyncWAL` the committed tip is recoverable. This is the
    /// barrier the prune gate needs; `flush_all` additionally settles SSTs
    /// for size measurements and is not required for durability.
    pub fn sync_wal_barrier(&self) -> Result<()> {
        self.db.flush_wal(true)?;
        Ok(())
    }

    /// Flush every column family and rotate the WAL, so on-disk measurements
    /// and restarts see settled SSTs instead of a growing write-ahead log.
    pub fn flush_all(&self) -> Result<()> {
        for name in CF_NAMES {
            let cf = self.cf(name)?;
            self.db.flush_cf(cf)?;
        }
        self.db.flush_wal(true)?;
        Ok(())
    }

    // ---------------------------------------------------------------- exports

    /// Deterministic digest over every family and the flat txid file.
    pub fn canonical_digest(&self) -> Result<Hash32> {
        let mut hasher = Sha256::new();
        hasher.update(b"e-lite-canonical-v1\0");
        for name in CF_NAMES {
            hasher.update(name.as_bytes());
            hasher.update([0u8]);
            for item in self.full_iter(name)? {
                let (k, v) = item?;
                hasher.update((k.len() as u32).to_be_bytes());
                hasher.update(&k);
                hasher.update((v.len() as u32).to_be_bytes());
                hasher.update(&v);
            }
        }
        let txnum = self.committed_tip()?.map(|t| t.txnum).unwrap_or(0);
        hasher.update(b"txids\0");
        let mut remaining = txnum * 32;
        let mut off = 0u64;
        let mut buf = vec![0u8; 1 << 20];
        while remaining > 0 {
            let n = remaining.min(buf.len() as u64) as usize;
            self.txids.read_exact_at(&mut buf[..n], off)?;
            hasher.update(&buf[..n]);
            remaining -= n as u64;
            off += n as u64;
        }
        let mut out = [0u8; 32];
        out.copy_from_slice(&hasher.finalize());
        Ok(Hash32(out))
    }

    /// Per-family digests, for debugging and snapshot diagnostics.
    pub fn family_digests(&self) -> Result<Vec<(String, String)>> {
        let mut out = Vec::new();
        for name in CF_NAMES {
            let mut hasher = Sha256::new();
            for item in self.full_iter(name)? {
                let (k, v) = item?;
                hasher.update((k.len() as u32).to_be_bytes());
                hasher.update(&k);
                hasher.update((v.len() as u32).to_be_bytes());
                hasher.update(&v);
            }
            out.push((name.to_string(), hex::encode(hasher.finalize())));
        }
        let mut hasher = Sha256::new();
        let mut remaining = self.committed_tip()?.map(|t| t.txnum).unwrap_or(0) * 32;
        let mut off = 0u64;
        let mut buf = vec![0u8; 1 << 20];
        while remaining > 0 {
            let n = remaining.min(buf.len() as u64) as usize;
            self.txids.read_exact_at(&mut buf[..n], off)?;
            hasher.update(&buf[..n]);
            remaining -= n as u64;
            off += n as u64;
        }
        out.push(("txids".to_string(), hex::encode(hasher.finalize())));
        Ok(out)
    }

    /// Sum a property across every column family. Some RocksDB properties are
    /// per-CF (`estimate-*`, `total-sst-files-size`, memtables,
    /// `num-files-at-level0`); reading them through the DB handle only
    /// reports the default family.
    fn sum_cf_property(&self, name: &str) -> (u64, bool) {
        let mut total = 0u64;
        let mut ok = true;
        for cf_name in CF_NAMES {
            match self.cf(cf_name) {
                Ok(cf) => match self.db.property_int_value_cf(cf, name) {
                    Ok(Some(v)) => total = total.saturating_add(v),
                    Ok(None) | Err(_) => ok = false,
                },
                Err(_) => ok = false,
            }
        }
        (total, ok)
    }

    /// Shared block cache usage. Not summed over the families: with a shared
    /// cache every family reports the usage of the whole cache, so the sum
    /// multiplied the real value by seven (the 29.8.6 log showed
    /// `block_cache 18854 MiB` with a 2705 MiB capacity; 18854/7 = 2693).
    /// Read once through the first data family that answers; the empty
    /// default family reports 0, which is why the DB-handle read used to
    /// return 0 while the memory line showed a live cache.
    fn whole_cache_usage(&self) -> (u64, bool) {
        for cf_name in CF_NAMES {
            if let Ok(cf) = self.cf(cf_name) {
                if let Ok(Some(v)) = self
                    .db
                    .property_int_value_cf(cf, "rocksdb.block-cache-usage")
                {
                    return (v, true);
                }
            }
        }
        (0, false)
    }

    /// RocksDB compaction/memory counters used by the indexing benchmark and
    /// `/status`. Property reads are cheap and only sampled at commit time.
    ///
    /// Per-CF properties are summed across all seven families; DB-wide
    /// properties (`num-running-compactions`) are read once so they are not
    /// multiplied by the CF count. `block-cache-usage` is also read once, but
    /// for the opposite reason: with a shared cache **every** column family
    /// reports the usage of the whole cache ("the same for every column
    /// family" in the RocksDB property docs), so summing it multiplied the
    /// real value by seven. It must be read through a data family: the empty
    /// default family reports 0, which is why the DB-handle read always
    /// showed `block_cache 0 MiB` before.
    pub fn compaction_stats(&self) -> CompactionStats {
        let (pending, ok_pending) =
            self.sum_cf_property("rocksdb.estimate-pending-compaction-bytes");
        let (memtables, ok_memtables) = self.sum_cf_property("rocksdb.cur-size-all-mem-tables");
        let (sst, ok_sst) = self.sum_cf_property("rocksdb.total-sst-files-size");
        let (readers, ok_readers) = self.sum_cf_property("rocksdb.estimate-table-readers-mem");
        let (cache, ok_cache) = self.whole_cache_usage();
        let (l0, ok_l0) = self.sum_cf_property("rocksdb.num-files-at-level0");
        let running = self
            .db
            .property_int_value("rocksdb.num-running-compactions")
            .ok()
            .flatten();
        CompactionStats {
            pending_compaction_bytes: pending,
            running_compactions: running.unwrap_or(0),
            memtable_bytes: memtables,
            block_cache_bytes: cache,
            sst_files_bytes: sst,
            table_readers_bytes: readers,
            level0_files: l0,
            properties_ok: ok_pending
                && ok_memtables
                && ok_sst
                && ok_readers
                && ok_cache
                && ok_l0
                && running.is_some(),
        }
    }

    /// Flush/compaction pressure for the indexing gate. Cheap property reads,
    /// one commit apart.
    pub fn io_pressure(&self) -> IoPressure {
        let (immutable, _) = self.sum_cf_property("rocksdb.num-immutable-mem-table");
        let (l0, _) = self.sum_cf_property("rocksdb.num-files-at-level0");
        let (pending, _) = self.sum_cf_property("rocksdb.estimate-pending-compaction-bytes");
        let running_flushes = self
            .db
            .property_int_value("rocksdb.num-running-flushes")
            .ok()
            .flatten()
            .unwrap_or(0);
        IoPressure {
            immutable_memtables: immutable,
            running_flushes,
            level0_files: l0,
            pending_compaction_bytes: pending,
        }
    }

    /// Pause or resume automatic compaction on every column family.
    ///
    /// RocksDB flushes and compactions share one background pool and one
    /// device; letting a compaction burst run while a flush is queued is what
    /// turns pipeline reads into multi-second waits. Disabling auto compaction
    /// does not abort a running job, only stops scheduling new ones.
    ///
    /// Note (RocksDB `db.h`): re-enabling through `SetOptions` does **not**
    /// schedule a compaction by itself; the next flush re-triggers scoring.
    /// Callers must not hold the gate closed longer than a flush cycle.
    pub fn set_auto_compaction(&self, enabled: bool) -> Result<()> {
        let value = if enabled { "false" } else { "true" };
        for name in CF_NAMES {
            let cf = self.cf(name)?;
            self.db
                .set_options_cf(&cf, &[("disable_auto_compactions", value)])?;
        }
        Ok(())
    }

    /// Force a bottommost rewrite of every column family. A plain
    /// `compact_range` on files that are already at the last level is a
    /// trivial move and does not recompress them; `Force` rewrites them, so
    /// obsolete versions and tombstones are dropped and the bottommost Zstd
    /// settings are applied. `e-lite compact` runs this with the service
    /// stopped.
    pub fn compact_all(&self) -> Result<()> {
        let mut opts = CompactOptions::default();
        opts.set_bottommost_level_compaction(BottommostLevelCompaction::Force);
        for name in CF_NAMES {
            let cf = self.cf(name)?;
            self.db
                .compact_range_cf_opt(cf, None::<&[u8]>, None::<&[u8]>, &opts);
        }
        Ok(())
    }

    /// SST bytes per family, for the before/after report of `compact`.
    pub fn cf_sst_bytes(&self) -> Result<Vec<(&'static str, u64)>> {
        let mut out = Vec::with_capacity(CF_NAMES.len());
        for name in CF_NAMES {
            let cf = self.cf(name)?;
            let bytes = self
                .db
                .property_int_value_cf(cf, "rocksdb.total-sst-files-size")?
                .unwrap_or(0);
            out.push((name, bytes));
        }
        Ok(out)
    }

    /// Memory held by table indexes and bloom filters. They live outside the
    /// data block cache, so a budget that ignores them is not a real budget.
    /// Summed over every CF; zero means "not measured" when the property is
    /// unavailable.
    pub fn table_readers_bytes(&self) -> u64 {
        self.sum_cf_property("rocksdb.estimate-table-readers-mem").0
    }

    /// Per-column-family pressure for `/status`. The sum hides which family is
    /// causing write stalls; this returns pending compaction, memtable, SST and
    /// table-reader bytes plus a "all properties were read" flag for each CF.
    pub fn cf_stats(&self) -> Vec<(&'static str, u64, u64, u64, u64, u64, bool)> {
        let mut out = Vec::with_capacity(CF_NAMES.len());
        for name in CF_NAMES {
            let mut ok = true;
            let mut read = |prop: &str| -> u64 {
                match self.cf(name) {
                    Ok(cf) => match self.db.property_int_value_cf(cf, prop) {
                        Ok(Some(v)) => v,
                        Ok(None) | Err(_) => {
                            ok = false;
                            0
                        }
                    },
                    Err(_) => {
                        ok = false;
                        0
                    }
                }
            };
            let pending = read("rocksdb.estimate-pending-compaction-bytes");
            let memtable = read("rocksdb.cur-size-all-mem-tables");
            let sst = read("rocksdb.total-sst-files-size");
            let readers = read("rocksdb.estimate-table-readers-mem");
            let level0 = read("rocksdb.num-files-at-level0");
            out.push((name, pending, memtable, sst, readers, level0, ok));
        }
        out
    }

    /// Summed file count per compaction level (0..=max_level) across every
    /// family. A rising level 0 with one running compaction is the stall
    /// signal; deep-level counts show where the compaction debt sits.
    pub fn level_files(&self, max_level: u32) -> Vec<u64> {
        let mut out = vec![0u64; (max_level + 1) as usize];
        for name in CF_NAMES {
            let Ok(cf) = self.cf(name) else {
                continue;
            };
            for (i, slot) in out.iter_mut().enumerate() {
                if let Ok(Some(v)) = self
                    .db
                    .property_int_value_cf(cf, &format!("rocksdb.num-files-at-level{i}"))
                {
                    *slot = slot.saturating_add(v);
                }
            }
        }
        out
    }

    /// Live RocksDB counters for the `debug:` statistics line: cache
    /// hit/miss, bytes written by flush/compaction/WAL, and the WAL-sync /
    /// get / write latency histograms (p50/p95 in µs). `None` when the
    /// statistics handle is unavailable.
    pub fn statistics_line(&self) -> Option<String> {
        let opts = self.rocksdb_opts.lock().ok()?;
        let hit = opts.get_ticker_count(Ticker::BlockCacheHit);
        let miss = opts.get_ticker_count(Ticker::BlockCacheMiss);
        let total = hit.saturating_add(miss);
        let hit_pct = hit
            .checked_mul(100)
            .and_then(|h| h.checked_div(total))
            .unwrap_or(0);
        let wal = opts.get_histogram_data(Histogram::WalFileSyncMicros);
        let get = opts.get_histogram_data(Histogram::DbGet);
        Some(format!(
            "cache hit {}% ({} hits / {} miss), compact r/w {}M/{}M, flush w {}M, \
             wal w {}M, wal fsync p50/p95/max {:.0}/{:.0}/{:.0}µs, get p50/p95/max \
             {:.0}/{:.0}/{:.0}µs",
            hit_pct,
            hit,
            miss,
            opts.get_ticker_count(Ticker::CompactReadBytes) / (1024 * 1024),
            opts.get_ticker_count(Ticker::CompactWriteBytes) / (1024 * 1024),
            opts.get_ticker_count(Ticker::FlushWriteBytes) / (1024 * 1024),
            opts.get_ticker_count(Ticker::WalFileBytes) / (1024 * 1024),
            wal.median(),
            wal.p95(),
            wal.max(),
            get.median(),
            get.p95(),
            get.max(),
        ))
    }
    pub fn fd_plan(&self) -> FdPlan {
        self.fd_plan
    }

    /// Paths excluded from `disk_usage_bytes`.
    pub fn excludes(&self) -> &[PathBuf] {
        &self.exclude
    }

    /// Microseconds spent in the last commit's txids append+fsync and in the
    /// RocksDB write. Used by the indexing benchmark to separate fsync cost
    /// from compaction/write stalls.
    pub fn last_commit_timings_us(&self) -> (u64, u64) {
        (
            self.commit_txids_us.load(Ordering::Relaxed),
            self.commit_db_us.load(Ordering::Relaxed),
        )
    }

    /// Logical bytes used by the index, skipping excluded subtrees.
    ///
    /// With the default layout the Core datadir is `<data-dir>/bitcoin`, so a
    /// plain recursive walk counted Core as part of the index and the status
    /// breakdown double-counted it.
    pub fn disk_usage_bytes(&self) -> u64 {
        fn walk(p: &Path, acc: &mut u64, exclude: &[PathBuf]) {
            if exclude.iter().any(|x| p == x || p.starts_with(x)) {
                return;
            }
            if let Ok(rd) = std::fs::read_dir(p) {
                for e in rd.flatten() {
                    let path = e.path();
                    if exclude.iter().any(|x| path == *x || path.starts_with(x)) {
                        continue;
                    }
                    if let Ok(md) = e.metadata() {
                        if md.is_dir() {
                            walk(&path, acc, exclude);
                        } else {
                            *acc += md.len();
                        }
                    }
                }
            }
        }
        let mut acc = 0;
        walk(&self.path, &mut acc, &self.exclude);
        acc
    }

    /// Cheap disk breakdown for the status endpoint and the milestone log:
    /// RocksDB's `total-sst-files-size` plus the regular files at the top of
    /// the data directory (WAL, MANIFEST, LOG, txids.dat, log, snapshots). It
    /// never descends into subdirectories: on mainnet `rawtx-cache` alone can
    /// hold tens of thousands of files and the recursive walk took minutes
    /// under I/O load. Subdirectories other than the cache (tls, tor) are a
    /// few kilobytes and are left out on purpose.
    pub fn disk_usage_fast_bytes(&self) -> u64 {
        let (sst, _) = self.sum_cf_property("rocksdb.total-sst-files-size");
        let mut top = 0u64;
        if let Ok(rd) = std::fs::read_dir(&self.path) {
            for e in rd.flatten() {
                let path = e.path();
                if self
                    .exclude
                    .iter()
                    .any(|x| path == *x || path.starts_with(x))
                {
                    continue;
                }
                if let Ok(md) = e.metadata() {
                    let is_sst = path.extension().map(|x| x == "sst").unwrap_or(false);
                    if md.is_file() && !is_sst {
                        top = top.saturating_add(md.len());
                    }
                }
            }
        }
        top.saturating_add(sst)
    }

    pub fn txids_path(&self) -> &Path {
        &self.txids_path
    }
}

impl Store {
    /// Convenience for tests and the indexer: a fresh empty batch.
    pub fn batch() -> WriteBatch {
        WriteBatch::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Failpoints are process-global; serialize the tests that commit so one
    /// test cannot inject a failure into another running in parallel.
    static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn serial() -> std::sync::MutexGuard<'static, ()> {
        SERIAL.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[test]
    fn weighted_memtables_favor_hot_families() {
        let total = 1024 * 1024 * 1024usize;
        let max_buffers = 3;
        let utxo = weighted_write_buffer(total, "utxo", max_buffers);
        let meta = weighted_write_buffer(total, "meta", max_buffers);
        assert!(utxo > meta, "utxo={utxo} meta={meta}");
        let sum: usize = CF_NAMES
            .iter()
            .map(|n| weighted_write_buffer(total, n, max_buffers))
            .sum();
        assert!(sum <= total / max_buffers + CF_NAMES.len());
    }

    #[test]
    fn write_buffer_budget_is_split_across_column_families() {
        // 1 GiB total over 7 CFs and 3 memtables = ~48 MiB per CF.
        let per_cf = per_cf_write_buffer_bytes(1024 * 1024 * 1024, 7, 3);
        assert_eq!(per_cf, 1024 * 1024 * 1024 / 21);
        // A small budget must never be padded above what was requested:
        // 64 MiB / 21 slots is ~3 MiB, not the old 8 MiB floor (168 MiB).
        let small = per_cf_write_buffer_bytes(64 * 1024 * 1024, 7, 3);
        assert_eq!(small, 64 * 1024 * 1024 / 21);
        assert!(small * 21 <= 64 * 1024 * 1024);
        // The shared WriteBufferManager is the real cap; large per-CF
        // thresholds are allowed so the configured total is reachable.
        assert_eq!(
            per_cf_write_buffer_bytes(64 * 1024 * 1024 * 1024, 7, 3),
            64 * 1024 * 1024 * 1024 / 21
        );
    }

    #[test]
    fn fd_plan_respects_the_process_limit() {
        // Unlimited: keep the request.
        let plan = fd_plan_with(8192, 320, None);
        assert_eq!(plan.effective, 8192);
        assert!(!plan.capped);
        // A 1024-soft-limit container reserves 320 and keeps most of the gain.
        let plan = fd_plan_with(8192, 320, Some(1024));
        assert_eq!(plan.effective, 704);
        assert!(plan.capped);
        assert!(plan.below_recommended());
        assert!(plan.effective as u64 + plan.reserve <= 1024);
        // A generous limit keeps the full request.
        let plan = fd_plan_with(8192, 320, Some(16384));
        assert_eq!(plan.effective, 8192);
        assert!(!plan.capped);
        // A tiny limit cannot be "fixed" by a floor that exceeds it.
        let tiny = fd_plan_with(8192, 320, Some(64));
        assert!(
            tiny.effective < 20,
            "a 64-descriptor limit cannot fit RocksDB"
        );
        assert!(tiny.capped);
        // RLIM_INFINITY must not wrap into a negative number and collapse to 256.
        let inf = fd_plan_with(8192, 320, Some(u64::MAX));
        assert_eq!(inf.effective, 8192);
    }

    fn tmp(name: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!(
            "e-lite-store-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&p);
        p
    }

    fn identity() -> NetworkIdentity {
        NetworkIdentity::new(Chain::Regtest, Chain::Regtest.known_genesis().unwrap())
    }

    #[test]
    fn hot_memtable_resize_is_applied() {
        let _guard = serial();
        let dir = tmp("memtable-resize");
        let s = Store::open(&dir).unwrap();
        s.set_write_buffer_bytes(512 * 1024 * 1024).unwrap();
        s.set_write_buffer_bytes(256 * 1024 * 1024).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn compaction_properties_are_available_across_column_families() {
        let _guard = serial();
        let dir = tmp("stats");
        let s = Store::open(&dir).unwrap();
        let stats = s.compaction_stats();
        // Every per-CF property must be supported; otherwise a zero would be
        // indistinguishable from an empty database.
        assert!(stats.properties_ok, "{stats:?}");
        let cf = s.cf_stats();
        assert_eq!(cf.len(), CF_NAMES.len());
        assert!(cf.iter().all(|row| row.6), "{cf:?}");
    }

    #[test]
    fn compact_all_rewrites_and_keeps_every_family() {
        let _guard = serial();
        let dir = tmp("compact-all");
        let script = ScriptHash::from_script(b"\x53");
        let txid = Hash32::from_hex(&"55".repeat(32)).unwrap();
        let op = Outpoint { txid, vout: 2 };
        let val = UtxoValue {
            value_sat: 777,
            script_hash: script,
            creation_txnum: 0,
        };
        {
            let s = Store::open(&dir).unwrap();
            let mut b = Store::batch();
            put_block_at(&s, &mut b, 0, 0, 1);
            s.put_utxo(&mut b, &op, &val).unwrap();
            s.merge_history(&mut b, script, &codec::history_entry(0, 0).unwrap())
                .unwrap();
            s.put_occurrence(&mut b, txid, 0).unwrap();
            let tip = IndexedTip {
                height: 0,
                block_hash: Hash32([0u8; 32]),
                schema_version: SCHEMA_VERSION,
                txnum: 1,
            };
            s.commit(b, &tip, &[txid]).unwrap();
            s.sync_blkinfo(0);
            assert_eq!(s.cf_sst_bytes().unwrap().len(), CF_NAMES.len());
            // The real command uses the same entry point; `Force` must not lose
            // a row and must leave the families readable.
            s.compact_all().unwrap();
        }
        let s = Store::open(&dir).unwrap();
        assert_eq!(s.committed_tip().unwrap().unwrap().txnum, 1);
        assert_eq!(s.get_utxo(&op).unwrap().unwrap(), val);
        assert_eq!(s.history_for_script(script).unwrap().len(), 1);
        assert_eq!(s.occurrences(txid).unwrap().len(), 1);
        assert_eq!(s.cf_sst_bytes().unwrap().len(), CF_NAMES.len());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn batched_utxo_lookup_deduplicates_and_preserves_values() {
        let _guard = serial();
        let dir = tmp("batched-utxo");
        let s = Store::open(&dir).unwrap();
        let op = Outpoint {
            txid: Hash32::from_hex(&"44".repeat(32)).unwrap(),
            vout: 7,
        };
        let val = UtxoValue {
            value_sat: 12_345,
            script_hash: ScriptHash::from_script(b"\x52"),
            creation_txnum: 9,
        };
        let mut b = Store::batch();
        s.put_utxo(&mut b, &op, &val).unwrap();
        s.write_batch(b, true).unwrap();
        // The same outpoint appears twice in one block; the batch must read it
        // once and return one entry.
        let map = s.get_utxos(&[op, op]).unwrap();
        assert_eq!(map.len(), 1);
        assert_eq!(map[&op], val);
    }

    #[test]
    fn reopen_keeps_tip_and_truncates_extra_txids() {
        let _guard = serial();
        failpoints::set(failpoints::NONE);
        let dir = tmp("reopen");
        let txid = Hash32::from_hex(&"aa".repeat(32)).unwrap();
        {
            let s = Store::open(&dir).unwrap();
            s.init_identity(&identity()).unwrap();
            let mut b = Store::batch();
            s.put_block(
                &mut b,
                &BlockRecord {
                    height: 0,
                    hash: Hash32::from_hex(&"bb".repeat(32)).unwrap(),
                    header: [1u8; 80],
                    tx_count: 1,
                    txnum_base: 0,
                },
            )
            .unwrap();
            s.commit(
                b,
                &IndexedTip {
                    height: 0,
                    block_hash: Hash32::from_hex(&"bb".repeat(32)).unwrap(),
                    schema_version: SCHEMA_VERSION,
                    txnum: 1,
                },
                &[txid],
            )
            .unwrap();
        }
        // Simulate a crash between append and commit: extra bytes in txids.dat.
        {
            let f = OpenOptions::new()
                .write(true)
                .open(dir.join("txids.dat"))
                .unwrap();
            f.write_all_at(&[0xEE; 32], 32).unwrap();
        }
        let s = Store::open(&dir).unwrap();
        assert_eq!(s.committed_tip().unwrap().unwrap().txnum, 1);
        assert_eq!(s.txid_at(0).unwrap(), txid);
        assert_eq!(s.txids.metadata().unwrap().len(), 32);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn failpoint_before_commit_does_not_advance_tip() {
        let _guard = serial();
        let dir = tmp("failpoint");
        let s = Store::open(&dir).unwrap();
        s.init_identity(&identity()).unwrap();
        failpoints::set(failpoints::BEFORE_COMMIT);
        let res = s.commit(
            Store::batch(),
            &IndexedTip {
                height: 0,
                block_hash: Hash32::from_hex(&"cc".repeat(32)).unwrap(),
                schema_version: SCHEMA_VERSION,
                txnum: 0,
            },
            &[],
        );
        assert!(res.is_err());
        failpoints::set(failpoints::NONE);
        assert_eq!(s.committed_tip().unwrap(), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn short_txids_file_is_fatal() {
        let _guard = serial();
        let dir = tmp("short");
        let txid = Hash32::from_hex(&"11".repeat(32)).unwrap();
        {
            let s = Store::open(&dir).unwrap();
            s.init_identity(&identity()).unwrap();
            s.commit(
                Store::batch(),
                &IndexedTip {
                    height: 0,
                    block_hash: Hash32::from_hex(&"22".repeat(32)).unwrap(),
                    schema_version: SCHEMA_VERSION,
                    txnum: 1,
                },
                &[txid],
            )
            .unwrap();
        }
        std::fs::OpenOptions::new()
            .write(true)
            .open(dir.join("txids.dat"))
            .unwrap()
            .set_len(0)
            .unwrap();
        assert!(Store::open(&dir).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_newer_schema() {
        let _guard = serial();
        let dir = tmp("schema");
        {
            let s = Store::open(&dir).unwrap();
            let mut b = Store::batch();
            s.put_meta(&mut b, "format", &(SCHEMA_VERSION + 1).to_be_bytes())
                .unwrap();
            s.write_batch(b, true).unwrap();
        }
        assert!(Store::open(&dir).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
    fn script(byte: u8) -> ScriptHash {
        ScriptHash(Hash32([byte; 32]))
    }

    fn put_block_at(s: &Store, batch: &mut WriteBatch, height: u32, base: u64, count: u32) {
        s.put_block(
            batch,
            &BlockRecord {
                height,
                hash: Hash32([height as u8; 32]),
                header: [height as u8; 80],
                tx_count: count,
                txnum_base: base,
            },
        )
        .unwrap();
    }

    fn entries(txnums: impl IntoIterator<Item = u64>) -> Vec<u8> {
        let mut out = Vec::new();
        for txnum in txnums {
            out.extend_from_slice(&codec::history_entry(txnum, 0).unwrap());
        }
        out
    }

    #[test]
    fn utxo_and_history_roundtrip() {
        let _guard = serial();
        let dir = tmp("utxo");
        let s = Store::open(&dir).unwrap();
        let script = ScriptHash::from_script(b"\x51");
        let op = Outpoint {
            txid: Hash32::from_hex(&"33".repeat(32)).unwrap(),
            vout: 1,
        };
        let val = UtxoValue {
            value_sat: 5000,
            script_hash: script,
            creation_txnum: 0,
        };
        let mut b = Store::batch();
        put_block_at(&s, &mut b, 0, 0, 1);
        s.put_utxo(&mut b, &op, &val).unwrap();
        s.merge_history(
            &mut b,
            script,
            &codec::history_entry(0, codec::HISTORY_FLAG_SPENT).unwrap(),
        )
        .unwrap();
        s.commit(
            b,
            &IndexedTip {
                height: 0,
                block_hash: Hash32([0u8; 32]),
                schema_version: SCHEMA_VERSION,
                txnum: 1,
            },
            &[op.txid],
        )
        .unwrap();
        s.sync_blkinfo(0);
        assert_eq!(s.get_utxo(&op).unwrap().unwrap(), val);
        let utxos = s.utxos_for_script(script).unwrap();
        assert_eq!(utxos.len(), 1);
        assert_eq!(utxos[0].1, 5000);
        let hist = s.history_for_script(script).unwrap();
        assert_eq!(hist.len(), 1);
        assert_eq!((hist[0].height, hist[0].tx_pos), (0, 0));
        assert!(hist[0].spent);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The merge operator appends in commit order and the result survives a
    /// reopen and a flush. This is the whole point of the schema v2 layout.
    #[test]
    fn merge_appends_in_order_and_survives_reopen() {
        let _guard = serial();
        let dir = tmp("merge");
        let script = script(0x51);
        {
            let s = Store::open(&dir).unwrap();
            s.init_identity(&identity()).unwrap();
            let mut b = Store::batch();
            put_block_at(&s, &mut b, 0, 0, 10);
            s.merge_history(&mut b, script, &entries(0..3)).unwrap();
            s.write_batch(b, true).unwrap();
            s.sync_blkinfo(0);

            let mut b = Store::batch();
            let mut second = entries(3..5);
            second[5] = codec::HISTORY_FLAG_SPENT; // txnum 3, spent bit
            s.merge_history(&mut b, script, &second).unwrap();
            s.write_batch(b, true).unwrap();

            let hist = s.history_for_script(script).unwrap();
            assert_eq!(
                hist.iter()
                    .map(|r| (r.height, r.tx_pos))
                    .collect::<Vec<_>>(),
                vec![(0, 0), (0, 1), (0, 2), (0, 3), (0, 4)]
            );
            assert!(hist[3].spent && !hist[0].spent);
            // Force the merge operator to run in compaction, not only at read
            // time, and check the list again afterwards.
            s.db.compact_range_cf(s.cf("history").unwrap(), None::<&[u8]>, None::<&[u8]>);
            assert_eq!(s.history_for_script(script).unwrap().len(), 5);
            s.flush_all().unwrap();
        }
        let s = Store::open(&dir).unwrap();
        assert_eq!(s.history_for_script(script).unwrap().len(), 5);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The digest hashes the logical list, not how many merge operands happen
    /// to be uncompacted: two databases with the same entries hash the same.
    #[test]
    fn digest_is_independent_of_merge_grouping() {
        let _guard = serial();
        let one = tmp("digest-one-merge");
        let two = tmp("digest-two-merges");
        let script = script(0x61);
        for (dir, split) in [(&one, false), (&two, true)] {
            let s = Store::open(dir).unwrap();
            s.init_identity(&identity()).unwrap();
            let mut b = Store::batch();
            put_block_at(&s, &mut b, 0, 0, 10);
            if split {
                s.merge_history(&mut b, script, &entries(0..3)).unwrap();
                s.write_batch(b, true).unwrap();
                let mut b = Store::batch();
                s.merge_history(&mut b, script, &entries(3..6)).unwrap();
                s.write_batch(b, true).unwrap();
            } else {
                s.merge_history(&mut b, script, &entries(0..6)).unwrap();
                s.write_batch(b, true).unwrap();
            }
            s.sync_blkinfo(0);
        }
        let a = Store::open(&one).unwrap().canonical_digest().unwrap();
        let b = Store::open(&two).unwrap().canonical_digest().unwrap();
        assert_eq!(a, b);
        let _ = std::fs::remove_dir_all(&one);
        let _ = std::fs::remove_dir_all(&two);
    }

    /// Two txids that share the 8-byte prefix. Every candidate is checked
    /// against `txids.dat`, so neither query sees the other's occurrence, and
    /// the BIP30 duplicate of `txid_a` is returned twice.
    #[test]
    fn occurrence_collision_and_bip30_are_verified() {
        let _guard = serial();
        let dir = tmp("occurrence");
        let s = Store::open(&dir).unwrap();
        let txid_a = Hash32([0x55; 32]);
        let mut txid_b = txid_a;
        txid_b.0[31] = 0x56; // same first 5 bytes
        assert_eq!(txid_a.as_bytes()[..8], txid_b.as_bytes()[..8]);

        let mut b = Store::batch();
        put_block_at(&s, &mut b, 0, 0, 10);
        s.put_occurrence(&mut b, txid_a, 0).unwrap();
        s.put_occurrence(&mut b, txid_a, 5).unwrap(); // BIP30 duplicate
        s.put_occurrence(&mut b, txid_b, 3).unwrap();
        let mut txids = vec![Hash32::ZERO; 10];
        txids[0] = txid_a;
        txids[3] = txid_b;
        txids[5] = txid_a;
        s.commit(
            b,
            &IndexedTip {
                height: 0,
                block_hash: Hash32([0xaa; 32]),
                schema_version: SCHEMA_VERSION,
                txnum: 10,
            },
            &txids,
        )
        .unwrap();

        assert_eq!(s.occurrences(txid_a).unwrap(), vec![(0, 0), (0, 5)]);
        assert_eq!(s.occurrences(txid_b).unwrap(), vec![(0, 3)]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A database written by schema v1 is refused with an actionable message:
    /// there is no migration, only a fresh index.
    #[test]
    fn rejects_old_schema() {
        let _guard = serial();
        let dir = tmp("old-schema");
        {
            let s = Store::open(&dir).unwrap();
            let mut b = Store::batch();
            s.put_meta(&mut b, "format", &1u32.to_be_bytes()).unwrap();
            s.write_batch(b, true).unwrap();
        }
        let err = match Store::open(&dir) {
            Ok(_) => panic!("a schema v1 database must be refused"),
            Err(e) => e.to_string(),
        };
        assert!(err.contains("requires v3"), "{err}");
        assert!(err.contains("no migration"), "{err}");
        assert!(err.contains("will not open or modify"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn history_is_bounded_counted_and_ranked() {
        // One row per script holding the whole list: `doctor history` is a
        // point read and `history-top` scans scripts, not entries.
        let _guard = serial();
        let dir = tmp("history-diag");
        let big = script(0x10);
        let mid = script(0x20);
        let small = script(0x30);
        let none = script(0x18);
        {
            let s = Store::open(&dir).unwrap();
            let mut b = Store::batch();
            for height in 0..=4u32 {
                put_block_at(&s, &mut b, height, height as u64 * 10, 10);
            }
            s.merge_history(&mut b, big, &entries(0..50)).unwrap();
            s.merge_history(&mut b, mid, &entries(10..17)).unwrap();
            s.merge_history(&mut b, small, &entries(20..21)).unwrap();
            s.write_batch(b, true).unwrap();
            s.sync_blkinfo(4);

            let (rows, over) = s.history_for_script_bounded(big, 20).unwrap();
            assert_eq!(rows.len(), 20);
            assert!(over);
            let (rows, over) = s.history_for_script_bounded(mid, 7).unwrap();
            assert_eq!(rows.len(), 7);
            assert!(!over, "exactly the limit is within it");
            let (rows, over) = s.history_for_script_bounded(none, 5).unwrap();
            assert!(rows.is_empty() && !over);

            let count = s.history_count_for(big).unwrap();
            assert_eq!(
                count,
                HistoryCount {
                    rows: 50,
                    first_height: 0,
                    last_height: 4
                }
            );
            assert_eq!(s.history_count_for(none).unwrap().rows, 0);

            let top = s.history_top_scripts(2).unwrap();
            assert_eq!((top.rows, top.scripts, top.malformed), (58, 3, 0));
            assert_eq!(top.top.len(), 2);
            assert_eq!(top.top[0].0, big);
            assert_eq!(top.top[1].0, mid);

            // Read-only beside the open writer (a running e-lite).
            let reader = HistoryReader::open(&dir).unwrap();
            assert_eq!(reader.count_for(small).unwrap().rows, 1);
            assert_eq!(reader.top_scripts(1).unwrap().top[0].1.rows, 50);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn layout_marker_rejects_a_foreign_layout() {
        let _guard = serial();
        let dir = tmp("layout");
        let tip = IndexedTip {
            height: 0,
            block_hash: Hash32([0u8; 32]),
            schema_version: SCHEMA_VERSION,
            txnum: 0,
        };
        {
            let s = Store::open(&dir).unwrap();
            let mut b = Store::batch();
            s.put_meta(&mut b, "layout", b"old-layout").unwrap();
            s.commit_tip_only(b, &tip).unwrap();
        }
        let err = match Store::open(&dir) {
            Ok(_) => panic!("a foreign layout must not open"),
            Err(e) => e.to_string(),
        };
        assert!(err.contains("index layout"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn layout_marker_rejects_a_missing_layout() {
        let _guard = serial();
        let dir = tmp("layout-missing");
        let tip = IndexedTip {
            height: 0,
            block_hash: Hash32([0u8; 32]),
            schema_version: SCHEMA_VERSION,
            txnum: 0,
        };
        {
            let s = Store::open(&dir).unwrap();
            let b = Store::batch();
            s.commit_tip_only(b, &tip).unwrap();
            let cf = s.cf("meta").unwrap();
            s.db.delete_cf(cf, b"layout").unwrap();
        }
        let err = match Store::open(&dir) {
            Ok(_) => panic!("a missing layout must not open"),
            Err(e) => e.to_string(),
        };
        assert!(err.contains("layout is missing"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn io_options_open_write_and_reopen() {
        let _guard = serial();
        let dir = tmp("io-options");
        let script = ScriptHash::from_script(b"\x51");
        let txid = Hash32::from_hex(&"66".repeat(32)).unwrap();
        let op = Outpoint { txid, vout: 1 };
        let val = UtxoValue {
            value_sat: 1234,
            script_hash: script,
            creation_txnum: 0,
        };
        let opts = StoreOptions {
            compression: StoreCompression::Zstd,
            compaction_rate_bytes_per_sec: 24 * 1024 * 1024,
            bytes_per_sync: 8 * 1024 * 1024,
            max_write_buffer_number: 4,
            ..StoreOptions::default()
        };
        {
            let s = Store::open_with(&dir, opts).unwrap();
            let mut b = Store::batch();
            put_block_at(&s, &mut b, 0, 0, 1);
            s.put_utxo(&mut b, &op, &val).unwrap();
            s.merge_history(&mut b, script, &codec::history_entry(0, 0).unwrap())
                .unwrap();
            let tip = IndexedTip {
                height: 0,
                block_hash: Hash32([7u8; 32]),
                schema_version: SCHEMA_VERSION,
                txnum: 1,
            };
            s.commit(b, &tip, &[txid]).unwrap();
            s.sync_blkinfo(0);
            s.compact_all().unwrap();
        }
        // Reopening with the defaults must read a database written with Zstd
        // and the limiter: mixed compression is not a schema change.
        let s = Store::open(&dir).unwrap();
        s.sync_blkinfo(0);
        assert_eq!(s.get_utxo(&op).unwrap().map(|v| v.value_sat), Some(1234));
        assert_eq!(s.history_for_script(script).unwrap().len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn lock_busy_is_classified() {
        let real = StoreError(
            "rocksdb: IO error: While lock file: /data/LOCK: Resource temporarily unavailable"
                .to_string(),
        );
        assert!(real.is_lock_busy());
        assert!(!StoreError("rocksdb: Corruption: checksum mismatch".to_string()).is_lock_busy());
        assert!(
            !StoreError("rocksdb: IO error: No such file or directory".to_string()).is_lock_busy()
        );
        assert!(!StoreError("layout is missing".to_string()).is_lock_busy());
    }

    #[test]
    fn opening_a_locked_store_reports_lock_busy() {
        let _guard = serial();
        let dir = tmp("lock-busy");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("LOCK"), b"").unwrap();
        // fcntl locks never conflict inside one process: take it from another.
        let mut holder = match std::process::Command::new("python3")
            .arg("-c")
            .arg(
                "import fcntl,sys,time\n\
                 f=open(sys.argv[1],'r+b')\n\
                 fcntl.lockf(f,fcntl.LOCK_EX)\n\
                 print('locked',flush=True)\n\
                 time.sleep(30)",
            )
            .arg(dir.join("LOCK"))
            .stdout(std::process::Stdio::piped())
            .spawn()
        {
            Ok(child) => child,
            Err(_) => {
                let _ = std::fs::remove_dir_all(&dir);
                return;
            }
        };
        // Wait until the child reports the lock is held.
        if let Some(out) = holder.stdout.as_mut() {
            let mut line = String::new();
            let _ = std::io::BufRead::read_line(&mut std::io::BufReader::new(out), &mut line);
        }
        let err = match Store::open(&dir) {
            Ok(_) => panic!("the LOCK is held by another process"),
            Err(e) => e,
        };
        assert!(err.is_lock_busy(), "{err}");
        let _ = holder.kill();
        let _ = holder.wait();
        let reopened = Store::open(&dir).expect("the lock is released after the holder dies");
        drop(reopened);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fast_disk_usage_skips_subdirectories() {
        let _guard = serial();
        let dir = tmp("fast-usage");
        let script = ScriptHash::from_script(b"\x52");
        let txid = Hash32::from_hex(&"77".repeat(32)).unwrap();
        let op = Outpoint { txid, vout: 0 };
        let val = UtxoValue {
            value_sat: 42,
            script_hash: script,
            creation_txnum: 0,
        };
        let s = Store::open(&dir).unwrap();
        let mut b = Store::batch();
        put_block_at(&s, &mut b, 0, 0, 1);
        s.put_utxo(&mut b, &op, &val).unwrap();
        s.merge_history(&mut b, script, &codec::history_entry(0, 0).unwrap())
            .unwrap();
        let tip = IndexedTip {
            height: 0,
            block_hash: Hash32([9u8; 32]),
            schema_version: SCHEMA_VERSION,
            txnum: 1,
        };
        s.commit(b, &tip, &[txid]).unwrap();
        s.flush().unwrap();
        // A cache-like subdirectory: the old recursive walk counted it, the
        // fast breakdown must not descend into it.
        let cache = dir.join("rawtx-cache");
        std::fs::create_dir_all(&cache).unwrap();
        std::fs::write(cache.join("a.tx"), vec![0u8; 4096]).unwrap();
        let fast = s.disk_usage_fast_bytes();
        let full = s.disk_usage_bytes();
        assert!(fast > 0, "{fast}");
        assert!(
            full >= fast + 4096,
            "fast={fast} full={full}: the cache subdirectory must be skipped by the fast path"
        );
        assert!(
            fast >= std::fs::metadata(s.txids_path()).unwrap().len(),
            "top-level files (txids.dat) must be counted: fast={fast}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn compaction_geometry_options_are_applied_to_every_family() {
        let _guard = serial();
        let dir = tmp("geometry");
        let opts = StoreOptions {
            level0_trigger: 6,
            level_multiplier: 12.0,
            target_file_size: 128 * 1024 * 1024,
            max_bytes_for_level_base: 1024 * 1024 * 1024,
            ..StoreOptions::default()
        };
        {
            let _s = Store::open_with(&dir, opts).unwrap();
        }
        let mut best: Option<(std::time::SystemTime, std::path::PathBuf)> = None;
        for e in std::fs::read_dir(&dir).unwrap().flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if name.starts_with("OPTIONS-") {
                let t = e.metadata().and_then(|m| m.modified()).ok();
                if let Some(t) = t {
                    if best.as_ref().is_none_or(|(bt, _)| t >= *bt) {
                        best = Some((t, e.path()));
                    }
                }
            }
        }
        let txt = std::fs::read_to_string(best.expect("OPTIONS file").1).unwrap();
        assert!(
            txt.matches("level0_file_num_compaction_trigger=6").count() >= CF_NAMES.len(),
            "trigger not applied to every CF"
        );
        assert!(
            txt.matches("max_bytes_for_level_multiplier=12.000000")
                .count()
                >= CF_NAMES.len(),
            "multiplier not applied to every CF"
        );
        assert!(
            txt.matches("target_file_size_base=134217728").count() >= CF_NAMES.len(),
            "target file size not applied to every CF"
        );
        assert!(
            txt.matches("max_bytes_for_level_base=1073741824").count() >= CF_NAMES.len(),
            "level base not applied to every CF"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn universal_compaction_style_is_applied() {
        let _guard = serial();
        let dir = tmp("universal");
        let opts = StoreOptions {
            compaction_style: StoreCompactionStyle::Universal,
            universal_max_size_amplification_percent: 150,
            ..StoreOptions::default()
        };
        {
            let _s = Store::open_with(&dir, opts).unwrap();
        }
        let mut best = None;
        for e in std::fs::read_dir(&dir).unwrap().flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if name.starts_with("OPTIONS-") {
                let t = e.metadata().and_then(|m| m.modified()).ok();
                if let Some(t) = t {
                    if best.as_ref().is_none_or(|(bt, _)| t >= *bt) {
                        best = Some((t, e.path()));
                    }
                }
            }
        }
        let txt = std::fs::read_to_string(best.expect("OPTIONS file").1).unwrap();
        assert!(
            txt.matches("compaction_style=kCompactionStyleUniversal")
                .count()
                >= CF_NAMES.len(),
            "universal style not applied to every CF"
        );
        assert!(
            txt.contains("max_size_amplification_percent=150"),
            "universal size amplification not applied"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn universal_compaction_writes_reads_and_reopens() {
        let _guard = serial();
        let dir = tmp("universal-rw");
        let script = ScriptHash::from_script(b"\x53");
        let txid = Hash32::from_hex(&"88".repeat(32)).unwrap();
        let op = Outpoint { txid, vout: 2 };
        let val = UtxoValue {
            value_sat: 777,
            script_hash: script,
            creation_txnum: 0,
        };
        let opts = StoreOptions {
            compaction_style: StoreCompactionStyle::Universal,
            compression: StoreCompression::Zstd,
            ..StoreOptions::default()
        };
        {
            let s = Store::open_with(&dir, opts.clone()).unwrap();
            let mut b = Store::batch();
            put_block_at(&s, &mut b, 0, 0, 1);
            s.put_utxo(&mut b, &op, &val).unwrap();
            s.merge_history(&mut b, script, &codec::history_entry(0, 0).unwrap())
                .unwrap();
            let tip = IndexedTip {
                height: 0,
                block_hash: Hash32([9u8; 32]),
                schema_version: SCHEMA_VERSION,
                txnum: 1,
            };
            s.commit(b, &tip, &[txid]).unwrap();
            s.sync_blkinfo(0);
            s.compact_all().unwrap();
            // After a compaction, reads and the history merge still work.
            assert_eq!(s.get_utxo(&op).unwrap().map(|v| v.value_sat), Some(777));
            assert_eq!(s.history_for_script(script).unwrap().len(), 1);
        }
        let s = Store::open_with(&dir, opts).unwrap();
        s.sync_blkinfo(0);
        assert_eq!(s.get_utxo(&op).unwrap().map(|v| v.value_sat), Some(777));
        assert_eq!(s.history_for_script(script).unwrap().len(), 1);
        assert_eq!(s.committed_tip().unwrap().map(|t| t.height), Some(0));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
