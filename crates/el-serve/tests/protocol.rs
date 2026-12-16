//! C7 — Electrum 1.4 fixtures exercised through the real JSON-RPC dispatcher.

use bitcoin::blockdata::constants::genesis_block;
use bitcoin::Network;
use el_mempool::Mempool;
use el_model::{
    BlockRecord, Chain, Hash32, IndexedTip, NetworkIdentity, Outpoint, ScriptHash, UtxoValue,
};
use el_rawtx::{BlockSource, RawtxConfig, RawtxError, Resolver};
use el_rpc::{CoreClient, CoreConfig};
use el_serve::{process_line, state, ClientRegistry, Shared, Stats};
use el_store::Store;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::atomic::AtomicU8;
use std::sync::{Arc, RwLock};
use std::time::Duration;

struct Fixture {
    dir: PathBuf,
    shared: Arc<Shared>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn fixture() -> (Fixture, ScriptHash, Hash32) {
    let dir = std::env::temp_dir().join(format!(
        "e-lite-protocol-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let store = Arc::new(Store::open(&dir).unwrap());

    let chain = Chain::Regtest;
    let genesis = Chain::Regtest.known_genesis().unwrap();
    let identity = NetworkIdentity::new(chain, genesis);
    store.init_identity(&identity).unwrap();

    let blockchain = Hash32::from_hex(&"aa".repeat(32)).unwrap();
    let txid = Hash32::from_hex(&"bb".repeat(32)).unwrap();
    let script = ScriptHash::from_script(b"\x51");
    let op = Outpoint { txid, vout: 0 };
    let utxo = UtxoValue {
        value_sat: 1000,
        script_hash: script,
        creation_txnum: 0,
    };

    let mut batch = Store::batch();
    store
        .put_block(
            &mut batch,
            &BlockRecord {
                height: 0,
                hash: blockchain,
                header: [0x42; 80],
                tx_count: 1,
                txnum_base: 0,
            },
        )
        .unwrap();
    store.put_occurrence(&mut batch, txid, 0).unwrap();
    store
        .merge_history(
            &mut batch,
            script,
            &el_model::codec::history_entry(0, 0).unwrap(),
        )
        .unwrap();
    store.put_utxo(&mut batch, &op, &utxo).unwrap();
    store
        .commit(
            batch,
            &IndexedTip {
                height: 0,
                block_hash: blockchain,
                schema_version: el_model::codec::SCHEMA_VERSION,
                txnum: 1,
            },
            &[txid],
        )
        .unwrap();

    let cookie = dir.join("cookie");
    std::fs::write(&cookie, "user:pass").unwrap();
    let core = CoreClient::connect(&CoreConfig {
        rpc_url: "http://127.0.0.1:1".to_string(),
        cookie_file: Some(cookie),
        core_datadir: None,
        rpc_user: None,
        rpc_password: None,
        chain,
        timeout: Duration::from_millis(200),
    })
    .unwrap();

    let resolver = Arc::new(
        Resolver::new(
            Arc::clone(&store),
            &RawtxConfig {
                enabled: true,
                ..RawtxConfig::local_only(chain)
            },
        )
        .unwrap(),
    );

    let shared = shared_for(store, core, resolver, identity, &dir);

    (
        Fixture {
            dir,
            shared: Arc::clone(&shared),
        },
        script,
        txid,
    )
}

/// The served state every fixture uses: READY, plain listener only, four
/// client slots, no providers.
fn shared_for(
    store: Arc<Store>,
    core: CoreClient,
    resolver: Arc<Resolver>,
    identity: NetworkIdentity,
    dir: &std::path::Path,
) -> Arc<Shared> {
    Arc::new(Shared {
        store,
        core,
        resolver,
        public_servers: Vec::new(),
        tx_sources: 0,
        rawtx_path: "tor".to_string(),
        provider_status: el_model::sync::Mutex::new(Vec::new()),
        provider_ready: std::sync::atomic::AtomicBool::new(false),
        tor_ready: std::sync::atomic::AtomicBool::new(false),
        clearnet_fallback: std::sync::atomic::AtomicBool::new(false),
        prefetch: el_serve::Prefetcher::disabled(),
        mempool: Arc::new(RwLock::new(Mempool::new())),
        relayfee: el_model::sync::Mutex::new(0.0),
        fee_estimates: el_model::sync::Mutex::new(std::collections::HashMap::new()),
        error_log: el_model::sync::Mutex::new(std::collections::HashMap::new()),
        clients: Arc::new(ClientRegistry::new()),
        readers: el_chain::ReaderTracker::new(),
        silent_payments_enabled: false,
        identity: RwLock::new(identity),
        headers: el_serve::HeaderCache::new(),
        db_bytes: el_model::sync::Mutex::new(el_serve::DbBytesCache::default()),
        dirty_scripts: el_serve::DirtyScripts::new(),
        data_dir: dir.to_path_buf(),
        core_datadir: dir.to_path_buf(),
        log_file: dir.join("e-lite.log"),
        listen: "127.0.0.1:0".to_string(),
        tls_listen: None,
        onion: el_model::sync::Mutex::new(None),
        onion_plain_port: 50001,
        onion_tls_port: 50002,
        banner_file: None,
        max_clients: 4,
        state: AtomicU8::new(state::READY),
        shutdown: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        lock: Arc::new(RwLock::new(())),
        stats: Stats::default(),
    })
}

fn call(shared: &Shared, id: u64, method: &str, params: Value) -> Value {
    let line = json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}).to_string();
    process_line(shared, &line)
}

#[test]
fn electrum_14_fixtures() {
    let (fx, script, txid) = fixture();
    let s = &fx.shared;

    let r = call(s, 1, "server.version", json!(["test", "1.4"]));
    assert_eq!(r["result"][1], "1.4", "{r}");
    assert!(r["result"][0].as_str().unwrap().starts_with("e-lite "));

    let r = call(s, 2, "server.features", json!([]));
    assert_eq!(
        r["result"]["genesis_hash"],
        Chain::Regtest.known_genesis().unwrap().to_hex()
    );
    assert_eq!(r["result"]["hash_function"], "sha256");
    assert_eq!(r["result"]["protocol_min"], "1.4");
    assert_eq!(r["result"]["protocol_max"], "1.7");

    let r = call(s, 3, "server.ping", json!([]));
    assert!(r["result"].is_null());

    let r = call(s, 4, "blockchain.headers.subscribe", json!([]));
    assert_eq!(r["result"]["height"], 0);
    assert_eq!(
        r["result"]["hex"].as_str().unwrap(),
        hex::encode([0x42u8; 80])
    );

    let r = call(s, 5, "blockchain.block.header", json!([0]));
    assert_eq!(r["result"].as_str().unwrap().len(), 160);

    let r = call(s, 6, "blockchain.block.headers", json!([0, 10]));
    assert_eq!(r["result"]["count"], 1);
    assert_eq!(r["result"]["max"], 2016);

    let sh = script.to_electrum_hex();
    let r = call(s, 7, "blockchain.scripthash.get_history", json!([sh]));
    assert_eq!(r["result"].as_array().unwrap().len(), 1);
    assert_eq!(r["result"][0]["tx_hash"], txid.to_hex());
    assert_eq!(r["result"][0]["height"], 0);

    let r = call(s, 8, "blockchain.scripthash.get_balance", json!([sh]));
    assert_eq!(r["result"]["confirmed"], 1000);
    assert_eq!(r["result"]["unconfirmed"], 0);

    let r = call(s, 9, "blockchain.scripthash.listunspent", json!([sh]));
    assert_eq!(r["result"].as_array().unwrap().len(), 1);
    assert_eq!(r["result"][0]["tx_hash"], txid.to_hex());
    assert_eq!(r["result"][0]["value"], 1000);

    let r = call(s, 10, "blockchain.scripthash.subscribe", json!([sh]));
    assert_eq!(r["result"].as_str().unwrap().len(), 64);

    let r = call(
        s,
        11,
        "blockchain.transaction.get_merkle",
        json!([txid.to_hex(), 0]),
    );
    assert_eq!(r["result"]["pos"], 0);
    assert_eq!(r["result"]["merkle"].as_array().unwrap().len(), 0);

    let r = call(
        s,
        12,
        "blockchain.transaction.id_from_pos",
        json!([0, 0, true]),
    );
    assert_eq!(r["result"]["tx_hash"], txid.to_hex());

    let r = call(
        s,
        13,
        "blockchain.scripthash.get_history",
        json!(["00".repeat(32)]),
    );
    assert_eq!(r["result"], json!([]));

    let r = call(s, 14, "does.not.exist", json!([]));
    assert_eq!(r["error"]["code"], -32601);

    let r = call(s, 15, "server.add_peer", json!([{}]));
    assert_eq!(r["result"], json!(false), "{r}");
}

#[test]
fn waiting_for_core_rejects_features() {
    let (fx, _, _) = fixture();
    fx.shared.set_state(state::WAITING_FOR_CORE);
    let r = call(&fx.shared, 1, "server.features", json!([]));
    assert_eq!(r["error"]["code"], -32000);
    assert!(r["error"]["message"]
        .as_str()
        .unwrap()
        .contains("waiting for Bitcoin Core"));
}

#[test]
fn building_state_is_not_an_empty_answer() {
    let (fx, script, _) = fixture();
    fx.shared.set_state(state::BUILDING);
    let r = call(
        &fx.shared,
        1,
        "blockchain.scripthash.get_history",
        json!([script.to_electrum_hex()]),
    );
    assert_eq!(r["error"]["code"], -32000);
    assert!(r["error"]["message"].as_str().unwrap().contains("building"));
}

#[test]
fn online_history_waits_only_for_the_live_ready_transition() {
    use std::io::{BufRead, BufReader, Write};
    use std::net::{TcpListener, TcpStream};
    let (fx, script, _) = fixture();
    fx.shared.set_state(state::READY);
    fx.shared.set_state(state::BUILDING);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    el_serve::start_listener_on(listener, Arc::clone(&fx.shared), None);
    let mut socket = TcpStream::connect(addr).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_millis(100)))
        .unwrap();
    let query = json!({
        "jsonrpc":"2.0", "id":1, "method":"blockchain.scripthash.get_history",
        "params":[script.to_electrum_hex()]
    });
    writeln!(socket, "{query}").unwrap();
    let mut reader = BufReader::new(socket);
    let mut response = String::new();
    let err = reader.read_line(&mut response).unwrap_err();
    assert!(matches!(
        err.kind(),
        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
    ));
    assert!(response.is_empty(), "{response}");
    reader
        .get_ref()
        .set_read_timeout(Some(Duration::from_secs(1)))
        .unwrap();
    fx.shared.set_state(state::READY);
    reader.read_line(&mut response).unwrap();
    let value: Value = serde_json::from_str(&response).unwrap();
    assert!(value["result"].is_array(), "{response}");
}

