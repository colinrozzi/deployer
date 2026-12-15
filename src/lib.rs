//! `deployer` — ships a merge to main onto a host's children (README.md;
//! host's docs/0354-deployer.md; experiment 0354).
//!
//! One of root's children. For each child it follows (`follow CHILD REPO
//! ASSET [STORE]` in its initial_state, written by the host from reviewed
//! config), it reads `<github>/<REPO>/releases/download/<STORE>/latest` each
//! `poll_s` (STORE is the repo's standing release, `main-builds` by default):
//! lines of `<commit> <ASSET> <sha256>`, which the repo's publish workflow
//! moves forward on every green main. A build it hasn't run is downloaded
//! (`<stem>-<commit>.wasm`), checked against its sha256, and kept in
//! `<dir>/packages/<sha256>.wasm`; then it asks root, over root's way in with
//! its own key, to `deploy CHILD SHA256`. Root hashes the file itself and
//! starts the child from the host's manifest on those bytes: only the bytes
//! come from here, never a grant.
//!
//! - **One deploy at a time**, across all children; a newer build for a child
//!   replaces one still queued (coalescing).
//! - **Watched for `settle_s`**: if the child's start fails, or it dies or is
//!   stopped within that time, it rolls back: `deploy CHILD <last good>`, or
//!   `deploy CHILD manifest` (the host's pin) when there's none. The failed
//!   build is never deployed again; the next merge fixes forward. A rollback
//!   that fails **holds** the child: nothing more is deployed to it until a
//!   person acts (the host restarts the deployer, or edits its state).
//!   Settled, the build is the child's last good. A death later isn't seen:
//!   this doesn't catch a loop that never dies (0350's wipe loop).
//! - **No downgrades** (lux): a build a child has moved off is never taken from
//!   `latest` again: one replaced by a newer good one, one that failed, the one
//!   it ran when the deployer started, and every one `latest` named before it
//!   named another, deployed or not. So `latest` can only take a child forward.
//!   The way back is its own rollback.
//! - **A child a person stopped** (root answers `err NAME is stopped`) is left
//!   alone for ten minutes at a time, its build neither failed nor moved off.
//! - **After root restarts** (root's autostart starts each child on its
//!   manifest's package), it deploys each child's last good again.
//!
//! Its reasons go into root's log, as the WHY on each `deploy`, and into its own.

#![no_std]
extern crate alloc;

use alloc::boxed::Box;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::cell::UnsafeCell;
use packr_guest::{export, import, pack_types, Value, ValueType};
use sha2::{Digest, Sha256};

packr_guest::setup_guest!();

// The records and variants below mirror theater:simple's pact files exactly
// (field names and order), so the interface subset hashes match the host.
pack_types! {
    record http-header {
        name: string,
        value: string,
    }

    record http-request {
        method: string,
        url: string,
        headers: list<http-header>,
        body: option<list<u8>>,
    }

    record http-response {
        status: u16,
        headers: list<http-header>,
        body: option<list<u8>>,
    }

    record dir-entry {
        name: string,
        is-dir: bool,
    }

    variant filesystem-error {
        not-found(string),
        permission-denied(string),
        already-exists(string),
        not-a-directory(string),
        is-a-directory(string),
        invalid-path(string),
        io-error(string),
    }

    imports {
        theater:simple/self {
            log: func(msg: string),
        }
        theater:simple/http-client {
            request: func(req: http-request) -> result<http-response, string>,
        }
        theater:simple/tcp {
            connect: func(address: string) -> result<string, string>,
            upgrade-to-tls-client: func(connection-id: string, server-name: string) -> result<_, string>,
            peer-cert-sha256: func(connection-id: string) -> result<string, string>,
            send: func(connection-id: string, data: list<u8>) -> result<u64, string>,
            receive: func(connection-id: string, max-bytes: u32) -> result<list<u8>, string>,
            set-read-timeout: func(timeout-ms: u64) -> result<_, string>,
            close: func(connection-id: string) -> result<_, string>,
        }
        theater:simple/keys {
            key-new: func(name: string) -> result<string, string>,
            public: func(name: string) -> result<string, string>,
            sign: func(name: string, data: list<u8>) -> result<string, string>,
        }
        theater:simple/filesystem {
            read-file: func(path: string) -> result<list<u8>, filesystem-error>,
            exists: func(path: string) -> result<bool, filesystem-error>,
            list-dir: func(path: string) -> result<list<dir-entry>, filesystem-error>,
            write-file: func(path: string, content: list<u8>) -> result<_, filesystem-error>,
            delete-file: func(path: string) -> result<_, filesystem-error>,
            create-dir: func(path: string) -> result<_, filesystem-error>,
            write-file-durable: func(path: string, content: list<u8>) -> result<_, filesystem-error>,
        }
        theater:simple/timer {
            set-interval: func(name: string, interval-ms: u64) -> result<string, string>,
            now: func() -> u64,
        }
    }
    exports {
        theater:simple/actor.init: func(config: value) -> result<_, string>,
        theater:simple/timer.handle-tick: func(name: string) -> result<_, string>,
    }
}

