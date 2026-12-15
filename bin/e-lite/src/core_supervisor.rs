//! Starting, adopting, supervising and stopping Bitcoin Core.
//!
//! e-lite only controls a Core process it started itself. A Core that was
//! already running is used read-only: e-lite never pauses, prunes or stops a
//! node it does not own.

use crate::config::{Config, CoreManage};
use crate::core_plan;
use el_model::Chain;
use el_rpc::CoreClient;
use serde_json::json;
use std::fs::{self, OpenOptions};
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// Best-effort `ionice -c2 -n<prio> -p <pid>`. ionice may be unavailable or
/// the kernel scheduler may ignore it (NVMe `none`), so failure is a warning.
fn apply_io_priority(pid: u32, priority: Option<u8>) {
    let Some(prio) = priority else {
        return;
    };
    let prio = prio.min(7).to_string();
    match Command::new("ionice")
        .args(["-c", "2", "-n", prio.as_str(), "-p", &pid.to_string()])
        .status()
    {
        Ok(status) if status.success() => {
            eprintln!("[e-lite] Core pid {pid}: ionice best-effort {prio}");
        }
        Ok(status) => {
            eprintln!("[e-lite] WARNING: ionice exited {status} for Core pid {pid}");
        }
        Err(e) => {
            eprintln!("[e-lite] WARNING: cannot run ionice for Core pid {pid}: {e}");
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoreStartOutcome {
    /// `manage = external`: e-lite never starts Core.
    External,
    /// Core is already reachable and was not started by e-lite.
    AlreadyRunning,
    /// e-lite started Core.
    Started,
    /// e-lite adopted a Core child from a previous run (pid file).
    Adopted,
    /// A previous start is still in backoff; try again later.
    Backoff,
}

pub struct CoreSupervisor {
    manage: CoreManage,
    bitcoind: String,
    chain: Chain,
    datadir: PathBuf,
    rpc_port: u16,
    prune_mib: u64,
    extra_args: Vec<String>,
    io_priority: Option<u8>,
    /// Parameters derived from the machine's resources (dbcache/par/...).
    plan_args: Vec<String>,
    /// Why the parameter plan was rejected. Core is then never started: an
    /// empty plan would, for example, put a `network = "private"` node on
    /// clearnet (AUD-136).
    plan_error: Option<String>,
    restart: bool,
    stop_on_exit: bool,
    log_file: PathBuf,
    pid_file: PathBuf,
    child: Option<Child>,
    owned_pid: Option<u32>,
    owned_token: Option<u64>,
    last_start: Option<Instant>,
    backoff: u64,
    last_error: Option<String>,
}

impl CoreSupervisor {
    pub fn new(cfg: &Config, chain: Chain) -> Self {
        let plan = core_plan::plan_core(cfg, chain);
        if let Err(e) = &plan {
            eprintln!("[e-lite] Core parameter plan rejected: {e}");
        }
        CoreSupervisor {
            manage: cfg.core.manage,
            bitcoind: cfg.core.bitcoind.clone(),
            chain,
            datadir: cfg.core_datadir(chain),
            rpc_port: rpc_port_from_url(&cfg.rpc_url(chain), chain.default_rpc_port()),
            prune_mib: cfg.core.prune_mib,
            extra_args: cfg.core.extra_args.clone(),
            io_priority: cfg.core.io_priority,
            plan_args: plan.as_ref().map(|p| p.args.clone()).unwrap_or_default(),
            plan_error: plan.err(),
            restart: cfg.core.restart,
            stop_on_exit: cfg.core.stop_on_exit,
            log_file: cfg.log_file(chain),
            pid_file: cfg.pid_file(chain),
            child: None,
            owned_pid: None,
            owned_token: None,
            last_start: None,
            backoff: 1,
            last_error: None,
        }
    }

    /// True when e-lite owns the running Core and may pause/prune/stop it.
    pub fn can_control(&self) -> bool {
        self.owned_pid.is_some() || self.child.is_some()
    }

    pub fn can_control_core(&self) -> bool {
        self.can_control()
    }

    /// Make sure Core is running when `manage` allows it. Never blocks for the
    /// full startup; callers retry until RPC answers.
    pub fn ensure_started(&mut self, core: &CoreClient) -> Result<CoreStartOutcome, String> {
        if self.manage == CoreManage::External {
            return Ok(CoreStartOutcome::External);
        }

        // Reap a child that exited.
        if self.child.is_some() {
            let (polled, child_pid) = {
                let child = self.child.as_mut().expect("checked above");
                (child.try_wait(), child.id())
            };
            match polled {
                Ok(None) => return Ok(CoreStartOutcome::AlreadyRunning),
                Ok(Some(status)) => {
                    let pid = self.owned_pid.unwrap_or(child_pid);
                    let token = self.owned_token;
                    eprintln!("[e-lite] Core (pid {pid}) exited with {status}");
                    self.child = None;
                    self.owned_pid = None;
                    self.owned_token = None;
                    remove_pid_file_if_matches(&self.pid_file, pid, token);
                }
                Err(e) => {
                    self.last_error = Some(format!("cannot poll Core child: {e}"));
                }
            }
        }

        // Adopt a child left behind by a previous e-lite run.
        if self.owned_pid.is_none() && self.child.is_none() {
            if let Some(entry @ (pid, token)) = read_pid_entry(&self.pid_file) {
                match validate_pid_entry(entry, |p| check_process(p, &self.datadir)) {
                    PidValidation::Adopt { start_token } => {
                        self.owned_pid = Some(pid);
                        self.owned_token = start_token.or(token);
                        eprintln!(
                            "[e-lite] adopted Core pid {pid} from {}",
                            self.pid_file.display()
                        );
                        apply_io_priority(pid, self.io_priority);
                        return Ok(CoreStartOutcome::Adopted);
                    }
                    PidValidation::Keep => {
                        eprintln!(
                            "[e-lite] WARNING: Core pid {pid} in {} matches our datadir but its \
                             identity cannot be verified; leaving the pid file and not starting \
                             another Core",
                            self.pid_file.display()
                        );
                    }
                    PidValidation::Remove => {
                        remove_pid_file_if_matches(&self.pid_file, pid, token);
                    }
                }
            }
        }

        // If Core already answers, use it read-only (auto) or reject (managed
        // when e-lite did not start it).
        if core.blockchain_info().is_ok() {
            if self.manage == CoreManage::Managed && !self.can_control() {
                return Err(
                    "Bitcoin Core is already running but was not started by e-lite; \
                     stop it first or use [core] manage = \"auto\"/\"external\""
                        .to_string(),
                );
            }
            return Ok(CoreStartOutcome::AlreadyRunning);
        }

        // An owned Core that is still alive but whose RPC is not ready must
        // never be replaced with a second bitcoind: Core only allows one
        // process per datadir and the duplicate would just exit with a lock
        // error.
        if self.owned_pid.is_some() && self.child.is_none() {
            let pid = self.owned_pid.unwrap();
            let token = self.owned_token;
            let check = check_process(pid, &self.datadir);
            match owned_process_state(token, check) {
                OwnedProcessState::Alive => {
                    self.note_backoff();
                    eprintln!(
                        "[e-lite] Core pid {pid} is running but its RPC is not ready yet; waiting"
                    );
                    return Ok(CoreStartOutcome::Backoff);
                }
                OwnedProcessState::Unreadable => {
                    self.note_backoff();
                    eprintln!(
                        "[e-lite] WARNING: cannot verify owned Core pid {pid}; waiting instead \
                         of starting another Core"
                    );
                    return Ok(CoreStartOutcome::Backoff);
                }
                OwnedProcessState::NotOurs => {
                    self.owned_pid = None;
                    self.owned_token = None;
                    remove_pid_file_if_matches(&self.pid_file, pid, token);
                }
            }
        }

        if !self.restart && self.last_start.is_some() {
            return Ok(CoreStartOutcome::Backoff);
        }
        if let Some(last) = self.last_start {
            if last.elapsed() < Duration::from_secs(self.backoff) {
                return Ok(CoreStartOutcome::Backoff);
            }
        }

        // Never start a second bitcoind on our datadir, even when the pid file
        // is missing or stale.
        let mut foreign: Vec<u32> = bitcoind_pids_for_datadir(&self.datadir)
            .into_iter()
            .filter(|&pid| Some(pid) != self.owned_pid)
            .collect();
        foreign.sort_unstable();
        if let Some(&pid) = foreign.first() {
            match self.manage {
                CoreManage::Managed => {
                    return Err(format!(
                        "Bitcoin Core pid {pid} is already running on {} and was not started by \
                         e-lite; stop it first or use [core] manage = \"auto\"/\"external\"",
                        self.datadir.display()
                    ));
                }
                CoreManage::Auto => {
                    if core.blockchain_info().is_ok() {
                        return Ok(CoreStartOutcome::AlreadyRunning);
                    }
                    self.note_backoff();
                    eprintln!(
                        "[e-lite] Core pid {pid} is running on {} but was not started by e-lite \
                         and its RPC is not ready yet; waiting",
                        self.datadir.display()
                    );
                    return Ok(CoreStartOutcome::Backoff);
                }
                CoreManage::External => {}
            }
        }

        match self.spawn() {
            Ok(()) => Ok(CoreStartOutcome::Started),
            Err(e) => {
                self.last_error = Some(e.clone());
                self.note_backoff();
                Err(e)
            }
        }
    }

    fn note_backoff(&mut self) {
        self.last_start = Some(Instant::now());
        self.backoff = (self.backoff.saturating_mul(2)).clamp(1, 60);
    }

    fn spawn(&mut self) -> Result<(), String> {
        if let Some(e) = &self.plan_error {
            return Err(format!(
                "Core parameter plan rejected, not starting Core: {e}"
            ));
        }
        fs::create_dir_all(&self.datadir)
            .map_err(|e| format!("cannot create Core datadir {}: {e}", self.datadir.display()))?;
        if let Some(parent) = self.log_file.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("cannot create Core log dir {}: {e}", parent.display()))?;
        }
        let log = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.log_file)
            .map_err(|e| format!("cannot open Core log {}: {e}", self.log_file.display()))?;

        let chain_arg = match self.chain {
            Chain::Mainnet => "main",
            Chain::Testnet4 => "testnet4",
            Chain::Signet => "signet",
            Chain::Regtest => "regtest",
        };

        let mut cmd = Command::new(&self.bitcoind);
        cmd.arg(format!("-datadir={}", self.datadir.display()));
        cmd.arg(format!("-chain={chain_arg}"));
        cmd.arg("-daemon=0");
        cmd.arg("-server=1");
        cmd.arg("-rpcbind=127.0.0.1");
        cmd.arg(format!("-rpcport={}", self.rpc_port));
        cmd.arg("-rpcallowip=127.0.0.1");
        // Derived values first, operator arguments last: an operator override
        // always wins for the knobs e-lite is allowed to suggest.
        for arg in self.plan_args.iter().chain(self.extra_args.iter()) {
            cmd.arg(arg);
        }
        cmd.stdin(Stdio::null());
        cmd.stdout(log.try_clone().map_err(|e| e.to_string())?);
        cmd.stderr(log);

        // The plan already carries an explicit `-prune`; print it once.
        let prune = if self.plan_args.iter().any(|a| a.starts_with("-prune=")) {
            String::new()
        } else {
            format!(" -prune={}", self.prune_mib)
        };
        eprintln!(
            "[e-lite] starting Core: {} -datadir={} -chain={}{prune} {}",
            self.bitcoind,
            self.datadir.display(),
            chain_arg,
            self.plan_args.join(" ")
        );
        let child = cmd
            .spawn()
            .map_err(|e| format!("cannot start {}: {e}", self.bitcoind))?;
        let pid = child.id();
        // Register the child before touching the filesystem. If writing the
        // pid file failed here, an untracked Core would keep validating blocks
        // and e-lite would start a second one on the next attempt.
        let token = process_start_token(pid);
        self.child = Some(child);
        self.owned_pid = Some(pid);
        self.owned_token = token;
        self.last_start = Some(Instant::now());
        self.backoff = 1;
        self.last_error = None;
        apply_io_priority(pid, self.io_priority);
        let conflict = matches!(
            read_pid_entry(&self.pid_file),
            Some((existing_pid, _))
                if existing_pid != pid
                    && process_alive(existing_pid)
                    && !process_is_zombie(existing_pid)
        );
        if conflict {
            eprintln!(
                "[e-lite] WARNING: not overwriting Core pid file {}: it names a different live \
                 process; Core pid {pid} is still tracked and will be stopped on exit",
                self.pid_file.display()
            );
        } else if let Err(e) = write_pid_file_atomic(&self.pid_file, pid, token) {
            eprintln!(
                "[e-lite] WARNING: cannot write Core pid file {}: {e}; Core pid {pid} is still \
                 tracked and will be stopped on exit",
                self.pid_file.display()
            );
        }
        Ok(())
    }

    /// Stop Core only when e-lite owns it and `stop_on_exit` is enabled.
    pub fn stop(&mut self) {
        if self.owned_pid.is_none() && self.child.is_none() {
            return;
        }
        if !self.stop_on_exit {
            eprintln!("[e-lite] leaving Core running (stop_on_exit = false)");
            return;
        }
        let stop_pid = self
            .owned_pid
            .or_else(|| self.child.as_ref().map(|child| child.id()));
        let stop_token = self.owned_token;
        if let Some(mut child) = self.child.take() {
            let pid = child.id();
            let _ = terminate(pid);
            // A larger -dbcache needs time to flush the chainstate. Killing
            // Core after 30 s could lose that flush and force a redo next
            // start, so wait up to two minutes and say so.
            let started = Instant::now();
            let deadline = started + CORE_SHUTDOWN_GRACE;
            let mut warned = false;
            loop {
                match child.try_wait() {
                    Ok(Some(_)) => break,
                    Ok(None) if Instant::now() < deadline => {
                        if !warned && started.elapsed() >= Duration::from_secs(30) {
                            warned = true;
                            eprintln!(
                                "[e-lite] Core is still flushing its caches ({}s); waiting up to                                  {}s before forcing exit",
                                started.elapsed().as_secs(),
                                CORE_SHUTDOWN_GRACE.as_secs()
                            );
                        }
                        std::thread::sleep(Duration::from_millis(200));
                    }
                    _ => {
                        let _ = child.kill();
                        let _ = child.wait();
                        break;
                    }
                }
            }
            eprintln!("[e-lite] Core pid {pid} stopped");
        } else if let Some(pid) = self.owned_pid {
            let _ = terminate(pid);
            let deadline = Instant::now() + CORE_SHUTDOWN_GRACE;
            while Instant::now() < deadline
                && process_alive(pid)
                && process_is_bitcoind(pid)
                && process_matches_datadir(pid, &self.datadir)
            {
                std::thread::sleep(Duration::from_millis(200));
            }
            if process_alive(pid)
                && process_is_bitcoind(pid)
                && process_matches_datadir(pid, &self.datadir)
            {
                let _ = kill(pid);
            }
            eprintln!("[e-lite] Core pid {pid} stopped");
        }
        self.owned_pid = None;
        self.owned_token = None;
        if let Some(pid) = stop_pid {
            remove_pid_file_if_matches(&self.pid_file, pid, stop_token);
        }
        let _ = fs::remove_file(self.pid_file.with_file_name("core-paused-by-e-lite"));
    }

    pub fn status_json(&self) -> serde_json::Value {
        json!({
            "manage": match self.manage {
                CoreManage::External => "external",
                CoreManage::Auto => "auto",
                CoreManage::Managed => "managed",
            },
            "owned": self.can_control(),
            "pid": self.owned_pid,
            "bitcoind": self.bitcoind,
            "datadir": self.datadir.display().to_string(),
            "rpc_port": self.rpc_port,
            "prune_mib": self.prune_mib,
            "log_file": self.log_file.display().to_string(),
            "last_error": self.last_error,
        })
    }
}