#[test]
fn malformed_json_and_bad_params() {
    let (fx, _, _) = fixture();
    let r = process_line(&fx.shared, "{not json");
    assert_eq!(r["error"]["code"], -32700);
    let r = call(
        &fx.shared,
        1,
        "blockchain.scripthash.get_history",
        json!(["zz"]),
    );
    assert_eq!(r["error"]["code"], -32602);
    let r = call(&fx.shared, 2, "blockchain.block.header", json!(["nope"]));
    assert_eq!(r["error"]["code"], -32602);
}

#[test]
fn incompatible_protocol_is_rejected() {
    let (fx, _, _) = fixture();
    let r = call(&fx.shared, 1, "server.version", json!(["old", "1.2"]));
    assert_eq!(r["error"]["code"], -32000);
}

#[test]
fn future_protocol_versions_fall_back_to_the_previous_available() {
    let (fx, _, _) = fixture();
    for (id, (requested, expected)) in [
        ("1.4.3", "1.4.2"),
        ("1.5", "1.4.2"),
        ("1.6", "1.6"),
        ("1.7", "1.7"),
        ("1.8", "1.7"),
    ]
    .into_iter()
    .enumerate()
    {
        let r = call(
            &fx.shared,
            id as u64,
            "server.version",
            json!(["test", requested]),
        );
        assert_eq!(r["result"][1], expected, "{requested}: {r}");
    }
    let r = call(
        &fx.shared,
        10,
        "server.version",
        json!(["test", ["1.5", "1.8"]]),
    );
    assert_eq!(r["result"][1], "1.7", "{r}");
}

#[test]
fn silent_payments_are_gated_with_an_explicit_error() {
    let (fx, _, _) = fixture();
    for method in [
        "blockchain.silentpayments.subscribe",
        "blockchain.silentpayments.unsubscribe",
    ] {
        let r = call(&fx.shared, 1, method, json!(["00", "00", 0, []]));
        assert_eq!(r["error"]["code"], -32000, "{r}");
        assert!(
            r["error"]["message"]
                .as_str()
                .unwrap()
                .contains("silent payments"),
            "{r}"
        );
    }
}