#[import(module = "theater:simple/self", name = "log")]
fn host_log(msg: String);

#[import(module = "theater:simple/http-client", name = "request")]
fn http_request(req: Value) -> Value;

#[import(module = "theater:simple/tcp", name = "connect")]
fn tcp_connect(address: String) -> Value;

#[import(module = "theater:simple/tcp", name = "upgrade-to-tls-client")]
fn tcp_upgrade_to_tls_client(connection_id: String, server_name: String) -> Value;

#[import(module = "theater:simple/tcp", name = "peer-cert-sha256")]
fn tcp_peer_cert_sha256(connection_id: String) -> Value;

#[import(module = "theater:simple/tcp", name = "send")]
fn tcp_send(connection_id: String, data: Vec<u8>) -> Value;

#[import(module = "theater:simple/tcp", name = "receive")]
fn tcp_receive(connection_id: String, max_bytes: u32) -> Value;

#[import(module = "theater:simple/tcp", name = "set-read-timeout")]
fn tcp_set_read_timeout(timeout_ms: u64) -> Value;

#[import(module = "theater:simple/tcp", name = "close")]
fn tcp_close(connection_id: String) -> Value;

#[import(module = "theater:simple/keys", name = "key-new")]
fn key_new(name: String) -> Value;

#[import(module = "theater:simple/keys", name = "public")]
fn key_public(name: String) -> Value;

#[import(module = "theater:simple/keys", name = "sign")]
fn key_sign(name: String, data: Vec<u8>) -> Value;

#[import(module = "theater:simple/filesystem", name = "read-file")]
fn fs_read_file(path: String) -> Value;

#[import(module = "theater:simple/filesystem", name = "exists")]
fn fs_exists(path: String) -> Value;

#[import(module = "theater:simple/filesystem", name = "list-dir")]
fn fs_list_dir(path: String) -> Value;

#[import(module = "theater:simple/filesystem", name = "write-file")]
fn fs_write_file(path: String, content: Vec<u8>) -> Value;

#[import(module = "theater:simple/filesystem", name = "delete-file")]
fn fs_delete_file(path: String) -> Value;

#[import(module = "theater:simple/filesystem", name = "create-dir")]
fn fs_create_dir(path: String) -> Value;

#[import(module = "theater:simple/filesystem", name = "write-file-durable")]
fn fs_write_file_durable(path: String, content: Vec<u8>) -> Value;

#[import(module = "theater:simple/timer", name = "set-interval")]
fn timer_set_interval(name: String, interval_ms: u64) -> Value;

#[import(module = "theater:simple/timer", name = "now")]
fn timer_now() -> u64;

// ── settings ─────────────────────────────────────────────────────────────────

struct Follow {
    child: String,
    repo: String,
    asset: String,
    /// The repo's standing release of main builds: `main-builds`, unless the
    /// repo had to take another name (field-view: main-builds-2).
    store: String,
}

/// From the manifest's `initial_state`: `key=value` lines and `follow` lines.
struct Settings {
    /// Root's way in, as an address to connect to (TLS, upgraded after connect).
    root: String,
    /// The name root's certificate is verified for (SNI and the CA check).
    root_name: String,
    /// The host's name, as root signs challenges for it.
    host: String,
    /// Its key in the key handler, and its name in root's allowlist.
    key: String,
    name: String,
    /// Its directory: packages/ (which root reads), state, root-key.pub.
    dir: String,
    /// Where the repos' releases are: https://github.com, or a test's server.
    github: String,
    poll_ms: u64,
    settle_ms: u64,
    tick_ms: u64,
    follows: Vec<Follow>,
}

/// Each timer tick: watch a deploy, poll when due, start the next deploy
/// (`tick_s` overrides it, for tests).
const TICK_MS: u64 = 10_000;
/// A `latest` is a few lines; a package is about 2 MiB today (root takes up to 16).
const MAX_LATEST: usize = 4096;
const MAX_PACKAGE: usize = 16 * 1024 * 1024;
/// A read from root's way in that takes longer than this fails the command.
const ROOT_TIMEOUT_MS: u64 = 30_000;
const CONTEXT: &str = "root-auth-v1";
const RETRY_MS: u64 = 60_000;

// ── state ────────────────────────────────────────────────────────────────────

#[derive(Default)]
struct ChildState {
    /// Its last good build: settled for settle_s after a deploy.
    good: Option<String>,
    /// Builds it has moved off (replaced by a newer good one, or failed): never
    /// taken from `latest` again.
    off: Vec<String>,
    /// A rollback failed: nothing more is deployed to it until a person acts.
    held: bool,
    /// What root last said it runs (a sha256), or None for its manifest's package.
    runs: Option<String>,
    /// The sha `latest` last named for it. When `latest` names another, this one
    /// is moved off, deployed or not, so neither a build coalescing skipped nor
    /// one from before it started can come back through `latest` (lux).
    latest: Option<String>,
    /// Root answered that a person stopped it: no deploys to it until then.
    paused_until: u64,
}