impl Drop for CoreSupervisor {
    fn drop(&mut self) {
        self.stop();
    }
}

fn rpc_port_from_url(url: &str, default_port: u16) -> u16 {
    let rest = url.strip_prefix("http://").unwrap_or(url);
    let rest = rest.trim_end_matches('/');
    if rest.starts_with('[') {
        if let Some(tail) = rest.split_once(']').map(|(_, t)| t) {
            if let Some(port) = tail.strip_prefix(':') {
                return port.parse().unwrap_or(default_port);
            }
        }
        return default_port;
    }
    rest.rsplit_once(':')
        .and_then(|(_, port)| port.parse().ok())
        .unwrap_or(default_port)
}

/// Grace period for a clean Core shutdown. Sized for a multi-GiB UTXO cache.
const CORE_SHUTDOWN_GRACE: Duration = Duration::from_secs(120);

/// Read `pid` or `pid starttime` from the pid file.
fn read_pid_entry(path: &Path) -> Option<(u32, Option<u64>)> {
    let text = fs::read_to_string(path).ok()?;
    let mut parts = text.split_whitespace();
    let pid: u32 = parts.next()?.parse().ok()?;
    if pid == 0 {
        return None;
    }
    let token = match parts.next() {
        Some(raw) => Some(raw.parse::<u64>().ok().filter(|&value| value != 0)?),
        None => None,
    };
    Some((pid, token))
}