struct SlowSource {
    block: Vec<u8>,
    delay: Duration,
    only_first: bool,
    calls: std::sync::atomic::AtomicUsize,
}

impl BlockSource for SlowSource {
    fn name(&self) -> &str {
        "slow"
    }

    fn fetch_block(&self, _hash: &Hash32) -> std::result::Result<Vec<u8>, RawtxError> {
        let count = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if count == 0 || !self.only_first {
            std::thread::sleep(self.delay);
        }
        Ok(self.block.clone())
    }
}

/// A served index with one transaction whose block only a slow external
/// source has.
fn slow_fixture(delay: Duration) -> (Arc<Shared>, Hash32, std::path::PathBuf) {
    slow_fixture_with_deadline(delay, 45, false)
}

fn slow_fixture_with_deadline(
    delay: Duration,
    deadline: u64,
    only_first: bool,
) -> (Arc<Shared>, Hash32, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!(
        "e-lite-slow-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let store = Arc::new(Store::open(&dir).unwrap());
    let block = genesis_block(Network::Regtest);
    let block_hash = Hash32::from_hex(&block.block_hash().to_string()).unwrap();
    let header: [u8; 80] = bitcoin::consensus::serialize(&block.header)
        .try_into()
        .unwrap();
    let txid = Hash32::from_hex(&block.txdata[0].compute_txid().to_string()).unwrap();
    let identity = NetworkIdentity::new(Chain::Regtest, block_hash);
    store.init_identity(&identity).unwrap();
    let mut batch = Store::batch();
    store
        .put_block(
            &mut batch,
            &BlockRecord {
                height: 0,
                hash: block_hash,
                header,
                tx_count: 1,
                txnum_base: 0,
            },
        )
        .unwrap();
    store.put_occurrence(&mut batch, txid, 0).unwrap();
    store
        .commit(
            batch,
            &IndexedTip {
                height: 0,
                block_hash,
                schema_version: el_model::codec::SCHEMA_VERSION,
                txnum: 1,
            },
            &[txid],
        )
        .unwrap();

    let cookie = dir.join("cookie");
    std::fs::write(&cookie, "user:pass").unwrap();
    let core = CoreClient::connect(&CoreConfig {
        rpc_url: "http://127.0.0.1:1".to_string(),
        cookie_file: Some(cookie),
        core_datadir: None,
        rpc_user: None,
        rpc_password: None,
        chain: Chain::Regtest,
        timeout: Duration::from_millis(100),
    })
    .unwrap();
    let resolver = Arc::new(
        Resolver::new(
            Arc::clone(&store),
            &RawtxConfig {
                enabled: false,
                cache_mib: 0,
                decoys: 0,
                tor_socks: None,
                allow_clearnet: true,
                fallback_clearnet: false,
                request_timeout_seconds: 15,
                tor_request_timeout_seconds: 15,
                tor_connect_timeout_seconds: 15,
                tor_stall_timeout_seconds: 15,
                provider_cooldown_seconds: 120,
                max_parallel_fetches: 4,
                cache_dir: None,
                use_p2p: false,
                use_esplora: false,
                p2p_v2: false,
                esplora_urls: Vec::new(),
                p2p_peers: Vec::new(),
                p2p_timeout: Duration::from_secs(1),
                p2p_tor_timeout: Duration::from_secs(1),
                chain: Chain::Regtest,
                privacy: el_rawtx::PrivacyParams::default(),
                electrum_servers: Vec::new(),
                path: el_rawtx::ExternalPath::Auto,
                wallet_deadline_seconds: deadline,
                txid_attempt_seconds: 3,
                txid_race: true,
                decoy_sessions: el_rawtx::DecoySessions::SameRound,
                sessions_total: 16,
                jitter_ms: 50,
                prefetch_history_blocks: 0,
                p2p_blocks_per_peer: 3,
                provider_quota: 1.5,
                tor_streams: 8,
            },
        )
        .unwrap()
        .with_external(Arc::new(SlowSource {
            block: bitcoin::consensus::serialize(&block),
            delay,
            only_first,
            calls: std::sync::atomic::AtomicUsize::new(0),
        })),
    );
    let shared = shared_for(store, core, resolver, identity, &dir);
    (shared, txid, dir)
}

#[test]
fn a_temporary_transaction_failure_does_not_send_sparrow_a_missing_item() {
    use std::io::{BufRead, BufReader, Write};
    use std::net::{TcpListener, TcpStream};
    let (shared, txid, _dir) = slow_fixture_with_deadline(Duration::from_secs(4), 3, true);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    el_serve::start_listener_on(listener, shared, None);
    let send_batch = |items: Value| {
        let mut sock = TcpStream::connect(addr).unwrap();
        sock.set_read_timeout(Some(Duration::from_secs(8))).unwrap();
        writeln!(sock, "{items}").unwrap();
        let mut line = String::new();
        BufReader::new(sock).read_line(&mut line).unwrap();
        line
    };
    let get = |id| json!({"jsonrpc":"2.0","id":id,"method":"blockchain.transaction.get","params":[txid.to_hex()]});
    let first = send_batch(json!([
        get(1),
        {"jsonrpc":"2.0","id":2,"method":"server.ping","params":[]}
    ]));
    assert!(
        first.is_empty(),
        "no batch or -32000 must reach the wallet: {first}"
    );

    let next: Value = serde_json::from_str(&send_batch(json!([
        get(3),
        {"jsonrpc":"2.0","id":4,"method":"blockchain.scripthash.subscribe","params":["00".repeat(32)]}
    ]))).unwrap();
    assert_eq!(next[0]["id"], 3);
    assert!(next[0]["result"].as_str().unwrap().len() > 100);
    assert_eq!(next[1]["id"], 4);
    assert_eq!(next[1]["result"], Value::Null);
}

#[test]
fn slow_transaction_get_does_not_hold_the_index_lock() {
    let (shared, txid, dir) = slow_fixture(Duration::from_millis(500));

    let worker = Arc::clone(&shared);
    let call = std::thread::spawn(move || {
        let line = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "blockchain.transaction.get",
            "params": [txid.to_hex()]
        })
        .to_string();
        process_line(&worker, &line)
    });
    std::thread::sleep(Duration::from_millis(80));
    // The resolver is still fetching the block. The index commit lock must be
    // free: a slow transaction.get must never stall indexing.
    let guard = shared
        .lock
        .try_write()
        .expect("index lock must not be held during resolver I/O");
    drop(guard);
    let response = call.join().unwrap();
    assert!(response.get("error").is_none(), "{response}");
    assert!(response["result"].as_str().unwrap().len() > 100);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_slow_transaction_get_does_not_hold_the_connection() {
    // AUD-160: on one connection, a transaction.get waiting on a download
    // must not hold the requests sent after it (no head-of-line blocking).
    use std::io::{BufRead, BufReader, Write};
    use std::net::{TcpListener, TcpStream};

    let delay = Duration::from_millis(1500);
    let (shared, txid, dir) = slow_fixture(delay);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    el_serve::start_listener_on(listener, Arc::clone(&shared), None);
    let sock = TcpStream::connect(addr).unwrap();
    sock.set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let mut writer = sock.try_clone().unwrap();
    let mut reader = BufReader::new(sock);
    let slow = json!({"jsonrpc":"2.0","id":10,"method":"blockchain.transaction.get",
        "params":[txid.to_hex()]});
    let ping = json!({"jsonrpc":"2.0","id":11,"method":"server.ping","params":[]});
    let started = std::time::Instant::now();
    writer
        .write_all(format!("{slow}\n{ping}\n").as_bytes())
        .unwrap();
    writer.flush().unwrap();
    let mut answers = Vec::new();
    for _ in 0..2 {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let v: Value = serde_json::from_str(&line).unwrap();
        answers.push((v, started.elapsed()));
    }
    assert_eq!(
        answers[0].0["id"], 11,
        "the ping must not wait: {answers:?}"
    );
    assert!(answers[0].1 < delay, "{answers:?}");
    assert_eq!(answers[1].0["id"], 10);
    assert!(answers[1].0["result"].as_str().unwrap().len() > 100);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn fee_and_mempool_methods_never_return_method_not_found() {
    let (fx, script, _) = fixture();
    let r = call(&fx.shared, 1, "blockchain.relayfee", json!([]));
    assert!(r["result"].as_f64().unwrap() > 0.0, "{r}");
    let r = call(&fx.shared, 2, "blockchain.estimatefee", json!([6]));
    assert!(r["result"].as_f64().unwrap() > 0.0, "{r}");
    let r = call(&fx.shared, 3, "mempool.get_fee_histogram", json!([]));
    assert_eq!(r["result"], json!([]), "{r}");
    let r = call(&fx.shared, 5, "mempool.get_info", json!([]));
    assert_ne!(
        r["error"]["code"], -32601,
        "mempool.get_info must be implemented: {r}"
    );
    let r = call(
        &fx.shared,
        6,
        "blockchain.estimatefee",
        json!([2, "economical"]),
    );
    assert!(r["result"].as_f64().unwrap() > 0.0, "{r}");
    let r = call(&fx.shared, 7, "blockchain.estimatefee", json!([2, "bogus"]));
    assert_eq!(r["error"]["code"], -32602, "{r}");
    let r = call(
        &fx.shared,
        4,
        "blockchain.scripthash.get_mempool",
        json!([script.to_electrum_hex()]),
    );
    assert_eq!(r["result"], json!([]), "{r}");
}

#[test]
fn tls_listener_completes_handshake_and_serves() {
    use rustls::pki_types::pem::PemObject;
    use std::io::{BufRead, Write};

    let (fx, _script, _txid) = fixture();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let fixtures = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let cert = fixtures.join("tls-cert.pem");
    let key = fixtures.join("tls-key.pem");
    let ca = fixtures.join("tls-ca.pem");
    let watcher = Arc::new(el_serve::CertWatcher::load(cert.clone(), key, Duration::ZERO).unwrap());
    el_serve::start_listener_on(listener, Arc::clone(&fx.shared), Some(watcher));

    let mut roots = rustls::RootCertStore::empty();
    for item in rustls::pki_types::CertificateDer::pem_file_iter(&ca).unwrap() {
        roots.add(item.unwrap()).unwrap();
    }
    let config = rustls::ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let name = rustls::pki_types::ServerName::try_from("localhost").unwrap();
    let conn = rustls::ClientConnection::new(Arc::new(config), name).unwrap();
    let sock = std::net::TcpStream::connect(addr).unwrap();
    sock.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let mut tls = rustls::StreamOwned::new(conn, sock);

    tls.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":7,\"method\":\"server.ping\",\"params\":[]}\n")
        .unwrap();
    tls.flush().unwrap();

    let mut reader = std::io::BufReader::new(tls);
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let response: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(response["id"], json!(7));
    assert_eq!(response["result"], Value::Null);
    assert!(
        fx.shared
            .stats
            .tls_handshakes
            .load(std::sync::atomic::Ordering::Relaxed)
            >= 1
    );

    // The notifier must be able to write while the reader is idle: this is the
    // reason the read loop releases the TLS connection lock between attempts.
    let clients = fx.shared.clients.snapshot();
    assert_eq!(clients.len(), 1);
    assert!(clients[0].send(&json!({
        "jsonrpc": "2.0",
        "method": "e-lite.test.notification",
        "params": ["ok"],
    })));
    line.clear();
    reader.read_line(&mut line).unwrap();
    let notification: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(notification["method"], "e-lite.test.notification");
    assert_eq!(notification["params"], json!(["ok"]));
}