struct Job {
    child: String,
    sha: String,
    why: String,
}

struct Watch {
    child: String,
    sha: String,
    id: String,
    since: u64,
    /// The build it replaced, moved off once this one settles.
    prev: Option<String>,
}

struct Deployer {
    s: Settings,
    /// By child, in the order of `follows`.
    children: Vec<(String, ChildState)>,
    queue: Vec<Job>,
    watch: Option<Watch>,
    next_poll: u64,
    /// Root's view not read yet since this start (root may still be starting us).
    restore: bool,
    /// When to try root again after it refused or wasn't there: once a minute, so
    /// a key not yet on the allowlist stays under root's 5 failed auths a minute
    /// from one address (which would lock that address out, root's own client too).
    retry_at: u64,
}

/// The actor's state. A module is single-threaded and an export runs to the
/// end before the next one starts, so a plain `UnsafeCell` behind a static is
/// sound (as root's).
struct Cell(UnsafeCell<Option<Deployer>>);
unsafe impl Sync for Cell {}
static STATE: Cell = Cell(UnsafeCell::new(None));

fn d() -> &'static mut Deployer {
    unsafe { (*STATE.0.get()).as_mut().expect("deployer: state read before init") }
}

fn log(msg: String) {
    host_log(msg);
}

impl Deployer {
    fn child(&mut self, name: &str) -> &mut ChildState {
        let i = self.children.iter().position(|(n, _)| n == name).expect("a followed child");
        &mut self.children[i].1
    }
    fn follow(&self, child: &str) -> &Follow {
        self.s.follows.iter().find(|f| f.child == child).expect("a followed child")
    }
}

// ── values ───────────────────────────────────────────────────────────────────

fn ok_unit() -> Value {
    let unit = Value::Tuple(Vec::new());
    Value::Result { ok_type: unit.infer_type(), err_type: ValueType::String, value: Ok(Box::new(unit)) }
}

fn err_value(msg: String) -> Value {
    Value::Result {
        ok_type: Value::Tuple(Vec::new()).infer_type(),
        err_type: ValueType::String,
        value: Err(Box::new(Value::String(msg))),
    }
}

/// An imported `result<T, E>`: its ok value, or its error as text.
fn res(v: Value) -> Result<Value, String> {
    match v {
        Value::Result { value: Ok(inner), .. } => Ok(*inner),
        Value::Result { value: Err(inner), .. } => Err(describe(&inner)),
        Value::Variant { tag: 0, payload, .. } => Ok(payload.into_iter().next().unwrap_or(Value::Tuple(Vec::new()))),
        Value::Variant { payload, .. } => Err(payload.first().map(describe).unwrap_or_default()),
        other => Err(format!("unexpected answer {}", describe(&other))),
    }
}

fn describe(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Variant { case_name, payload, .. } => match payload.first() {
            Some(p) => format!("{}: {}", case_name, describe(p)),
            None => case_name.clone(),
        },
        _ => String::from("?"),
    }
}

fn bytes(v: &Value) -> Vec<u8> {
    match v {
        Value::List { items, .. } => items.iter().filter_map(|i| if let Value::U8(b) = i { Some(*b) } else { None }).collect(),
        Value::Option { value: Some(inner), .. } => bytes(inner),
        _ => Vec::new(),
    }
}

fn field<'a>(v: &'a Value, name: &str) -> Option<&'a Value> {
    match v {
        Value::Record { fields, .. } => fields.iter().find(|(k, _)| k == name).map(|(_, v)| v),
        _ => None,
    }
}

fn one_line(s: &str) -> String {
    s.trim().chars().map(|c| if c == '\n' || c == '\r' { ' ' } else { c }).collect()
}

fn hex(b: &[u8]) -> String {
    const D: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(b.len() * 2);
    for x in b {
        s.push(D[(x >> 4) as usize] as char);
        s.push(D[(x & 15) as usize] as char);
    }
    s
}

fn is_hex(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn short(sha: &str) -> &str {
    &sha[..sha.len().min(12)]
}

/// A child's or key's name, as root takes it: [a-z0-9-]{1,32}.
fn valid_name(name: &str) -> bool {
    (1..=32).contains(&name.len()) && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// `owner/repo`, of the characters GitHub allows.
fn valid_repo(repo: &str) -> bool {
    let ok = |p: &str| !p.is_empty() && p != "." && p != ".." && p.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b));
    matches!(repo.split_once('/'), Some((o, r)) if ok(o) && ok(r))
}

/// A release's tag, as a plain path segment.
fn valid_store(store: &str) -> bool {
    (1..=64).contains(&store.len()) && !store.starts_with('.') && store.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}

/// `name.wasm`, a plain file name.
fn valid_asset(asset: &str) -> bool {
    asset.len() <= 128
        && asset.strip_suffix(".wasm").is_some_and(|s| !s.is_empty())
        && asset.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        && !asset.starts_with('.')
}

// ── files ────────────────────────────────────────────────────────────────────

/// The filesystem handler takes paths relative to its root (/).
fn rel(path: &str) -> String {
    String::from(path.trim_start_matches('/'))
}