/// Remove the pid file only when it still names this exact pid (and token,
/// when the file records one).
fn remove_pid_file_if_matches(path: &Path, pid: u32, token: Option<u64>) -> bool {
    let Some((entry_pid, entry_token)) = read_pid_entry(path) else {
        return false;
    };
    if entry_pid != pid {
        return false;
    }
    if let Some(entry_token) = entry_token {
        if token != Some(entry_token) {
            return false;
        }
    }
    match fs::remove_file(path) {
        Ok(()) => true,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => {
            eprintln!(
                "[e-lite] WARNING: cannot remove Core pid file {}: {e}",
                path.display()
            );
            false
        }
    }
}

fn write_pid_file_atomic(path: &Path, pid: u32, token: Option<u64>) -> std::io::Result<()> {
    let mut tmp = path.as_os_str().to_os_string();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    let content = match token {
        Some(token) => format!("{pid} {token}"),
        None => format!("{pid}"),
    };
    if let Err(e) = fs::write(&tmp, content) {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    if let Err(e) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

/// Linux process start time (field 22 of `/proc/<pid>/stat`, in clock ticks).
/// Guards against PID reuse across restarts. `None` means unreadable/invalid,
/// never token 0.
fn process_start_token(pid: u32) -> Option<u64> {
    let raw = fs::read_to_string(Path::new("/proc").join(pid.to_string()).join("stat")).ok()?;
    // The command name is parenthesised and may contain spaces; split after it.
    let rest = raw.rsplit_once(')').map(|(_, r)| r)?;
    rest.split_whitespace()
        .nth(19)?
        .parse::<u64>()
        .ok()
        .filter(|&value| value != 0)
}

fn process_alive(pid: u32) -> bool {
    Path::new("/proc").join(pid.to_string()).exists()
}

fn process_is_zombie(pid: u32) -> bool {
    let stat = Path::new("/proc").join(pid.to_string()).join("stat");
    let Ok(raw) = fs::read_to_string(stat) else {
        return false;
    };
    let Some((_, rest)) = raw.rsplit_once(')') else {
        return false;
    };
    rest.split_whitespace().next() == Some("Z")
}

fn process_comm_is_bitcoind(pid: u32) -> std::io::Result<bool> {
    let comm = Path::new("/proc").join(pid.to_string()).join("comm");
    Ok(fs::read_to_string(comm)?.trim().starts_with("bitcoind"))
}

fn process_is_bitcoind(pid: u32) -> bool {
    process_comm_is_bitcoind(pid).unwrap_or(false)
}

fn normalize_path(path: &Path) -> PathBuf {
    path.components()
        .filter(|component| !matches!(component, Component::CurDir))
        .collect()
}

fn path_matches_datadir(candidate: &Path, datadir: &Path) -> bool {
    if candidate == datadir {
        return true;
    }
    match (fs::canonicalize(candidate), fs::canonicalize(datadir)) {
        (Ok(candidate), Ok(datadir)) => candidate == datadir,
        _ => normalize_path(candidate) == normalize_path(datadir),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DatadirMatch {
    Yes,
    No,
    Unreadable,
}

fn process_datadir_match(pid: u32, datadir: &Path) -> DatadirMatch {
    let cmdline = Path::new("/proc").join(pid.to_string()).join("cmdline");
    let Ok(raw) = fs::read(cmdline) else {
        return DatadirMatch::Unreadable;
    };
    let args: Vec<&[u8]> = raw
        .split(|b| *b == 0)
        .filter(|arg| !arg.is_empty())
        .collect();
    let mut i = 0;
    while i < args.len() {
        let arg = String::from_utf8_lossy(args[i]);
        if let Some(value) = arg.strip_prefix("-datadir=") {
            if path_matches_datadir(Path::new(value), datadir) {
                return DatadirMatch::Yes;
            }
        } else if arg == "-datadir" {
            if let Some(next) = args.get(i + 1) {
                let value = String::from_utf8_lossy(next);
                if path_matches_datadir(Path::new(value.as_ref()), datadir) {
                    return DatadirMatch::Yes;
                }
                i += 1;
            }
        }
        i += 1;
    }
    DatadirMatch::No
}

fn process_matches_datadir(pid: u32, datadir: &Path) -> bool {
    process_datadir_match(pid, datadir) == DatadirMatch::Yes
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PidCheck {
    Gone,
    Unreadable,
    NotBitcoind,
    OtherDatadir,
    Bitcoind { start_token: Option<u64> },
    BitcoindDatadirUnreadable,
}

fn check_process(pid: u32, datadir: &Path) -> PidCheck {
    if !process_alive(pid) || process_is_zombie(pid) {
        return PidCheck::Gone;
    }
    match process_comm_is_bitcoind(pid) {
        Ok(true) => {}
        Ok(false) => return PidCheck::NotBitcoind,
        Err(_) => return PidCheck::Unreadable,
    }
    match process_datadir_match(pid, datadir) {
        DatadirMatch::Yes => PidCheck::Bitcoind {
            start_token: process_start_token(pid),
        },
        DatadirMatch::No => PidCheck::OtherDatadir,
        DatadirMatch::Unreadable => {
            eprintln!(
                "[e-lite] WARNING: cannot read cmdline of bitcoind pid {pid}; not assuming it is \
                 absent"
            );
            PidCheck::BitcoindDatadirUnreadable
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PidValidation {
    Adopt { start_token: Option<u64> },
    Keep,
    Remove,
}

fn validate_pid_entry(
    entry: (u32, Option<u64>),
    checks: impl Fn(u32) -> PidCheck,
) -> PidValidation {
    let (pid, token) = entry;
    match checks(pid) {
        PidCheck::Gone | PidCheck::NotBitcoind | PidCheck::OtherDatadir => PidValidation::Remove,
        PidCheck::Unreadable | PidCheck::BitcoindDatadirUnreadable => PidValidation::Keep,
        PidCheck::Bitcoind { start_token } => match token {
            None => PidValidation::Adopt { start_token },
            Some(expected) if start_token == Some(expected) => PidValidation::Adopt { start_token },
            Some(_) => PidValidation::Keep,
        },
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OwnedProcessState {
    Alive,
    NotOurs,
    Unreadable,
}

fn owned_process_state(owned_token: Option<u64>, check: PidCheck) -> OwnedProcessState {
    match check {
        PidCheck::Bitcoind { start_token } => match (owned_token, start_token) {
            (Some(expected), Some(actual)) if expected == actual => OwnedProcessState::Alive,
            (Some(_), Some(_)) => OwnedProcessState::NotOurs,
            (None, _) => OwnedProcessState::Alive,
            (Some(_), None) => OwnedProcessState::Unreadable,
        },
        PidCheck::Unreadable | PidCheck::BitcoindDatadirUnreadable => OwnedProcessState::Unreadable,
        PidCheck::Gone | PidCheck::NotBitcoind | PidCheck::OtherDatadir => {
            OwnedProcessState::NotOurs
        }
    }
}

fn select_bitcoind_pids_for_datadir(
    own_pid: u32,
    candidates: impl IntoIterator<Item = u32>,
    check: impl Fn(u32) -> PidCheck,
) -> Vec<u32> {
    let mut pids: Vec<u32> = candidates
        .into_iter()
        .filter(|&pid| pid != own_pid)
        .filter(|&pid| {
            matches!(
                check(pid),
                PidCheck::Bitcoind { .. } | PidCheck::BitcoindDatadirUnreadable
            )
        })
        .collect();
    pids.sort_unstable();
    pids.dedup();
    pids
}

/// All live bitcoind processes whose command line uses `datadir`. Permission
/// errors on a bitcoind candidate are fail-closed: it is included so no
/// second Core is started on the same datadir.
fn bitcoind_pids_for_datadir(datadir: &Path) -> Vec<u32> {
    let entries = match fs::read_dir("/proc") {
        Ok(entries) => entries,
        Err(e) => {
            eprintln!("[e-lite] WARNING: cannot scan /proc for Bitcoin Core processes: {e}");
            return Vec::new();
        }
    };
    let candidates =
        entries.filter_map(|entry| entry.ok()?.file_name().to_str()?.parse::<u32>().ok());
    select_bitcoind_pids_for_datadir(std::process::id(), candidates, |pid| {
        check_process(pid, datadir)
    })
}

#[cfg(unix)]
fn terminate(pid: u32) -> std::io::Result<()> {
    unsafe {
        if libc::kill(pid as libc::pid_t, libc::SIGTERM) == 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    }
}

#[cfg(unix)]
fn kill(pid: u32) -> std::io::Result<()> {
    unsafe {
        if libc::kill(pid as libc::pid_t, libc::SIGKILL) == 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    }
}

#[cfg(not(unix))]
fn terminate(_pid: u32) -> std::io::Result<()> {
    Ok(())
}

#[cfg(not(unix))]
fn kill(_pid: u32) -> std::io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn external_never_starts() {
        let mut cfg = Config::default();
        cfg.core.manage = CoreManage::External;
        let mut sup = CoreSupervisor::new(&cfg, Chain::Regtest);
        // A CoreClient is required by the signature; construction does not connect.
        let core = CoreClient::connect(&el_rpc::CoreConfig {
            rpc_url: "http://127.0.0.1:1".to_string(),
            cookie_file: None,
            core_datadir: Some(std::env::temp_dir()),
            rpc_user: Some("user".to_string()),
            rpc_password: Some("pass".to_string()),
            chain: Chain::Regtest,
            timeout: Duration::from_millis(50),
        })
        .unwrap();
        assert_eq!(
            sup.ensure_started(&core).unwrap(),
            CoreStartOutcome::External
        );
        assert!(!sup.can_control());
    }

    #[test]
    fn pid_helpers_are_safe() {
        assert!(process_alive(std::process::id()));
        assert!(!process_alive(0));
        // The test process is not bitcoind.
        assert!(!process_is_bitcoind(std::process::id()));
    }

    fn test_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "e-lite-core-supervisor-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn read_pid_entry_rejects_invalid_tokens() {
        let dir = test_dir("read-entry");
        let path = dir.join("core-child.pid");
        fs::write(&path, "42 99\n").unwrap();
        assert_eq!(read_pid_entry(&path), Some((42, Some(99))));
        fs::write(&path, "42\n").unwrap();
        assert_eq!(read_pid_entry(&path), Some((42, None)));
        for bad in ["0 5", "42 0", "42 nope", "nope 5"] {
            fs::write(&path, bad).unwrap();
            assert_eq!(read_pid_entry(&path), None, "{bad}");
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn remove_pid_file_if_matches_checks_pid_and_token() {
        let dir = test_dir("remove-pid");
        let path = dir.join("core-child.pid");
        fs::write(&path, "123 456").unwrap();
        assert!(!remove_pid_file_if_matches(&path, 124, Some(456)));
        assert!(path.exists(), "different pid must not remove");
        assert!(!remove_pid_file_if_matches(&path, 123, Some(457)));
        assert!(path.exists(), "different token must not remove");
        assert!(!remove_pid_file_if_matches(&path, 123, None));
        assert!(path.exists(), "file token must not match an unknown token");
        assert!(remove_pid_file_if_matches(&path, 123, Some(456)));
        assert!(!path.exists());

        // A legacy pid file without a token still matches by pid.
        fs::write(&path, "321").unwrap();
        assert!(remove_pid_file_if_matches(&path, 321, Some(456)));
        assert!(!path.exists());

        fs::write(&path, "321").unwrap();
        assert!(remove_pid_file_if_matches(&path, 321, None));
        assert!(!path.exists());

        assert!(!remove_pid_file_if_matches(&path, 321, None));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn dead_child_pid_mismatch_keeps_other_pid_file() {
        let dir = test_dir("dead-child");
        let path = dir.join("core-child.pid");
        fs::write(&path, "999 5").unwrap();
        // Reaping a child with pid 123 must not delete a pid file for pid 999.
        assert!(!remove_pid_file_if_matches(&path, 123, Some(5)));
        assert_eq!(read_pid_entry(&path), Some((999, Some(5))));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_pid_file_atomic_replaces_and_leaves_no_tmp() {
        let dir = test_dir("atomic-pid");
        let path = dir.join("core-child.pid");
        write_pid_file_atomic(&path, 42, Some(99)).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "42 99");
        write_pid_file_atomic(&path, 42, None).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "42");
        let tmp = PathBuf::from(format!("{}.tmp", path.display()));
        assert!(!tmp.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn validate_pid_entry_uses_process_checks() {
        let entry = (42, Some(7));
        assert_eq!(
            validate_pid_entry(entry, |_| PidCheck::Gone),
            PidValidation::Remove
        );
        assert_eq!(
            validate_pid_entry(entry, |_| PidCheck::NotBitcoind),
            PidValidation::Remove
        );
        assert_eq!(
            validate_pid_entry(entry, |_| PidCheck::OtherDatadir),
            PidValidation::Remove
        );
        assert_eq!(
            validate_pid_entry(entry, |_| PidCheck::Unreadable),
            PidValidation::Keep
        );
        assert_eq!(
            validate_pid_entry(entry, |_| PidCheck::BitcoindDatadirUnreadable),
            PidValidation::Keep
        );
        assert_eq!(
            validate_pid_entry(entry, |pid| {
                assert_eq!(pid, 42);
                PidCheck::Bitcoind {
                    start_token: Some(7),
                }
            }),
            PidValidation::Adopt {
                start_token: Some(7)
            }
        );
        assert_eq!(
            validate_pid_entry((42, None), |_| PidCheck::Bitcoind {
                start_token: Some(7)
            }),
            PidValidation::Adopt {
                start_token: Some(7)
            }
        );
        assert_eq!(
            validate_pid_entry(entry, |_| PidCheck::Bitcoind {
                start_token: Some(8)
            }),
            PidValidation::Keep
        );
        assert_eq!(
            validate_pid_entry(entry, |_| PidCheck::Bitcoind { start_token: None }),
            PidValidation::Keep
        );
        assert_eq!(
            validate_pid_entry((42, None), |_| PidCheck::Bitcoind { start_token: None }),
            PidValidation::Adopt { start_token: None }
        );
    }

    #[test]
    fn owned_process_state_handles_reuse_and_unreadable() {
        let alive = PidCheck::Bitcoind {
            start_token: Some(7),
        };
        assert_eq!(
            owned_process_state(Some(7), alive),
            OwnedProcessState::Alive
        );
        assert_eq!(owned_process_state(None, alive), OwnedProcessState::Alive);
        assert_eq!(
            owned_process_state(Some(8), alive),
            OwnedProcessState::NotOurs
        );
        assert_eq!(
            owned_process_state(
                Some(7),
                PidCheck::Bitcoind {
                    start_token: Some(8)
                }
            ),
            OwnedProcessState::NotOurs
        );
        assert_eq!(
            owned_process_state(Some(7), PidCheck::Bitcoind { start_token: None }),
            OwnedProcessState::Unreadable
        );
        assert_eq!(
            owned_process_state(Some(7), PidCheck::Unreadable),
            OwnedProcessState::Unreadable
        );
        assert_eq!(
            owned_process_state(Some(7), PidCheck::BitcoindDatadirUnreadable),
            OwnedProcessState::Unreadable
        );
        assert_eq!(
            owned_process_state(Some(7), PidCheck::Gone),
            OwnedProcessState::NotOurs
        );
        assert_eq!(
            owned_process_state(Some(7), PidCheck::OtherDatadir),
            OwnedProcessState::NotOurs
        );
        assert_eq!(
            owned_process_state(Some(7), PidCheck::NotBitcoind),
            OwnedProcessState::NotOurs
        );
    }

    #[test]
    fn bitcoind_pids_for_datadir_filters_fake_processes() {
        let dir = test_dir("scan-proc");
        let datadir = dir.join("bitcoin");
        fs::create_dir_all(&datadir).unwrap();
        let found = select_bitcoind_pids_for_datadir(3, [1, 2, 3, 4, 5, 6, 1], |pid| match pid {
            1 => PidCheck::Bitcoind {
                start_token: Some(10),
            },
            2 => PidCheck::OtherDatadir,
            3 => PidCheck::Bitcoind {
                start_token: Some(10),
            },
            4 => PidCheck::BitcoindDatadirUnreadable,
            5 => PidCheck::NotBitcoind,
            _ => PidCheck::Gone,
        });
        assert_eq!(found, vec![1, 4]);
        // The real /proc scan must never return our own pid.
        let real = bitcoind_pids_for_datadir(&datadir);
        assert!(!real.contains(&std::process::id()));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn datadir_path_matching_canonicalizes() {
        let dir = test_dir("datadir-path");
        let datadir = dir.join("bitcoin");
        fs::create_dir_all(&datadir).unwrap();
        let with_slash = format!("{}/", datadir.display());
        assert!(path_matches_datadir(Path::new(&with_slash), &datadir));
        assert!(path_matches_datadir(
            &dir.join(".").join("bitcoin"),
            &datadir
        ));
        assert!(!path_matches_datadir(&dir.join("other"), &datadir));
        let _ = fs::remove_dir_all(&dir);
    }
}