#[test]
fn block_headers_shape_depends_on_the_negotiated_version() {
    let (fx, _script, _txid) = fixture();
    let v16 = el_serve::ProtocolVersion::new(1, 6, 0);
    let r = el_serve::dispatch_for(
        &fx.shared,
        None,
        v16,
        "blockchain.block.headers",
        &json!([0, 10]),
    )
    .unwrap();
    assert_eq!(r["count"], 1);
    assert_eq!(r["headers"].as_array().unwrap().len(), 1, "{r}");
    assert!(r.get("hex").is_none(), "{r}");

    let v14 = el_serve::ProtocolVersion::new(1, 4, 0);
    let r = el_serve::dispatch_for(
        &fx.shared,
        None,
        v14,
        "blockchain.block.headers",
        &json!([0, 10]),
    )
    .unwrap();
    assert_eq!(r["count"], 1);
    assert!(r["hex"].is_string(), "{r}");
    assert!(r.get("headers").is_none(), "{r}");
}

#[test]
fn electrum_17_features_ping_and_shapes() {
    let (fx, _script, txid) = fixture();
    let v17 = el_serve::ProtocolVersion::new(1, 7, 0);

    let features =
        el_serve::dispatch_for(&fx.shared, None, v17, "server.features", &json!([])).unwrap();
    assert_eq!(features["protocol_max"], "1.7");
    assert!(features.get("hash_function").is_none(), "{features}");

    let features16 = el_serve::dispatch_for(
        &fx.shared,
        None,
        el_serve::ProtocolVersion::new(1, 6, 0),
        "server.features",
        &json!([]),
    )
    .unwrap();
    assert_eq!(features16["hash_function"], "sha256");

    let pong = el_serve::dispatch_for(&fx.shared, None, v17, "server.ping", &json!([5])).unwrap();
    assert_eq!(pong["data"].as_str().unwrap().len(), 5);
    let old = el_serve::dispatch_for(
        &fx.shared,
        None,
        el_serve::ProtocolVersion::new(1, 6, 0),
        "server.ping",
        &json!([]),
    )
    .unwrap();
    assert_eq!(old, Value::Null);
    assert!(
        el_serve::dispatch_for(&fx.shared, None, v17, "server.ping", &json!([2_000_000])).is_err()
    );

    let recent =
        el_serve::dispatch_for(&fx.shared, None, v17, "mempool.recent", &json!([])).unwrap();
    assert_eq!(recent, json!([]));

    let script_hex = "51";
    let history = el_serve::dispatch_for(
        &fx.shared,
        None,
        v17,
        "blockchain.scriptpubkey.get_history",
        &json!([script_hex]),
    )
    .unwrap();
    assert_eq!(history["history"].as_array().unwrap().len(), 1, "{history}");
    let balance = el_serve::dispatch_for(
        &fx.shared,
        None,
        v17,
        "blockchain.scriptpubkey.get_balance",
        &json!([script_hex]),
    )
    .unwrap();
    assert_eq!(balance["confirmed"], 1000);
    let unspent = el_serve::dispatch_for(
        &fx.shared,
        None,
        v17,
        "blockchain.scriptpubkey.listunspent",
        &json!([script_hex]),
    )
    .unwrap();
    assert_eq!(unspent["utxos"].as_array().unwrap().len(), 1, "{unspent}");
    let mempool = el_serve::dispatch_for(
        &fx.shared,
        None,
        v17,
        "blockchain.scriptpubkey.get_mempool",
        &json!([script_hex]),
    )
    .unwrap();
    assert_eq!(mempool["history"], json!([]));

    let status = el_serve::dispatch_for(
        &fx.shared,
        None,
        v17,
        "blockchain.outpoint.get_status",
        &json!([txid.to_hex(), 0, script_hex]),
    )
    .unwrap();
    assert_eq!(status["funder_height"], 0, "{status}");
    assert!(status.get("spender_txhash").is_none(), "{status}");

    // Wrong spk_hint must not invent an answer.
    let mismatched = el_serve::dispatch_for(
        &fx.shared,
        None,
        v17,
        "blockchain.outpoint.get_status",
        &json!([txid.to_hex(), 0, "52"]),
    )
    .unwrap();
    assert_eq!(mismatched, json!({}));

    let unknown = el_serve::dispatch_for(
        &fx.shared,
        None,
        v17,
        "blockchain.outpoint.get_status",
        &json!(["00".repeat(32), 0, script_hex]),
    )
    .unwrap();
    assert_eq!(unknown, json!({}));
}