fn read(path: &str) -> Result<Vec<u8>, String> {
    res(fs_read_file(rel(path))).map(|v| bytes(&v))
}

fn exists(path: &str) -> bool {
    matches!(res(fs_exists(rel(path))), Ok(Value::Bool(true)))
}

fn packages(s: &Settings) -> String {
    format!("{}/packages", s.dir)
}

// ── init ─────────────────────────────────────────────────────────────────────

#[export(name = "theater:simple/actor.init")]
fn init(config: Value) -> Value {
    match start_up(config) {
        Ok(()) => ok_unit(),
        Err(e) => {
            host_log(format!("deployer: not starting: {}", e));
            err_value(format!("deployer: {}", e))
        }
    }
}

fn start_up(config: Value) -> Result<(), String> {
    let mut s = Settings {
        root: String::new(),
        root_name: String::new(),
        host: String::new(),
        key: String::new(),
        name: String::from("deployer"),
        dir: String::new(),
        github: String::from("https://github.com"),
        poll_ms: 60_000,
        settle_ms: 300_000,
        tick_ms: TICK_MS,
        follows: Vec::new(),
    };
    let Value::String(text) = &config else { return Err(String::from("initial_state must be text")) };
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
        if let Some(rest) = line.strip_prefix("follow ") {
            let w: Vec<&str> = rest.split_whitespace().collect();
            let (child, repo, asset, store) = match w.as_slice() {
                [c, r, a] => (*c, *r, *a, "main-builds"),
                [c, r, a, st] => (*c, *r, *a, *st),
                _ => return Err(format!("follow takes CHILD REPO ASSET [STORE]: {:?}", line)),
            };
            if !valid_name(child) || !valid_repo(repo) || !valid_asset(asset) || !valid_store(store) {
                return Err(format!("follow {:?}: a child [a-z0-9-]{{1,32}}, owner/repo, name.wasm, a release tag", rest));
            }
            if s.follows.iter().any(|f| f.child == *child) {
                return Err(format!("{} is followed twice", child));
            }
            s.follows.push(Follow { child: child.to_string(), repo: repo.to_string(), asset: asset.to_string(), store: store.to_string() });
            continue;
        }
        let Some((k, v)) = line.split_once('=') else { return Err(format!("not key=value: {:?}", line)) };
        let v = v.trim().to_string();
        let ms = |v: &str| v.parse::<u64>().map(|n| n * 1000).map_err(|_| format!("{} isn't a number of seconds", k));
        match k.trim() {
            "root" => s.root = v,
            "root_name" => s.root_name = v,
            "host" => s.host = v,
            "key" => s.key = v,
            "as" => s.name = v,
            "dir" => s.dir = v.trim_end_matches('/').to_string(),
            "github" => s.github = v.trim_end_matches('/').to_string(),
            "poll_s" => s.poll_ms = ms(&v)?,
            "settle_s" => s.settle_ms = ms(&v)?,
            "tick_s" => s.tick_ms = ms(&v)?.max(1000),
            other => return Err(format!("unknown setting {:?}", other)),
        }
    }
    for (k, v) in [("root", &s.root), ("root_name", &s.root_name), ("host", &s.host), ("key", &s.key), ("dir", &s.dir)] {
        if v.is_empty() || v.starts_with('@') {
            return Err(format!("initial_state must set {} (it's {:?})", k, v));
        }
    }
    if !valid_name(&s.name) {
        return Err(String::from("as: a name is [a-z0-9-]{1,32}"));
    }
    if s.follows.iter().any(|f| f.child == s.name) {
        return Err(String::from("the deployer never follows itself"));
    }
    if !s.github.starts_with("https://") && !s.github.starts_with("http://127.0.0.1:") {
        return Err(String::from("github is https:// (or a test's http://127.0.0.1:PORT)"));
    }
    res(fs_create_dir(rel(&packages(&s)))).map_err(|e| format!("{}: {}", packages(&s), e))?;
    // Its key for root's way in: made here on its first start, its public half
    // written for a person to put in root's allowlist by a host PR.
    let public = match res(key_public(s.key.clone())) {
        Ok(Value::String(p)) => p,
        _ => match res(key_new(s.key.clone())) {
            Ok(Value::String(p)) => {
                log(format!("deployer: made key {}", s.key));
                p
            }
            Ok(_) => return Err(String::from("key-new answered without a key")),
            Err(e) => return Err(format!("key {}: {}", s.key, e)),
        },
    };
    let pub_path = format!("{}/root-key.pub", s.dir);
    res(fs_write_file(rel(&pub_path), format!("{}\n", public).into_bytes())).map_err(|e| format!("{}: {}", pub_path, e))?;
    let children = s.follows.iter().map(|f| (f.child.clone(), ChildState::default())).collect();
    let follows: Vec<String> = s.follows.iter().map(|f| format!("{} <- {} {}", f.child, f.repo, f.asset)).collect();
    log(format!(
        "deployer: up as {} (key {}), root {} ({}), every {} s, settle {} s; follows: {}",
        s.name,
        public,
        s.root,
        s.root_name,
        s.poll_ms / 1000,
        s.settle_ms / 1000,
        if follows.is_empty() { String::from("nothing") } else { follows.join(", ") }
    ));
    unsafe {
        *STATE.0.get() = Some(Deployer { s, children, queue: Vec::new(), watch: None, next_poll: 0, restore: true, retry_at: 0 });
    }
    load_state()?;
    res(timer_set_interval(String::from("tick"), d().s.tick_ms)).map_err(|e| format!("timer: {}", e))?;
    Ok(())
}