#[test]
fn testmempoolaccept_is_reachable() {
    let (fx, _, _) = fixture();
    let v17 = el_serve::ProtocolVersion::new(1, 7, 0);
    let r = el_serve::dispatch_for(
        &fx.shared,
        None,
        v17,
        "blockchain.transaction.testmempoolaccept",
        &json!([["00"]]),
    );
    let error = r.unwrap_err();
    assert_ne!(error.code, -32601, "method must exist");
}

#[test]
fn scriptpubkey_subscription_returns_a_status() {
    use std::io::{BufRead, BufReader, Write};
    use std::net::{TcpListener, TcpStream};

    let (fx, _script, _txid) = fixture();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    el_serve::start_listener_on(listener, Arc::clone(&fx.shared), None);
    let sock = TcpStream::connect(addr).unwrap();
    sock.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let mut writer = sock.try_clone().unwrap();
    let mut reader = BufReader::new(sock);
    let mut call = |id: u64, method: &str, params: Value| {
        writer
            .write_all(
                (json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}).to_string()
                    + "\n")
                    .as_bytes(),
            )
            .unwrap();
        writer.flush().unwrap();
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        serde_json::from_str::<Value>(&line).unwrap()
    };

    let r = call(1, "server.version", json!(["test", "1.7"]));
    assert_eq!(r["result"][1], "1.7", "{r}");
    let r = call(2, "blockchain.scriptpubkey.subscribe", json!(["51"]));
    assert!(r["result"].is_string(), "{r}");
    let r = call(3, "blockchain.scriptpubkey.unsubscribe", json!(["51"]));
    assert_eq!(r["result"], json!(true), "{r}");
    let r = call(4, "blockchain.scriptpubkey.unsubscribe", json!(["51"]));
    assert_eq!(r["result"], json!(false), "{r}");
}

#[test]
fn batches_are_answered_in_order() {
    let (fx, script, _txid) = fixture();
    let s = &fx.shared;
    // A page of history requests (run in parallel), a notification, an
    // invalid item and a method error: one array back, in request order.
    let mut items: Vec<Value> = (0..20)
        .map(|i| {
            json!({"jsonrpc":"2.0","id":i,"method":"blockchain.scripthash.get_history",
                   "params":[script.to_electrum_hex()]})
        })
        .collect();
    items.push(json!({"jsonrpc":"2.0","method":"server.ping","params":[]}));
    items.push(json!(7));
    items.push(
        json!({"jsonrpc":"2.0","id":"bad","method":"blockchain.block.header","params":["x"]}),
    );
    let r = process_line(s, &Value::Array(items).to_string());
    let arr = r.as_array().expect("batch answer is an array");
    assert_eq!(arr.len(), 22, "the notification gets no response");
    // Measurement counters: one line, one counter per item (never per line).
    assert_eq!(
        s.stats
            .batch_lines
            .load(std::sync::atomic::Ordering::Relaxed),
        1
    );
    // Every item counts, including the notification that gets no response.
    assert_eq!(
        s.stats
            .batch_items
            .load(std::sync::atomic::Ordering::Relaxed),
        23
    );
    assert_eq!(
        s.stats
            .batch_max_items
            .load(std::sync::atomic::Ordering::Relaxed),
        23
    );
    for (i, item) in arr.iter().take(20).enumerate() {
        assert_eq!(item["id"], i as u64);
        assert!(item["result"].is_array(), "{item}");
    }
    assert_eq!(arr[20]["error"]["code"], -32600);
    assert_eq!(arr[21]["id"], "bad");
    assert_eq!(arr[21]["error"]["code"], -32602);

    let r = process_line(s, "[]");
    assert_eq!(r["error"]["code"], -32600);
    let only_notes = el_serve::process_line_for(
        s,
        None,
        r#"[{"jsonrpc":"2.0","method":"server.ping","params":[]}]"#,
    );
    assert!(only_notes.response.is_none());
    let huge = Value::Array(vec![
        json!({"jsonrpc":"2.0","id":1,"method":"server.ping"});
        el_serve::MAX_BATCH_REQUESTS + 1
    ]);
    let r = process_line(s, &huge.to_string());
    assert_eq!(r["error"]["code"], -32600);
}