// ── state file ───────────────────────────────────────────────────────────────

/// `<dir>/state`: `good CHILD SHA`, `off CHILD SHA`, `latest CHILD SHA` and `held CHILD` lines.
/// Lines for children it no longer follows are dropped.
fn load_state() -> Result<(), String> {
    let path = format!("{}/state", d().s.dir);
    if !exists(&path) {
        return Ok(());
    }
    let text = String::from_utf8_lossy(&read(&path).map_err(|e| format!("{}: {}", path, e))?).into_owned();
    let dd = d();
    for line in text.lines() {
        let w: Vec<&str> = line.split_whitespace().collect();
        let followed = |c: &str| dd.children.iter().any(|(n, _)| n == c);
        match w.as_slice() {
            ["good", c, sha] if followed(c) && is_hex(sha, 64) => dd.child(c).good = Some(sha.to_string()),
            ["off", c, sha] if followed(c) && is_hex(sha, 64) => dd.child(c).off.push(sha.to_string()),
            ["latest", c, sha] if followed(c) && is_hex(sha, 64) => dd.child(c).latest = Some(sha.to_string()),
            ["held", c] if followed(c) => dd.child(c).held = true,
            _ => {}
        }
    }
    for (name, c) in &dd.children {
        log(format!(
            "deployer: {}: good {}, {} moved off{}",
            name,
            c.good.as_deref().map(short).unwrap_or("none"),
            c.off.len(),
            if c.held { ", HELD" } else { "" }
        ));
    }
    Ok(())
}

fn save_state() {
    let dd = d();
    let mut out = String::new();
    for (name, c) in &dd.children {
        if let Some(g) = &c.good {
            out.push_str(&format!("good {} {}\n", name, g));
        }
        for o in &c.off {
            out.push_str(&format!("off {} {}\n", name, o));
        }
        if let Some(l) = &c.latest {
            out.push_str(&format!("latest {} {}\n", name, l));
        }
        if c.held {
            out.push_str(&format!("held {}\n", name));
        }
    }
    let path = format!("{}/state", dd.s.dir);
    if let Err(e) = res(fs_write_file_durable(rel(&path), out.into_bytes())) {
        log(format!("deployer: saving {} failed: {}", path, e));
    }
}

// ── the loop ─────────────────────────────────────────────────────────────────

#[export(name = "theater:simple/timer.handle-tick")]
fn handle_tick(_name: String) -> Value {
    let now = timer_now();
    if d().restore && (now < d().retry_at || !restore()) {
        if now >= d().retry_at {
            d().retry_at = now + RETRY_MS;
        }
        return ok_unit();
    }
    if d().watch.is_some() {
        check_watch(now);
    }
    if now >= d().next_poll {
        poll();
        d().next_poll = now + d().s.poll_ms;
    }
    if d().watch.is_none() && !d().queue.is_empty() {
        let job = d().queue.remove(0);
        start_deploy(job, now);
    }
    ok_unit()
}

/// At its first tick after a start: learn what root runs, and deploy each
/// child's last good again where root runs something else (root's autostart
/// starts every child on its manifest's package). -> whether it's done.
fn restore() -> bool {
    let list = match root_list() {
        Ok(l) => l,
        Err(e) => {
            log(format!("deployer: root not reachable yet: {}", e));
            return false;
        }
    };
    let dd = d();
    dd.restore = false;
    for i in 0..dd.children.len() {
        let name = dd.children[i].0.clone();
        let runs = list.iter().find(|r| r.name == name && r.state == "running").and_then(|r| r.package.clone());
        let c = dd.child(&name);
        c.runs = runs.clone();
        // what it runs now is never taken from latest again (lux): only forward
        if let Some(r) = runs.clone() {
            if !c.off.contains(&r) {
                c.off.push(r);
            }
        }
        if let Some(good) = c.good.clone() {
            if runs.as_deref() != Some(good.as_str()) && !c.held {
                dd.queue.push(Job { child: name, sha: good, why: String::from("restore: root runs another package") });
            }
        }
    }
    true
}