#[test]
fn notifications_are_not_answered() {
    let (fx, _script, _txid) = fixture();
    let outcome = el_serve::process_line_for(
        &fx.shared,
        None,
        r#"{"jsonrpc":"2.0","method":"server.ping","params":[]}"#,
    );
    assert!(
        outcome.response.is_none(),
        "notification must not be answered"
    );
    assert!(!outcome.close);

    let outcome = el_serve::process_line_for(
        &fx.shared,
        None,
        r#"{"jsonrpc":"2.0","id":1,"method":"server.ping","params":[]}"#,
    );
    assert_eq!(outcome.response.unwrap()["result"], Value::Null);
}

#[test]
fn rate_limit_throttles_without_errors() {
    use std::io::{BufRead, BufReader, Write};
    use std::net::{TcpListener, TcpStream};

    let (fx, _script, _txid) = fixture();
    fx.shared.clients.set_rate_limit(2, 1);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    el_serve::start_listener_on(listener, Arc::clone(&fx.shared), None);

    let sock = TcpStream::connect(addr).unwrap();
    sock.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let mut writer = sock.try_clone().unwrap();
    let mut reader = BufReader::new(sock);
    let mut write = |value: Value| {
        writer.write_all(value.to_string().as_bytes()).unwrap();
        writer.write_all(b"\n").unwrap();
        writer.flush().unwrap();
    };
    let mut read = || {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        serde_json::from_str::<Value>(&line).unwrap()
    };

    write(json!({"jsonrpc":"2.0","id":1,"method":"server.version","params":["test","1.4"]}));
    assert!(read()["result"].is_array());

    let started = std::time::Instant::now();
    for id in 2..=6 {
        write(json!({"jsonrpc":"2.0","id":id,"method":"server.ping","params":[]}));
        let response = read();
        assert_eq!(
            response["result"],
            Value::Null,
            "throttled request must still succeed: {response}"
        );
    }
    assert!(
        started.elapsed() >= Duration::from_millis(1500),
        "burst should be delayed, not rejected"
    );
}

#[test]
fn server_version_negotiation_and_connection_lifecycle() {
    use std::io::{BufRead, BufReader, Write};
    use std::net::{TcpListener, TcpStream};

    let (fx, script, _txid) = fixture();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    el_serve::start_listener_on(listener, Arc::clone(&fx.shared), None);

    let sock = TcpStream::connect(addr).unwrap();
    sock.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let mut writer = sock.try_clone().unwrap();
    let mut reader = BufReader::new(sock);

    let mut send = |value: Value| {
        writer.write_all(value.to_string().as_bytes()).unwrap();
        writer.write_all(b"\n").unwrap();
        writer.flush().unwrap();
    };
    let mut read = || {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        serde_json::from_str::<Value>(&line).unwrap()
    };

    send(
        json!({"jsonrpc":"2.0","id":1,"method":"server.version","params":["test",["1.4","1.4.2"]]}),
    );
    let response = read();
    assert_eq!(response["result"][1], "1.4.2", "{response}");

    send(json!({"jsonrpc":"2.0","id":2,"method":"server.version","params":["test","1.4"]}));
    let response = read();
    assert_eq!(response["error"]["code"], -32600, "{response}");

    let sh = script.to_electrum_hex();
    send(json!({"jsonrpc":"2.0","id":3,"method":"blockchain.scripthash.subscribe","params":[sh]}));
    let response = read();
    assert!(response["result"].is_string(), "{response}");

    send(
        json!({"jsonrpc":"2.0","id":4,"method":"blockchain.scripthash.unsubscribe","params":[sh]}),
    );
    let response = read();
    assert_eq!(response["result"], json!(true), "{response}");

    send(
        json!({"jsonrpc":"2.0","id":5,"method":"blockchain.scripthash.unsubscribe","params":[sh]}),
    );
    let response = read();
    assert_eq!(response["result"], json!(false), "{response}");

    // A non-version first message caps negotiation at 1.4.2 even if the client
    // asks for 1.6: 1.6 requires server.version to be the first message.
    let sock3 = TcpStream::connect(addr).unwrap();
    sock3
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut writer3 = sock3.try_clone().unwrap();
    let mut reader3 = BufReader::new(sock3);
    writer3
        .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"server.ping\",\"params\":[]}\n")
        .unwrap();
    writer3.flush().unwrap();
    let mut line = String::new();
    reader3.read_line(&mut line).unwrap();
    writer3
        .write_all(
            b"{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"server.version\",\"params\":[\"late\",\"1.6\"]}\n",
        )
        .unwrap();
    writer3.flush().unwrap();
    line.clear();
    reader3.read_line(&mut line).unwrap();
    let response: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(
        response["result"][1], "1.4.2",
        "a late server.version must not negotiate 1.6: {response}"
    );

    // A fresh 1.6 connection gets the 1.6 headers shape.
    let sock4 = TcpStream::connect(addr).unwrap();
    sock4
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut writer4 = sock4.try_clone().unwrap();
    let mut reader4 = BufReader::new(sock4);
    writer4
        .write_all(
            b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"server.version\",\"params\":[\"modern\",\"1.6\"]}\n",
        )
        .unwrap();
    writer4.flush().unwrap();
    let mut line = String::new();
    reader4.read_line(&mut line).unwrap();
    let response: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(response["result"][1], "1.6", "{response}");
    writer4
        .write_all(
            b"{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"blockchain.block.headers\",\"params\":[0,2]}\n",
        )
        .unwrap();
    writer4.flush().unwrap();
    line.clear();
    reader4.read_line(&mut line).unwrap();
    let response: Value = serde_json::from_str(&line).unwrap();
    assert!(response["result"]["headers"].is_array(), "{response}");
    assert!(response["result"].get("hex").is_none(), "{response}");

    // A connection with no common protocol gets the error and is closed.
    let sock2 = TcpStream::connect(addr).unwrap();
    sock2
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut writer2 = sock2.try_clone().unwrap();
    let mut reader2 = BufReader::new(sock2);
    writer2
        .write_all(br#"{"jsonrpc":"2.0","id":1,"method":"server.version","params":["old","1.2"]}"#)
        .unwrap();
    writer2.write_all(b"\n").unwrap();
    writer2.flush().unwrap();
    let mut line = String::new();
    reader2.read_line(&mut line).unwrap();
    let response: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(response["error"]["code"], -32000, "{response}");
    line.clear();
    assert_eq!(
        reader2.read_line(&mut line).unwrap(),
        0,
        "server must close after a fatal version mismatch"
    );
}

#[test]
fn listunspent_follows_block_order_not_txid_order() {
    // AUD-146: several UTXOs of one script in one block are listed by the
    // transaction's position in the block, as Electrum expects.
    let (fx, script, txid) = fixture();
    let s = &fx.shared;
    let late = Hash32::from_hex(&"01".repeat(32)).unwrap(); // smallest txid, last in block
    let middle = Hash32::from_hex(&"ff".repeat(32)).unwrap(); // largest txid, middle
    let block1 = Hash32::from_hex(&"02".repeat(32)).unwrap();
    let mut batch = Store::batch();
    s.store
        .put_block(
            &mut batch,
            &BlockRecord {
                height: 1,
                hash: block1,
                header: [0x02; 80],
                tx_count: 3,
                txnum_base: 1,
            },
        )
        .unwrap();
    // txnum 1 is a filler, 2 is `middle` (pos 1) and 3 is `late` (pos 2).
    for (id, txnum, pos) in [(middle, 2u64, 1u32), (late, 3, 2)] {
        s.store.put_occurrence(&mut batch, id, txnum).unwrap();
        s.store
            .put_utxo(
                &mut batch,
                &Outpoint { txid: id, vout: 0 },
                &UtxoValue {
                    value_sat: 5,
                    script_hash: script,
                    creation_txnum: txnum,
                },
            )
            .unwrap();
        let _ = pos;
    }
    // The flat txid file must contain the three txnums of block 1.
    let tip = s.store.committed_tip().unwrap().unwrap();
    s.store
        .commit(
            batch,
            &IndexedTip {
                height: 1,
                block_hash: block1,
                schema_version: tip.schema_version,
                txnum: 4,
            },
            &[Hash32::ZERO, middle, late],
        )
        .unwrap();

    let r = call(
        s,
        1,
        "blockchain.scripthash.listunspent",
        json!([script.to_electrum_hex()]),
    );
    let order: Vec<String> = r["result"]
        .as_array()
        .unwrap()
        .iter()
        .map(|u| u["tx_hash"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(order, vec![txid.to_hex(), middle.to_hex(), late.to_hex()]);
}

/// AUD-170: the `max_clients` slot and the registry entry are released when
/// a connection ends, however it ends. With a leak the listener would refuse
/// every client after `max_clients` connections.
#[test]
fn closed_connections_release_their_slot_and_registry_entry() {
    use std::io::{BufRead, BufReader, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::atomic::Ordering;

    let (fx, _script, _txid) = fixture();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    el_serve::start_listener_on(listener, Arc::clone(&fx.shared), None);
    let ping = |sock: &TcpStream| {
        sock.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut writer = sock.try_clone().unwrap();
        writer
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"server.ping\",\"params\":[]}\n")
            .unwrap();
        let mut line = String::new();
        BufReader::new(sock.try_clone().unwrap())
            .read_line(&mut line)
            .unwrap();
        assert!(line.contains("\"id\":1"), "{line}");
    };
    let settled = |shared: &Shared| {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            if shared.clients.is_empty() && shared.stats.clients.load(Ordering::SeqCst) == 0 {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        false
    };

    // Three times `max_clients` (4), one after another.
    for _ in 0..12 {
        let sock = TcpStream::connect(addr).unwrap();
        ping(&sock);
        drop(sock);
        assert!(settled(&fx.shared), "slot or registry entry not released");
    }
    // A full house still closes down to zero.
    let socks: Vec<TcpStream> = (0..4).map(|_| TcpStream::connect(addr).unwrap()).collect();
    socks.iter().for_each(ping);
    assert_eq!(fx.shared.stats.clients.load(Ordering::SeqCst), 4);
    drop(socks);
    assert!(settled(&fx.shared), "slots not released after a full house");
    ping(&TcpStream::connect(addr).unwrap());
}

/// The once-a-minute error log is keyed by method: a client inventing method
/// names must not grow it, and its text must not reach the log.
#[test]
fn unknown_methods_do_not_grow_the_error_log() {
    let (fx, _script, _txid) = fixture();
    for i in 0..2_000 {
        let r = call(
            &fx.shared,
            i,
            &format!("made.up.method.{i}\nforged log line"),
            json!([]),
        );
        assert_eq!(r["error"]["code"], -32601, "{r}");
    }
    {
        let seen = fx.shared.error_log.lock().unwrap();
        assert_eq!(seen.len(), 1, "{:?}", seen.keys().collect::<Vec<_>>());
        assert!(seen.keys().all(|k| !k.contains("made.up")));
    }
    // A known method keeps its name even when it answers "method not found"
    // (a 1.6 method on a 1.4 connection): only invented names are hidden.
    let r = call(
        &fx.shared,
        1,
        "blockchain.transaction.broadcast_package",
        json!([[], false]),
    );
    assert_eq!(r["error"]["code"], -32601, "{r}");
    let seen = fx.shared.error_log.lock().unwrap();
    assert!(
        seen.contains_key("blockchain.transaction.broadcast_package:-32601"),
        "{:?}",
        seen.keys().collect::<Vec<_>>()
    );
}

/// `/metrics` is `/status` in Prometheus form: top-level, nested and boolean
/// values all come from the same document, and every sample is announced.
#[test]
fn metrics_follow_the_status_document() {
    use std::io::{Read, Write};
    use std::sync::atomic::Ordering;
    let (fx, _script, _txid) = fixture();
    fx.shared.stats.tuning_readers.store(7, Ordering::Relaxed);
    fx.shared.stats.disk_low.store(true, Ordering::Relaxed);
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    el_serve::start_metrics_on(Arc::clone(&fx.shared), listener);
    let get = |path: &str| {
        let mut s = std::net::TcpStream::connect(addr).unwrap();
        // One write: the endpoint answers what its first read returns.
        s.write_all(format!("GET {path} HTTP/1.0\r\n\r\n").as_bytes())
            .unwrap();
        let mut reply = String::new();
        s.read_to_string(&mut reply).unwrap();
        reply.split_once("\r\n\r\n").unwrap().1.to_string()
    };
    let status: Value = serde_json::from_str(&get("/status")).unwrap();
    let metrics = get("/metrics");
    let sample = |name: &str| {
        metrics
            .lines()
            .find_map(|l| l.strip_prefix(&format!("{name} ")))
            .unwrap_or_else(|| panic!("no sample for {name}"))
            .to_string()
    };
    assert_eq!(
        sample("e_lite_indexed_height"),
        status["indexed_height"].to_string()
    );
    assert_eq!(sample("e_lite_tuning_readers"), "7");
    assert_eq!(sample("e_lite_disk_low"), "1");
    assert_eq!(
        sample("e_lite_ready"),
        u8::from(status["ready"].as_bool().unwrap()).to_string()
    );
    assert!(
        metrics.contains("e_lite_state{state=\"READY\"}"),
        "{metrics}"
    );
    // 41 numeric metrics plus the state: each with HELP, TYPE and a number.
    let samples: Vec<&str> = metrics.lines().filter(|l| !l.starts_with('#')).collect();
    assert_eq!(samples.len(), 42, "{metrics}");
    for line in &samples {
        let (name, value) = line.rsplit_once(' ').unwrap();
        value.parse::<u64>().unwrap_or_else(|_| panic!("{line}"));
        let name = name.split('{').next().unwrap();
        assert!(metrics.contains(&format!("# HELP {name} ")), "{name}");
        assert!(
            metrics.contains(&format!("# TYPE {name} gauge"))
                || metrics.contains(&format!("# TYPE {name} counter")),
            "{name}"
        );
    }
}

/// AUD-184: a wallet that disconnects while its `transaction.get` lines wait
/// on a slow download gives its `max_clients` slot back at once, not when
/// the downloads end. A client that only half-closes still gets its answer.
#[test]
fn a_disconnect_frees_the_slot_while_downloads_are_in_flight() {
    use std::io::{BufRead, BufReader, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::atomic::Ordering;

    // A long download gives the assertion room on a loaded CI runner: the
    // slot must come back well before the download ends (5 s < 10 s).
    let delay = Duration::from_secs(10);
    let (shared, txid, dir) = slow_fixture(delay);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    el_serve::start_listener_on(listener, Arc::clone(&shared), None);
    let get = |id: u64| {
        json!({"jsonrpc":"2.0","id":id,"method":"blockchain.transaction.get",
            "params":[txid.to_hex()]})
        .to_string()
            + "\n"
    };
    let freed_within = |limit: Duration| {
        let deadline = std::time::Instant::now() + limit;
        while std::time::Instant::now() < deadline {
            if shared.stats.clients.load(Ordering::SeqCst) == 0 && shared.clients.is_empty() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        false
    };

    // Six lines: four run, the fifth waits for a place (the reader is then
    // not reading), the sixth is still in the socket.
    for lines in [4u64, 6] {
        let mut sock = TcpStream::connect(addr).unwrap();
        for id in 0..lines {
            sock.write_all(get(id).as_bytes()).unwrap();
        }
        sock.flush().unwrap();
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(shared.stats.clients.load(Ordering::SeqCst), 1);
        drop(sock);
        assert!(
            freed_within(Duration::from_secs(5)),
            "{lines} lines: the slot waited for the downloads"
        );
    }

    // Half-close: the request is answered after the client's EOF.
    let mut sock = TcpStream::connect(addr).unwrap();
    sock.set_read_timeout(Some(Duration::from_secs(20)))
        .unwrap();
    sock.write_all(get(7).as_bytes()).unwrap();
    sock.shutdown(std::net::Shutdown::Write).unwrap();
    let mut line = String::new();
    BufReader::new(sock).read_line(&mut line).unwrap();
    let answer: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(answer["id"], 7, "{line}");
    assert!(answer["result"].as_str().unwrap().len() > 100, "{line}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// AUD-186: a verbose `transaction.get` announces the transaction with the
/// block its bytes were fetched for. A reorg during the download repeats the
/// resolution; it never returns the old bytes with the new block.
#[test]
fn a_reorg_during_the_download_is_resolved_again() {
    use std::cell::Cell;
    let (fx, _script, txid) = fixture();
    let old = Hash32::from_hex(&"aa".repeat(32)).unwrap();
    let new = Hash32::from_hex(&"cc".repeat(32)).unwrap();

    // No reorg: one fetch, the indexed block.
    let calls = Cell::new(0);
    let (raw, block, tip) = el_serve::confirmed_tx_with_block(&fx.shared, txid, |height| {
        calls.set(calls.get() + 1);
        Ok(format!("raw@{height}"))
    })
    .unwrap();
    assert_eq!(
        (raw.as_str(), block.hash, tip, calls.get()),
        ("raw@0", old, 0, 1)
    );

    // The block at that height is replaced while the first fetch runs.
    let calls = Cell::new(0);
    let (raw, block, _tip) = el_serve::confirmed_tx_with_block(&fx.shared, txid, |_height| {
        calls.set(calls.get() + 1);
        if calls.get() == 1 {
            let mut batch = Store::batch();
            fx.shared
                .store
                .put_block(
                    &mut batch,
                    &BlockRecord {
                        height: 0,
                        hash: new,
                        header: [0x43; 80],
                        tx_count: 1,
                        txnum_base: 0,
                    },
                )
                .unwrap();
            fx.shared
                .store
                .commit(
                    batch,
                    &IndexedTip {
                        height: 0,
                        block_hash: new,
                        schema_version: el_model::codec::SCHEMA_VERSION,
                        txnum: 1,
                    },
                    &[],
                )
                .unwrap();
            return Ok("bytes of the old chain".to_string());
        }
        Ok("bytes of the new chain".to_string())
    })
    .unwrap();
    assert_eq!(calls.get(), 2, "the resolution was not repeated");
    assert_eq!(block.hash, new);
    assert_eq!(raw, "bytes of the new chain");
}