/// `latest` for each repo it follows, and each followed child's new build
/// downloaded, checked and queued.
fn poll() {
    let dd = d();
    let mut stores: Vec<(String, String)> = dd.s.follows.iter().map(|f| (f.repo.clone(), f.store.clone())).collect();
    stores.sort();
    stores.dedup();
    for (repo, store) in stores {
        let url = format!("{}/{}/releases/download/{}/latest", dd.s.github, repo, store);
        let text = match get(&url, MAX_LATEST) {
            Ok(Some(b)) => String::from_utf8_lossy(&b).into_owned(),
            Ok(None) => continue, // 404: nothing published yet, or mid-update
            Err(e) => {
                log(format!("deployer: {}: {}", repo, e));
                continue;
            }
        };
        for line in text.lines() {
            let w: Vec<&str> = line.split_whitespace().collect();
            let [commit, asset, sha] = w.as_slice() else { continue };
            if !is_hex(commit, 40) || !is_hex(sha, 64) {
                continue;
            }
            let children: Vec<String> =
                dd.s.follows.iter().filter(|f| f.repo == repo && f.store == store && f.asset == *asset).map(|f| f.child.clone()).collect();
            for child in children {
                moved(&child, sha);
                consider(&child, commit, sha);
            }
        }
    }
}

/// `latest` names SHA for CHILD: the build it named before is moved off,
/// deployed or not, unless the child runs it now.
fn moved(child: &str, sha: &str) {
    let c = d().child(child);
    if c.latest.as_deref() == Some(sha) {
        return;
    }
    if let Some(old) = c.latest.replace(sha.to_string()) {
        if c.runs.as_deref() != Some(old.as_str()) && !c.off.contains(&old) {
            c.off.push(old);
        }
    }
    save_state();
}

/// A build `latest` names for CHILD: queued unless the child runs it, is held,
/// has moved off it, or already has it queued or being deployed.
fn consider(child: &str, commit: &str, sha: &str) {
    let dd = d();
    let c = dd.child(child);
    if c.held || c.runs.as_deref() == Some(sha) || c.off.iter().any(|o| o == sha) || timer_now() < c.paused_until {
        return;
    }
    if dd.watch.as_ref().is_some_and(|w| w.child == child && w.sha == sha) || dd.queue.iter().any(|j| j.child == child && j.sha == sha) {
        return;
    }
    if let Err(e) = fetch(child, commit, sha) {
        log(format!("deployer: {} build {} ({}): {}", child, short(sha), short(commit), e));
        return;
    }
    let why = format!("merge {}", commit);
    match dd.queue.iter_mut().find(|j| j.child == child) {
        Some(j) => {
            log(format!("deployer: {}: {} replaces queued {}", child, short(sha), short(&j.sha)));
            *j = Job { child: child.to_string(), sha: sha.to_string(), why };
        }
        None => {
            log(format!("deployer: {}: queued {} (merge {})", child, short(sha), short(commit)));
            dd.queue.push(Job { child: child.to_string(), sha: sha.to_string(), why });
        }
    }
}

/// `<packages>/<sha>.wasm`, downloaded and checked unless it's there already.
/// Root hashes it again before it runs it; this only keeps a bad download from
/// costing a deploy.
fn fetch(child: &str, commit: &str, sha: &str) -> Result<(), String> {
    let dd = d();
    let path = format!("{}/{}.wasm", packages(&dd.s), sha);
    // One already there is hashed again: a file cut short (a crash, a full
    // disk) is fetched again, not failed at root and moved off (lux).
    if exists(&path) {
        match read(&path) {
            Ok(b) if hex(&Sha256::digest(&b)) == sha => return Ok(()),
            _ => {
                log(format!("deployer: {} doesn't hash to its name; fetching it again", path));
                let _ = res(fs_delete_file(rel(&path)));
            }
        }
    }
    let f = dd.follow(child);
    let stem = f.asset.trim_end_matches(".wasm");
    let url = format!("{}/{}/releases/download/{}/{}-{}.wasm", dd.s.github, f.repo, f.store, stem, commit);
    let wasm = get(&url, MAX_PACKAGE)?.ok_or_else(|| format!("{} not found", url))?;
    let got = hex(&Sha256::digest(&wasm));
    if got != sha {
        return Err(format!("{} hashes to {}, not {}", url, got, sha));
    }
    let size = wasm.len();
    res(fs_write_file_durable(rel(&path), wasm)).map_err(|e| format!("{}: {}", path, e))?;
    log(format!("deployer: fetched {} ({} bytes) for {}", short(sha), size, child));
    Ok(())
}

/// GET url: its body, None on a 404, an error otherwise or over `max` bytes.
fn get(url: &str, max: usize) -> Result<Option<Vec<u8>>, String> {
    let header = |n: &str, v: &str| Value::Record {
        type_name: String::from("http-header"),
        fields: vec![(String::from("name"), Value::String(n.to_string())), (String::from("value"), Value::String(v.to_string()))],
    };
    let req = Value::Record {
        type_name: String::from("http-request"),
        fields: vec![
            (String::from("method"), Value::String(String::from("GET"))),
            (String::from("url"), Value::String(url.to_string())),
            (
                String::from("headers"),
                Value::List { elem_type: ValueType::Record(String::from("http-header")), items: vec![header("user-agent", "colinrozzi-deployer")] },
            ),
            (String::from("body"), Value::Option { inner_type: ValueType::List(Box::new(ValueType::U8)), value: None }),
        ],
    };
    let resp = res(http_request(req))?;
    let status = match field(&resp, "status") {
        Some(Value::U16(s)) => *s,
        _ => return Err(String::from("an answer without a status")),
    };
    match status {
        200 => {
            let body = field(&resp, "body").map(bytes).unwrap_or_default();
            if body.len() > max {
                return Err(format!("{} bytes, over {}", body.len(), max));
            }
            Ok(Some(body))
        }
        404 => Ok(None),
        s => Err(format!("HTTP {}", s)),
    }
}

// ── deploys ──────────────────────────────────────────────────────────────────

fn start_deploy(job: Job, now: u64) {
    let prev = d().child(&job.child).runs.clone();
    log(format!("deployer: deploy {} {} ({})", job.child, short(&job.sha), job.why));
    match root_command(&format!("deploy {} {} {}", job.child, job.sha, job.why)) {
        Ok(lines) => {
            let answer = lines.first().cloned().unwrap_or_default();
            match answer.strip_prefix("ok ") {
                Some(id) => {
                    d().child(&job.child).runs = Some(job.sha.clone());
                    d().watch = Some(Watch { child: job.child, sha: job.sha, id: id.trim().to_string(), since: now, prev });
                }
                // a person stopped it: not this build's fault; leave it alone a while
                None if answer == format!("err {} is stopped", job.child) => {
                    log(format!("deployer: {} is stopped by a person; not deploying to it for 10 min", job.child));
                    d().child(&job.child).paused_until = now + 600_000;
                }
                None => {
                    d().child(&job.child).runs = None;
                    failed(&job.child, &job.sha, &format!("start failed: {}", one_line(answer.trim_start_matches("err "))))
                }
            }
        }
        // Root not reachable: nothing changed there; try this one again later.
        Err(e) => {
            log(format!("deployer: deploy {} {}: root: {}", job.child, short(&job.sha), e));
            d().queue.insert(0, job);
        }
    }
}

/// While a deploy settles: its child still running under the id root gave?
fn check_watch(now: u64) {
    let list = match root_list() {
        Ok(l) => l,
        Err(e) => {
            log(format!("deployer: watching: root: {}", e));
            return;
        }
    };
    let w = d().watch.as_ref().expect("a watch");
    let (child, sha, id) = (w.child.clone(), w.sha.clone(), w.id.clone());
    let row = list.iter().find(|r| r.name == child);
    let gone = match row {
        Some(r) if r.id == id && r.state == "running" => None,
        Some(r) if r.id == id => Some(format!("{} within {} s", r.state, d().s.settle_ms / 1000)),
        _ => Some(String::from("replaced by another start")),
    };
    let w = d().watch.take().expect("a watch");
    if let Some(why) = gone {
        d().child(&child).runs = row.filter(|r| r.state == "running").and_then(|r| r.package.clone());
        failed(&child, &sha, &why);
        return;
    }
    if now.saturating_sub(w.since) < d().s.settle_ms {
        d().watch = Some(w);
        return;
    }
    let c = d().child(&child);
    c.good = Some(sha.clone());
    if let Some(prev) = w.prev.filter(|p| *p != sha) {
        if !c.off.contains(&prev) {
            c.off.push(prev);
        }
    }
    save_state();
    log(format!("deployer: {} {} is good (settled {} s)", child, short(&sha), d().s.settle_ms / 1000));
    prune();
}

/// A deploy of SHA to CHILD failed (WHY): the build is moved off for every
/// child on the same artifact (and dropped from the queue), and CHILD goes
/// back to its last good, or its manifest's package; a rollback that fails
/// holds it.
fn failed(child: &str, sha: &str, why: &str) {
    let dd = d();
    let (repo, asset, store) = {
        let f = dd.follow(child);
        (f.repo.clone(), f.asset.clone(), f.store.clone())
    };
    let siblings: Vec<String> =
        dd.s.follows.iter().filter(|f| f.repo == repo && f.asset == asset && f.store == store).map(|f| f.child.clone()).collect();
    for s in &siblings {
        let c = dd.child(s);
        if !c.off.iter().any(|o| o == sha) {
            c.off.push(sha.to_string());
        }
    }
    dd.queue.retain(|j| j.sha != sha);
    // Saved before the rollback, so a crash during it still never redeploys this build.
    save_state();
    let good = dd.child(child).good.clone().filter(|g| g != sha);
    let target = good.clone().unwrap_or_else(|| String::from("manifest"));
    log(format!("deployer: {} {} failed: {}; rolling back to {}", child, short(sha), why, short(&target)));
    let line = format!("deploy {} {} rollback: {} ({})", child, target, why, short(sha));
    let answer = root_command(&line).map(|l| l.first().cloned().unwrap_or_default());
    match answer {
        Ok(a) if a.starts_with("ok ") => {
            d().child(child).runs = good;
            log(format!("deployer: {} rolled back to {}", child, short(&target)));
        }
        other => {
            let e = match other {
                Ok(a) => a,
                Err(e) => e,
            };
            d().child(child).held = true;
            save_state();
            log(format!("deployer: {} HELD: the rollback to {} failed: {}", child, short(&target), one_line(&e)));
        }
    }
}

/// Keep each package some child runs, has as last good, or has queued or being
/// deployed; delete the rest (and leftover temp files).
fn prune() {
    let dd = d();
    let dir = packages(&dd.s);
    let Ok(Value::List { items, .. }) = res(fs_list_dir(rel(&dir))) else { return };
    let mut keep: Vec<String> = Vec::new();
    for (_, c) in &dd.children {
        keep.extend(c.good.iter().cloned());
        keep.extend(c.runs.iter().cloned());
    }
    keep.extend(dd.queue.iter().map(|j| j.sha.clone()));
    keep.extend(dd.watch.iter().map(|w| w.sha.clone()));
    for item in items {
        let Some(Value::String(name)) = field(&item, "name") else { continue };
        let sha = name.strip_suffix(".wasm").unwrap_or("");
        if keep.iter().any(|k| k == sha) {
            continue;
        }
        let _ = res(fs_delete_file(rel(&format!("{}/{}", dir, name))));
    }
}

// ── root's way in ────────────────────────────────────────────────────────────

struct Row {
    id: String,
    name: String,
    state: String,
    /// None: its manifest's own package.
    package: Option<String>,
}

fn root_list() -> Result<Vec<Row>, String> {
    let lines = root_command("list")?;
    if !lines.first().is_some_and(|l| l.starts_with("ok ")) {
        return Err(lines.first().cloned().unwrap_or_default());
    }
    Ok(lines[1..]
        .iter()
        .filter_map(|l| {
            let w: Vec<&str> = l.split_whitespace().collect();
            let [id, name, _manifest, state, rest @ ..] = w.as_slice() else { return None };
            let package = rest.iter().find_map(|f| f.strip_prefix("package=")).filter(|p| is_hex(p, 64)).map(str::to_string);
            Some(Row { id: id.to_string(), name: name.to_string(), state: state.to_string(), package })
        })
        .collect())
}

/// One command over root's way in: connect, TLS verified for root_name (the
/// tcp handler's client_tls), sign root's challenge with its key, then LINE.
/// -> the answer's lines (for `list`, `ok N` and its N rows).
fn root_command(line: &str) -> Result<Vec<String>, String> {
    let s = &d().s;
    let conn = match res(tcp_connect(s.root.clone()))? {
        Value::String(c) => c,
        _ => return Err(String::from("connect answered without an id")),
    };
    let out = talk(&conn, line);
    let _ = tcp_close(conn);
    out
}

fn talk(conn: &str, line: &str) -> Result<Vec<String>, String> {
    let s = &d().s;
    let _ = tcp_set_read_timeout(ROOT_TIMEOUT_MS);
    res(tcp_upgrade_to_tls_client(conn.to_string(), s.root_name.clone())).map_err(|e| format!("tls: {}", e))?;
    let cert = match res(tcp_peer_cert_sha256(conn.to_string()))? {
        Value::String(c) => c,
        _ => return Err(String::from("no certificate hash")),
    };
    let mut buf = Vec::new();
    let challenge = read_line(conn, &mut buf)?;
    let nonce = challenge.strip_prefix("root 1 challenge ").filter(|n| is_hex(n, 64)).ok_or_else(|| format!("not a challenge: {}", challenge))?;
    let message = format!("{}\n{}\n{}\n{}", CONTEXT, s.host, cert, nonce);
    let sig = match res(key_sign(s.key.clone(), message.into_bytes()))? {
        Value::String(sig) => sig,
        _ => return Err(String::from("sign answered without a signature")),
    };
    send_line(conn, &format!("auth {} {}", s.name, sig))?;
    let authed = read_line(conn, &mut buf)?;
    if !authed.starts_with("ok ") {
        return Err(format!("auth: {}", authed));
    }
    send_line(conn, line)?;
    let first = read_line(conn, &mut buf)?;
    let mut lines = vec![first.clone()];
    if line == "list" {
        let n: usize = first.strip_prefix("ok ").and_then(|n| n.trim().parse().ok()).unwrap_or(0);
        for _ in 0..n {
            lines.push(read_line(conn, &mut buf)?);
        }
    }
    Ok(lines)
}

fn send_line(conn: &str, line: &str) -> Result<(), String> {
    let mut b = line.as_bytes().to_vec();
    b.push(b'\n');
    res(tcp_send(conn.to_string(), b)).map(|_| ())
}

fn read_line(conn: &str, buf: &mut Vec<u8>) -> Result<String, String> {
    loop {
        if let Some(nl) = buf.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = buf.drain(..=nl).collect();
            return Ok(String::from_utf8_lossy(&line).trim().to_string());
        }
        if buf.len() > 64 * 1024 {
            return Err(String::from("a line over 64 KiB"));
        }
        let chunk = bytes(&res(tcp_receive(conn.to_string(), 4096))?);
        if chunk.is_empty() {
            return Err(String::from("root closed the connection"));
        }
        buf.extend_from_slice(&chunk);
    }
}
