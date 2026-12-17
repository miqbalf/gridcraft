//! Native clients converging through a real craft-collab relay. Ignored by default: they need a
//! relay and its secret, `CRAFT_TEST_RELAY` (for example `http://localhost:9444`, or the dev
//! stack's `http://<lan address>:8035/craft` through Apache) and `CRAFT_TEST_SECRET`, and run with
//! `--features native-hub -- --ignored relay`. `relay_restart_resumes` also needs
//! `CRAFT_TEST_RESTART_CMD`, a shell command that restarts that relay (for example
//! `docker restart it-relay`). `load_five_clients` takes `CRAFT_TEST_LOAD_SECS` (default 60).
//!
//! Neither the secret nor a ticket is ever printed: failures name clients and statuses only.

use std::collections::BTreeSet;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use craft_collab::native::NativeHub;
use craft_collab::{Hub, Replica, ServerMsg};
use craft_live::{Access, LiveStatus};
use gridcraft_core::{CellRef, Value};
use gridcraft_engine::{Session, io};
use gridcraft_live::{BaseFile, GridLive, schema, volatile_for, workbook_from_state};
use gridcraft_model::{Cell, Formula, Workbook};
use hmac::digest::KeyInit;
use hmac::{Hmac, Mac};
use serde_json::{Value as Json, json};
use sha2::Sha256;

use crate::Rng;
use crate::fingerprint::{diff, finger};

const FILE: &str = "load.xlsx";

fn env(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("{name} is not set"))
}

/// The wall clock. These tests run natively only (the native hub), where reading it is safe.
#[allow(clippy::disallowed_methods)] // off wasm only, as clippy.toml asks
fn wall() -> Duration {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default()
}

/// A monotonic instant, as [`wall`].
#[allow(clippy::disallowed_methods)] // off wasm only, as clippy.toml asks
fn mono() -> Instant {
    Instant::now()
}

fn now() -> u64 {
    wall().as_secs()
}

/// A join ticket as the relay's signer makes it: `base64url(claims).base64url(HMAC-SHA256)`.
fn ticket(secret: &str, room: &str, uid: &str, pid: &str) -> String {
    ticket_with(secret, room, uid, pid, 3)
}

/// [`ticket`] with the permission bits given: 7 is edit with the step right.
fn ticket_with(secret: &str, room: &str, uid: &str, pid: &str, perm: u32) -> String {
    let claims = json!({"rm": room, "uid": uid, "dsp": uid, "perm": perm, "exp": now() + 900, "pid": pid});
    let payload = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&claims).unwrap());
    let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(secret.as_bytes()).unwrap();
    mac.update(payload.as_bytes());
    format!("{payload}.{}", URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes()))
}

/// A room no earlier run has used, so the relay starts the document from the file.
fn fresh_room() -> String {
    format!("it-grid-{}", wall().as_nanos())
}

/// The base file: a column of numbers and a sum over it.
fn base_bytes() -> Vec<u8> {
    let mut wb = Workbook::new();
    if let Some(s) = wb.sheet_mut(0) {
        for r in 0..8u32 {
            s.set_cell(CellRef::new(r, 0), Cell::value(Value::Number(f64::from(r + 1))));
        }
        s.set_cell(CellRef::new(0, 7), Cell::formula(Formula::new("=SUM(A1:A8)")));
    }
    io::save_bytes(&wb, FILE).unwrap()
}

struct Client {
    name: String,
    s: Session,
    live: GridLive<NativeHub>,
}

impl Client {
    async fn join(relay: &str, secret: &str, room: &str, uid: &str, file: &[u8]) -> Client {
        let token = ticket(secret, room, uid, &format!("{uid}-{}", now()));
        let schema = schema();
        let hub = NativeHub::connect_as(relay, &token, None, Some(&schema)).await.unwrap_or_else(|_| panic!("{uid}: the relay connection failed"));
        let mut s = Session::new();
        let base = BaseFile { bytes: file, name: FILE, expected_sha256: None };
        let live =
            GridLive::start(hub, &format!("doc:{room}"), &base, Access::Edit, uid, &mut s).unwrap_or_else(|e| panic!("{uid}: start failed: {e:?}"));
        Client { name: uid.to_owned(), s, live }
    }

    fn pump(&mut self) {
        self.live.pump(&mut self.s);
        // Notices are for a user; the tests read the status instead.
        let _ = self.live.take_notices();
    }

    fn is_live(&self) -> bool {
        matches!(self.live.status(), LiveStatus::Live { .. }) && self.live.editable()
    }

    fn run(&mut self, id: &str, params: Json) -> bool {
        self.live.run(&mut self.s, id, params).is_ok()
    }

    fn wb(&self) -> &Workbook {
        &self.s.active().unwrap().wb
    }

    fn finger(&self) -> String {
        finger(self.wb())
    }

    fn state_len(&self) -> usize {
        self.live.replica().map_or(0, |r| r.state().len())
    }
}

fn pump_all(cs: &mut [Client]) {
    for c in cs.iter_mut() {
        c.pump();
    }
}

fn state(cs: &[Client]) -> String {
    cs.iter()
        .map(|c| {
            let cells = c.wb().sheet(0).map_or(0, |s| s.cells.len());
            format!(
                "{}: {:?}, hub connected {}, editable {}, {cells} cells",
                c.name,
                c.live.status(),
                c.live.core().hub().inner().connected(),
                c.live.editable()
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Pump every client until `done` holds, or fail after `secs` with where each one stands.
async fn until(cs: &mut [Client], secs: u64, what: &str, done: impl Fn(&[Client]) -> bool) {
    let end = mono() + Duration::from_secs(secs);
    loop {
        pump_all(cs);
        if done(cs) {
            return;
        }
        assert!(mono() < end, "timed out waiting for {what}:\n{}", state(cs));
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

fn all_live(cs: &[Client]) -> bool {
    cs.iter().all(Client::is_live)
}

fn equal(cs: &[Client]) -> bool {
    let first = cs[0].finger();
    cs.iter().skip(1).all(|c| c.finger() == first)
}

/// Everyone is Live and equal, and stays so for `quiet`: nothing is still on its way. Then each
/// one also equals the base plus its own replica's state.
async fn converge(cs: &mut [Client], base: &Workbook, what: &str) {
    let quiet = Duration::from_millis(800);
    let mut since: Option<Instant> = None;
    let end = mono() + Duration::from_secs(60);
    loop {
        pump_all(cs);
        if all_live(cs) && equal(cs) {
            let t = *since.get_or_insert_with(mono);
            if t.elapsed() >= quiet {
                break;
            }
        } else {
            since = None;
        }
        if mono() >= end {
            let first = cs[0].finger();
            let first_diff = cs.iter().skip(1).map(|c| diff(&first, &c.finger())).find(|d| !d.is_empty()).unwrap_or_default();
            panic!("{what}: no convergence:\n{}\n{first_diff}", state(cs));
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    for c in cs.iter() {
        let st = c.live.replica().unwrap().state();
        let source = volatile_for(base, &st).unwrap();
        let rebuilt = finger(&workbook_from_state(base, &st, Some(source)).unwrap());
        assert!(c.finger() == rebuilt, "{what}: {} differs from its replica's state\n{}", c.name, diff(&c.finger(), &rebuilt));
    }
}

fn setup() -> (String, String, String, Vec<u8>) {
    (env("CRAFT_TEST_RELAY"), env("CRAFT_TEST_SECRET"), fresh_room(), base_bytes())
}

/// One random edit: mostly free writes, now and then a row or column insert or delete.
fn edit_somewhere(c: &mut Client, rng: &mut Rng, ordered: bool) {
    let row = 1 + rng.below(12);
    let col = (b'A' + u8::try_from(rng.below(6)).unwrap_or(0)) as char;
    let (id, params) = match rng.below(if ordered { 10 } else { 7 }) {
        0..=2 => ("cell.set", json!({"cell": format!("{col}{row}"), "input": format!("{}", rng.below(1000))})),
        3 => ("cell.set", json!({"cell": format!("{col}{row}"), "input": format!("=SUM(A1:A{row})")})),
        4 => ("home.bold", json!({"range": format!("{col}{row}:{col}{}", row + 1)})),
        5 => ("home.rowHeight", json!({"rows": format!("{row}:{row}"), "height": 20 + rng.below(30)})),
        6 => ("edit.clearContents", json!({"range": format!("{col}{row}")})),
        7 => ("home.insertRows", json!({"rows": format!("{row}:{row}")})),
        8 => ("home.deleteRows", json!({"rows": format!("{row}:{row}")})),
        _ => ("home.insertColumns", json!({"cols": format!("{col}:{col}")})),
    };
    c.run(id, params);
}

async fn three(relay: &str, secret: &str, room: &str, file: &[u8]) -> Vec<Client> {
    vec![
        Client::join(relay, secret, room, "alice", file).await,
        Client::join(relay, secret, room, "bob", file).await,
        Client::join(relay, secret, room, "carol", file).await,
    ]
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs relay"]
async fn three_native_clients_converge_through_relay() {
    let (relay, secret, room, file) = setup();
    let base = io::open_bytes(FILE, &file).unwrap().0;
    let mut cs = three(&relay, &secret, &room, &file).await;
    until(&mut cs, 20, "every client Live", all_live).await;

    // Concurrent random edits, ordered ones among them, a few pumps between them so some
    // overlap and some do not.
    let mut rng = Rng(7);
    for step in 0..150 {
        let k = rng.below(cs.len());
        edit_somewhere(&mut cs[k], &mut rng, true);
        if step % 3 == 0 {
            pump_all(&mut cs);
        }
        if step % 10 == 0 {
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    }
    converge(&mut cs, &base, "after the random edits").await;
    assert!(cs[0].finger() != finger(&base), "the edits landed");

    // A late joiner reaches the same workbook from the relay's catch-up.
    let late = Client::join(&relay, &secret, &room, "dave", &file).await;
    cs.push(late);
    until(&mut cs, 20, "the late joiner Live", all_live).await;
    converge(&mut cs, &base, "with the late joiner").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs relay"]
async fn relay_restart_resumes() {
    let (relay, secret, room, file) = setup();
    let restart = env("CRAFT_TEST_RESTART_CMD");
    let base = io::open_bytes(FILE, &file).unwrap().0;
    let mut cs = three(&relay, &secret, &room, &file).await;
    until(&mut cs, 20, "every client Live", all_live).await;
    let mut rng = Rng(11);
    for _ in 0..30 {
        let k = rng.below(cs.len());
        edit_somewhere(&mut cs[k], &mut rng, true);
        pump_all(&mut cs);
    }
    // A mark from each client, in a cell of its own, shared before the restart: it must survive.
    for (k, c) in cs.iter_mut().enumerate() {
        assert!(c.run("cell.set", json!({"cell": format!("J{}", k + 1), "input": format!("pre{k}")})), "client {k} writes before the restart");
    }
    converge(&mut cs, &base, "before the restart").await;

    // Restart the relay while the clients keep editing (free writes only); edits made while not
    // live are refused.
    let child = std::thread::spawn(move || std::process::Command::new("sh").arg("-c").arg(restart).output());
    let (mut tried_live, mut tried_down) = (0usize, 0usize);
    while !child.is_finished() {
        for c in cs.iter_mut() {
            if c.is_live() {
                tried_live += 1
            } else {
                tried_down += 1
            }
            edit_somewhere(c, &mut rng, false);
        }
        pump_all(&mut cs);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let out = child.join().unwrap().unwrap();
    assert!(out.status.success(), "the restart command failed");
    eprintln!("during the restart: {tried_live} edit attempts while live, {tried_down} while not live");
    eprintln!("after the restart:\n{}", state(&cs));

    for c in &cs {
        assert!(!matches!(c.live.status(), LiveStatus::Broken(_)), "{} is Broken after the restart: {:?}", c.name, c.live.status());
    }
    until(&mut cs, 60, "every client Live again", all_live).await;
    converge(&mut cs, &base, "after the restart").await;
    let marks: BTreeSet<String> = cs[0].wb().sheet(0).map(|s| s.cells.iter().map(|(_, c)| format!("{:?}", c.value)).collect()).unwrap_or_default();
    for k in 0..3 {
        assert!(marks.iter().any(|v| v.contains(&format!("pre{k}"))), "client {k}'s mark survived the restart");
    }

    // Editing carries on, ordered edits included.
    assert!(cs[0].run("home.insertRows", json!({"rows": "1:1"})), "an ordered edit after the restart");
    for (k, c) in cs.iter_mut().enumerate() {
        assert!(c.run("cell.set", json!({"cell": format!("K{}", k + 1), "input": format!("post{k}")})), "client {k} can edit again");
    }
    converge(&mut cs, &base, "after editing again").await;
}

/// The load check: 5 clients, each making 4 cell writes a second, plus one row insert every 2 s
/// (by each client in turn), for 60 s (`CRAFT_TEST_LOAD_SECS`). Each client times every other
/// client's writes, from just before the writer's `run` until the value is in its own workbook
/// (remote apply). The target is a 95th percentile under 200 ms; Ruling R20: it is recorded, not
/// asserted. Also printed: the overlay's state size (the replica's encoded state) at the end.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs relay"]
async fn load_five_clients() {
    const N: usize = 5;
    const WRITE_EVERY: Duration = Duration::from_millis(250);
    const INSERT_EVERY: Duration = Duration::from_secs(2);
    let secs: u64 = std::env::var("CRAFT_TEST_LOAD_SECS").ok().and_then(|s| s.parse().ok()).unwrap_or(60);
    let (relay, secret, room, file) = setup();
    let base = io::open_bytes(FILE, &file).unwrap().0;
    let mut cs = Vec::new();
    for k in 0..N {
        cs.push(Client::join(&relay, &secret, &room, &format!("writer{k}"), &file).await);
    }
    until(&mut cs, 30, "every client Live", all_live).await;

    let writes = usize::try_from(secs * 4).unwrap_or(usize::MAX);
    let inserts = usize::try_from(secs / 2).unwrap_or(usize::MAX);
    // Client k writes only column B + k, each time one row below its lowest value, so its
    // values never overwrite each other even as inserts move rows: each token is unique.
    let token = |k: usize, i: usize| format!("w{k}_{i}");
    let tokens_in = |c: &Client| -> BTreeSet<String> {
        c.wb()
            .sheet(0)
            .map(|s| s.cells.iter().filter_map(|(_, cell)| if let Value::Text(t) = &cell.value { Some(t.to_string()) } else { None }).collect())
            .unwrap_or_default()
    };
    let next_row = |c: &Client, k: usize| -> u32 {
        let col = u32::try_from(k + 1).unwrap_or(1);
        c.wb().sheet(0).map_or(0, |s| s.cells.iter().filter(|(at, _)| at.col == col).map(|(at, _)| at.row + 1).max().unwrap_or(0))
    };
    // sent[k][i]: when client k started its write i.
    let mut sent: Vec<Vec<Instant>> = (0..N).map(|_| Vec::with_capacity(writes)).collect();
    // seen[j]: the tokens client j has been timed on.
    let mut seen: Vec<BTreeSet<String>> = (0..N).map(|_| BTreeSet::new()).collect();
    let mut ms = Vec::with_capacity(N * (N - 1) * writes);
    let (mut refused, mut inserted, mut insert_refused) = (0usize, 0usize, 0usize);
    let mut slowest_lap = Duration::ZERO;
    let start = mono() + Duration::from_millis(200);
    let give_up = start + Duration::from_secs(secs + 60);
    loop {
        let lap = mono();
        for k in 0..N {
            // Writers spread over the period, so not all five write in the same instant.
            let due = start + WRITE_EVERY * u32::try_from(sent[k].len()).unwrap_or(u32::MAX) + Duration::from_millis(50 * k as u64);
            if sent[k].len() < writes && mono() >= due {
                let i = sent[k].len();
                let row = next_row(&cs[k], k);
                let at = CellRef::new(row, u32::try_from(k + 1).unwrap_or(1)).a1();
                let t = mono();
                if cs[k].run("cell.set", json!({"cell": at, "input": token(k, i)})) {
                    sent[k].push(t);
                } else {
                    refused += 1;
                }
            }
        }
        if inserted + insert_refused < inserts && mono() >= start + INSERT_EVERY * u32::try_from(inserted + insert_refused + 1).unwrap_or(u32::MAX) {
            let k = (inserted + insert_refused) % N;
            let row = 1 + (inserted % 10);
            if cs[k].run("home.insertRows", json!({"rows": format!("{row}:{row}")})) { inserted += 1 } else { insert_refused += 1 }
        }
        pump_all(&mut cs);
        let now = mono();
        for j in 0..N {
            for tok in tokens_in(&cs[j]) {
                if seen[j].contains(&tok) {
                    continue;
                }
                let Some((k, i)) = tok
                    .strip_prefix('w')
                    .and_then(|r| r.split_once('_'))
                    .and_then(|(a, b)| Some((a.parse::<usize>().ok()?, b.parse::<usize>().ok()?)))
                else {
                    continue;
                };
                if k != j
                    && k < N
                    && let Some(t) = sent[k].get(i)
                {
                    ms.push((now - *t).as_secs_f64() * 1000.0);
                }
                seen[j].insert(tok);
            }
        }
        slowest_lap = slowest_lap.max(lap.elapsed());
        let done_writing = sent.iter().all(|s| s.len() == writes) && inserted + insert_refused == inserts;
        let total: usize = sent.iter().map(Vec::len).sum();
        if done_writing && seen.iter().all(|s| s.len() == total) {
            break;
        }
        assert!(mono() < give_up, "not every write arrived:\n{}", state(&cs));
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    converge(&mut cs, &base, "after the load").await;

    ms.sort_by(f64::total_cmp);
    assert!(!ms.is_empty(), "remote applies were timed");
    let at = |p: f64| ms[((ms.len() as f64 * p).ceil() as usize).saturating_sub(1).min(ms.len() - 1)];
    let sizes: Vec<usize> = cs.iter().map(Client::state_len).collect();
    eprintln!(
        "load: {N} clients x {writes} cell writes + {inserted} row inserts ({insert_refused} refused) over {secs} s; {} remote applies: min {:.1} ms, p50 {:.1} ms, p95 {:.1} ms (target 200 ms, recorded not asserted), p99 {:.1} ms, max {:.1} ms; writes refused {refused}; slowest pump lap {:.1} ms",
        ms.len(),
        ms[0],
        at(0.5),
        at(0.95),
        at(0.99),
        ms[ms.len() - 1],
        slowest_lap.as_secs_f64() * 1000.0
    );
    eprintln!("load: overlay state size {} bytes (per client {sizes:?})", sizes.iter().max().copied().unwrap_or(0));
}

// --- the desktop app's join (`--live-session`) ---------------------------------------------

/// A desktop window joined as the desktop app joins: from the launcher's session file, over the
/// background link that hands over on a renewed ticket.
struct Desk {
    s: Session,
    live: GridLive<craft_collab::Handover<gridcraft_live::native_link::BgHub>>,
    watch: gridcraft_live::desktop::SessionWatch,
    path: std::path::PathBuf,
    dir: std::path::PathBuf,
    now: f64,
}

/// The session file the launcher writes, for `room` with `ticket`.
fn session_json(relay: &str, room: &str, ticket: &str, file: &[u8]) -> Json {
    let sha: String = <Sha256 as sha2::Digest>::digest(file).iter().map(|b| format!("{b:02x}")).collect();
    let origin = craft_collab::Endpoint::of(relay).origin;
    json!({"v": 1, "server": origin, "fileId": 1, "path": format!("/Docs/{FILE}"), "ticket": ticket,
           "relayUrl": relay, "room": format!("doc:{room}"), "readOnly": false, "displayName": "Desk",
           "base": {"sha256": sha}})
}

fn write_session(path: &std::path::Path, j: &Json) {
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, j.to_string()).unwrap();
    std::fs::rename(&tmp, path).unwrap();
}

impl Desk {
    fn join(relay: &str, secret: &str, room: &str, uid: &str, file: &[u8]) -> Desk {
        let dir = std::env::temp_dir().join(format!("gridcraft-desk-{room}-{uid}"));
        std::fs::create_dir_all(&dir).unwrap();
        let working = dir.join(FILE);
        std::fs::write(&working, file).unwrap();
        let path = dir.join("session.json");
        write_session(&path, &session_json(relay, room, &ticket(secret, room, uid, &format!("{uid}-{}", now())), file));
        let sf = gridcraft_live::desktop::SessionFile::load(&path).unwrap();
        let (bytes, hash) = sf.base_bytes(&working).unwrap();
        let rt = tokio::runtime::Handle::current();
        // Opening the link never waits for the relay: it connects in the background.
        let link = gridcraft_live::native_link::renewing_link(&rt, &sf.relay().unwrap(), &sf.ticket, &schema());
        let mut s = Session::new();
        let name = sf.file_name(&working);
        let base = BaseFile { bytes: &bytes, name: &name, expected_sha256: Some(hash) };
        let live = GridLive::start(link, &sf.room, &base, sf.access(), uid, &mut s).unwrap_or_else(|e| panic!("{uid}: start failed: {e:?}"));
        let watch = gridcraft_live::desktop::SessionWatch::new(&path, &sf);
        Desk { s, live, watch, path, dir, now: 0.0 }
    }

    /// One frame of the desktop window: the session file, then the session.
    fn pump(&mut self) {
        self.now += gridcraft_live::desktop::WATCH_SECS;
        if let Some(gridcraft_live::desktop::Rewrite::Ticket(t)) = self.watch.poll(self.now) {
            self.live.renew_ticket(t);
        }
        self.live.pump(&mut self.s);
        let _ = self.live.take_notices();
    }

    fn is_live(&self) -> bool {
        matches!(self.live.status(), LiveStatus::Live { .. }) && self.live.editable()
    }

    fn finger(&self) -> String {
        finger(&self.s.active().unwrap().wb)
    }
}

async fn until_both(web: &mut Client, desk: &mut Desk, secs: u64, what: &str, done: impl Fn(&Client, &Desk) -> bool) {
    let end = mono() + Duration::from_secs(secs);
    loop {
        web.pump();
        desk.pump();
        if done(web, desk) {
            return;
        }
        assert!(mono() < end, "timed out waiting for {what}: web {:?}, desktop {:?}", web.live.status(), desk.live.status());
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs relay"]
async fn a_desktop_window_from_a_session_file_coedits_with_a_web_window() {
    let (relay, secret, room, file) = setup();
    let mut web = Client::join(&relay, &secret, &room, "webby", &file).await;
    let mut desk = Desk::join(&relay, &secret, &room, "desky", &file);
    until_both(&mut web, &mut desk, 20, "both Live", |w, d| w.is_live() && d.is_live()).await;

    // Edits both ways, some of them ordered (the structure lock).
    let mut rng = Rng(21);
    for step in 0..40 {
        if step % 2 == 0 {
            edit_somewhere(&mut web, &mut rng, true);
        } else {
            let row = 1 + rng.below(12);
            let _ = desk.live.run(&mut desk.s, "cell.set", json!({"cell": format!("C{row}"), "input": format!("d{step}")}));
        }
        web.pump();
        desk.pump();
    }
    assert!(desk.live.run(&mut desk.s, "home.insertRows", json!({"rows": "3:3"})).is_ok(), "an ordered edit from the desktop");
    until_both(&mut web, &mut desk, 30, "the same workbook", |w, d| w.is_live() && d.is_live() && w.finger() == d.finger()).await;

    // The launcher rewrites the session file with a fresh ticket: the desktop link hands over to
    // a new socket without a drop, and the two keep converging.
    let fresh = ticket(&secret, &room, "desky", &format!("desky-renewed-{}", now()));
    // No wait for a later file time: the watch reads content, not modification times.
    write_session(&desk.path, &session_json(&relay, &room, &fresh, &file));
    until_both(&mut web, &mut desk, 30, "the switch to the renewed ticket", |_, d| d.live.core().hub().inner().switches() >= 1).await;
    assert!(desk.live.run(&mut desk.s, "cell.set", json!({"cell": "H1", "input": "after renewal"})).is_ok());
    assert!(web.run("cell.set", json!({"cell": "H2", "input": "from the web"})));
    until_both(&mut web, &mut desk, 30, "the same workbook after the renewal", |w, d| {
        w.is_live() && d.is_live() && w.finger() == d.finger() && d.finger().contains("after renewal") && d.finger().contains("from the web")
    })
    .await;
    let _ = std::fs::remove_dir_all(&desk.dir);
}

/// F5's tail: after a renewal, the relay restarts (its Valkey keeps the room); the desktop
/// rejoins on the renewed ticket and edits flow both ways again. Needs `CRAFT_TEST_RESTART_CMD`.
/// (The room's document service is the server's worker, which this rig has none of.)
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs relay"]
async fn a_desktop_window_rejoins_on_its_renewed_ticket_after_a_relay_restart() {
    let (relay, secret, room, file) = setup();
    let restart = env("CRAFT_TEST_RESTART_CMD");
    let mut web = Client::join(&relay, &secret, &room, "webr", &file).await;
    let mut desk = Desk::join(&relay, &secret, &room, "deskr", &file);
    until_both(&mut web, &mut desk, 20, "both Live", |w, d| w.is_live() && d.is_live()).await;
    assert!(desk.live.run(&mut desk.s, "cell.set", json!({"cell": "K1", "input": "before"})).is_ok());
    until_both(&mut web, &mut desk, 30, "the same workbook", |w, d| w.finger() == d.finger() && w.finger().contains("before")).await;
    let fresh = ticket(&secret, &room, "deskr", &format!("deskr-renewed-{}", now()));
    write_session(&desk.path, &session_json(&relay, &room, &fresh, &file));
    until_both(&mut web, &mut desk, 30, "the switch to the renewed ticket", |_, d| d.live.core().hub().inner().switches() >= 1).await;

    let child = std::thread::spawn(move || std::process::Command::new("sh").arg("-c").arg(restart).output());
    while !child.is_finished() {
        web.pump();
        desk.pump();
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let out = child.join().unwrap().unwrap();
    assert!(out.status.success(), "the restart command failed");
    until_both(&mut web, &mut desk, 60, "both Live after the restart", |w, d| w.is_live() && d.is_live()).await;
    assert!(desk.live.run(&mut desk.s, "cell.set", json!({"cell": "K2", "input": "desk after restart"})).is_ok(), "the desktop edits");
    assert!(web.run("cell.set", json!({"cell": "K3", "input": "web after restart"})), "the web edits");
    until_both(&mut web, &mut desk, 30, "edits both ways after the restart", |w, d| {
        w.is_live()
            && d.is_live()
            && w.finger() == d.finger()
            && w.finger().contains("desk after restart")
            && d.finger().contains("web after restart")
            && d.finger().contains("before")
    })
    .await;
    let _ = std::fs::remove_dir_all(&desk.dir);
}

/// The relay's words for a join of another live build of the family (collab-craft 3e017e2,
/// `Refusal::Build`, sent with the `schema` code): reload the page.
const OUT_OF_DATE: &str = "this page is out of date";

/// What a raw hub hears until it is joined or refused, within ten seconds.
async fn answer(hub: &mut NativeHub) -> Vec<ServerMsg> {
    let deadline = mono() + Duration::from_secs(10);
    let mut seen = Vec::new();
    while mono() < deadline {
        seen.extend(hub.poll());
        if seen.iter().any(|m| matches!(m, ServerMsg::Joined { .. }) || m.refuses_connection().is_some()) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    seen
}

/// A peer of an old live build of the family (`gridcraft/1_<build>`, the revision-1 form) is
/// refused at the join with the `schema` code and the reload text, even into a room without
/// steps: since collab-craft 3e017e2 the relay pins a room to the whole build, and with
/// `COLLABCRAFT_LIVE_BUILDS` set it admits only the listed builds. A peer naming only the bare
/// family (`gridcraft/1`, no build) is still admitted by family, and a second peer of this build
/// is let in too.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs relay"]
async fn an_old_build_peer_is_refused_with_code_schema() {
    let (relay, secret, room, file) = setup();
    let mut cs = vec![Client::join(&relay, &secret, &room, "alice", &file).await];
    until(&mut cs, 20, "the first client Live", all_live).await;
    let now_schema = schema();
    let build = now_schema.rsplit('_').next().unwrap_or_default();
    let old = format!("gridcraft/1_{build}");
    let token = ticket(&secret, &room, "olga", &format!("olga-{}", now()));
    let mut hub = NativeHub::connect_as(&relay, &token, None, Some(&old)).await.expect("connects");
    let seen = answer(&mut hub).await;
    assert!(!seen.iter().any(|m| matches!(m, ServerMsg::Joined { .. })), "the old build was admitted: {seen:?}");
    let refusal = seen.iter().find(|m| m.refuses_connection().is_some()).unwrap_or_else(|| panic!("the old build was not refused: {seen:?}"));
    assert_eq!(refusal.refuses_connection(), Some(craft_collab::REFUSED_SCHEMA), "{refusal:?}");
    assert!(matches!(refusal, ServerMsg::Error { detail, .. } if detail.starts_with(OUT_OF_DATE)), "not the reload text: {refusal:?}");
    let token = ticket(&secret, &room, "bea", &format!("bea-{}", now()));
    let mut hub = NativeHub::connect_as(&relay, &token, None, Some("gridcraft/1")).await.expect("connects");
    let seen = answer(&mut hub).await;
    assert!(seen.iter().any(|m| matches!(m, ServerMsg::Joined { .. })), "the bare family was refused: {seen:?}");
    drop(hub);
    cs.push(Client::join(&relay, &secret, &room, "bob", &file).await);
    until(&mut cs, 20, "both clients Live", all_live).await;
}

/// An editor that takes part in exclusive steps: its ticket carries the step right and its join
/// names the schema and the `steps` capability, as the desktop and web hosts do.
async fn step_client(relay: &str, secret: &str, room: &str, uid: &str, file: &[u8]) -> Client {
    let token = ticket_with(secret, room, uid, &format!("{uid}-{}", now()), 7);
    let hub = NativeHub::connect_with_caps(relay, &token, None, Some(&schema()), gridcraft_live::JOIN_CAPS)
        .await
        .unwrap_or_else(|_| panic!("{uid}: the relay connection failed"));
    let mut s = Session::new();
    let base = BaseFile { bytes: file, name: FILE, expected_sha256: None };
    let live =
        GridLive::start(hub, &format!("doc:{room}"), &base, Access::Edit, uid, &mut s).unwrap_or_else(|e| panic!("{uid}: start failed: {e:?}"));
    Client { name: uid.to_owned(), s, live }
}

/// The relay's words to an editor that takes no part in steps, in a room that holds step
/// content (round 2).
const UPDATE_TEXT: &str = "This file was changed with a newer udinCraft. Update udinCraft to edit it live.";

/// An editor's window naming replica schema `named`, opened on the room and pumped (with the
/// service and the other clients) until the relay refuses it.
#[allow(clippy::too_many_arguments)]
async fn refused_editor(
    relay: &str,
    secret: &str,
    room: &str,
    uid: &str,
    named: &str,
    fb: &BaseFile<'_>,
    worker: &mut gridcraft_live::GridWorkerLive<NativeHub>,
    cs: &mut [Client],
) -> (Session, GridLive<NativeHub>) {
    let token = ticket_with(secret, room, uid, &format!("{uid}-{}", now()), 7);
    let hub = NativeHub::connect_as(relay, &token, None, Some(named)).await.expect("the socket opens");
    let mut s = Session::new();
    let mut live = GridLive::start(hub, &format!("doc:{room}"), fb, Access::Edit, uid, &mut s).expect("the file opens");
    let end = mono() + Duration::from_secs(20);
    while !matches!(live.status(), LiveStatus::Refused(_)) {
        live.pump(&mut s);
        worker.pump();
        pump_all(cs);
        assert!(mono() < end, "{uid} ({named}) was not refused: {:?}", live.status());
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    (s, live)
}

/// Lane G1 fix I6: a GridCraft step through a real relay (collab-craft steps/gd-relay) with the
/// document service's own session (`GridWorkerLive`, as `gridcraft-cli live-worker` runs it,
/// naming `step`): the step reaches the other editor and a late joiner from the relay's state,
/// and the workbook the service saves (`workbook_from_state` of its checkpoint, the worker's
/// save path) holds it. An editor of an older build (the r2 schema) is refused at the join with
/// the `schema` code and the reload text (collab-craft 3e017e2: a room is pinned to the whole
/// build); one that names no build (the bare family, no `steps`) is refused, once the room holds
/// steps, with the update text. Steps stay on for the others.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs relay"]
async fn a_step_through_the_relay_reaches_everyone_and_the_saved_file() {
    let (relay, secret, room, file) = setup();
    let base = io::open_bytes(FILE, &file).unwrap().0;
    let svc_token = ticket_with(&secret, &room, craft_live::SERVICE_UID, &format!("svc-{}", now()), 7);
    let svc_hub = NativeHub::connect_with_caps(&relay, &svc_token, None, Some(&schema()), &["step"]).await.expect("the service joins");
    let fb = BaseFile { bytes: &file, name: FILE, expected_sha256: None };
    let mut worker = gridcraft_live::GridWorkerLive::start(svc_hub, &format!("doc:{room}"), &fb, Access::Edit, craft_live::SERVICE_UID)
        .expect("the service starts");
    let mut cs = vec![step_client(&relay, &secret, &room, "alice", &file).await, step_client(&relay, &secret, &room, "bob", &file).await];
    let end = mono() + Duration::from_secs(30);
    while cs.iter().any(|c| c.live.steps_refusal().is_some()) {
        worker.pump();
        pump_all(&mut cs);
        assert!(mono() < end, "steps never became available: {:?}", cs.iter().map(|c| c.live.steps_refusal()).collect::<Vec<_>>());
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(cs[0].run("home.mergeCells", json!({"range": "A1:B2"})));
    assert!(cs[1].run("home.insertSheet", json!({"name": "Notes"})));
    let end = mono() + Duration::from_secs(30);
    while !(cs.iter().all(|c| c.wb().sheet(0).is_some_and(|s| s.merges.len() == 1) && c.wb().sheet_index("Notes").is_some())) {
        worker.pump();
        pump_all(&mut cs);
        assert!(mono() < end, "the steps did not reach everyone:\n{}", state(&cs));
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(cs[0].run("cell.set", json!({"cell": "Notes!A1", "input": "kept"})));
    converge(&mut cs, &base, "after the steps").await;
    let late = step_client(&relay, &secret, &room, "dave", &file).await;
    cs.push(late);
    until(&mut cs, 20, "the late joiner Live", all_live).await;
    converge(&mut cs, &base, "with the late joiner").await;
    let whole_of = |wb: &Workbook| crate::fingerprint::whole(wb);
    assert!(whole_of(cs[2].wb()) == whole_of(cs[0].wb()), "the late joiner has the tabs and parts too");
    // The document service saves what everyone sees.
    for _ in 0..200 {
        worker.pump();
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let state = worker.core_mut().checkpoint().expect("a checkpoint");
    let saved = workbook_from_state(worker.base(), &state, None).unwrap();
    assert!(whole_of(&saved) == whole_of(cs[0].wb()), "the saved workbook differs:\n{}", diff(&whole_of(cs[0].wb()), &whole_of(&saved)));
    // An editor of an older build (the r2 schema): refused at the join with the `schema` code and
    // the reload text. Its window still opens the file and says why it is not live.
    let old_schema = schema().replace(&format!("_r{}_", gridcraft_live::LIVE_REVISION), "_r2_");
    let (s, olga) = refused_editor(&relay, &secret, &room, "olga", &old_schema, &fb, &mut worker, &mut cs).await;
    assert_eq!(olga.core().refused_code(), Some(craft_collab::REFUSED_SCHEMA), "{:?}", olga.status());
    assert!(matches!(olga.status(), LiveStatus::Refused(t) if t.starts_with(OUT_OF_DATE)), "{:?}", olga.status());
    assert!(s.active().is_some_and(|d| d.wb.sheet(0).is_some()), "the file is still open in the older window");
    // An editor that names no build and takes no part in steps, once the room holds steps:
    // refused with the update text (owner decision, round 2), with the same code.
    let (_, nils) = refused_editor(&relay, &secret, &room, "nils", "gridcraft/1", &fb, &mut worker, &mut cs).await;
    assert_eq!(nils.core().refused_code(), Some(craft_collab::REFUSED_SCHEMA), "{:?}", nils.status());
    assert!(matches!(nils.status(), LiveStatus::Refused(t) if t == UPDATE_TEXT), "{:?}", nils.status());
    assert!(cs[0].live.steps_refusal().is_none(), "steps stay on for the others");
}

/// Round 3: a step that writes no `extras` (Group writes only outline line parts), then a relay
/// restart (`CRAFT_TEST_RESTART_CMD`): the restarted relay creates the room again from nothing
/// but still knows it holds step content (its mark in Valkey), so an editor that names no build
/// and takes no part in steps (the bare family) is refused at the join with the update text. (One
/// of an older build would be refused before the mark is read: by `COLLABCRAFT_LIVE_BUILDS`.)
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs relay"]
async fn an_older_editor_is_refused_after_a_relay_restart() {
    let (relay, secret, room, file) = setup();
    let restart = env("CRAFT_TEST_RESTART_CMD");
    let svc_token = ticket_with(&secret, &room, craft_live::SERVICE_UID, &format!("svc-{}", now()), 7);
    let svc_hub = NativeHub::connect_with_caps(&relay, &svc_token, None, Some(&schema()), &["step"]).await.expect("the service joins");
    let fb = BaseFile { bytes: &file, name: FILE, expected_sha256: None };
    let mut worker = gridcraft_live::GridWorkerLive::start(svc_hub, &format!("doc:{room}"), &fb, Access::Edit, craft_live::SERVICE_UID)
        .expect("the service starts");
    let mut cs = vec![step_client(&relay, &secret, &room, "alice", &file).await];
    let end = mono() + Duration::from_secs(30);
    while cs[0].live.steps_refusal().is_some() {
        worker.pump();
        pump_all(&mut cs);
        assert!(mono() < end, "steps never became available");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(cs[0].run("data.group", json!({"rows": "2:4"})));
    let end = mono() + Duration::from_secs(30);
    while cs[0].live.step_open() {
        worker.pump();
        pump_all(&mut cs);
        assert!(mono() < end, "the step did not land");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(cs[0].live.replica().unwrap().extras().is_empty(), "the step wrote no extras: only the mark can tell");
    let out = std::process::Command::new("sh").arg("-c").arg(restart).output().unwrap();
    assert!(out.status.success(), "the restart command failed");
    let old_token = ticket_with(&secret, &room, "olga", &format!("olga-{}", now()), 7);
    let old_hub = NativeHub::connect_as(&relay, &old_token, None, Some("gridcraft/1")).await.expect("the socket opens");
    let mut s = Session::new();
    let mut olga = GridLive::start(old_hub, &format!("doc:{room}"), &fb, Access::Edit, "olga", &mut s).expect("the file opens");
    let end = mono() + Duration::from_secs(20);
    while !matches!(olga.status(), LiveStatus::Refused(_)) {
        olga.pump(&mut s);
        assert!(mono() < end, "the older editor was let in after the restart: {:?}", olga.status());
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(olga.core().refused_code(), Some(craft_collab::REFUSED_SCHEMA), "{:?}", olga.status());
    assert!(matches!(olga.status(), LiveStatus::Refused(t) if t == UPDATE_TEXT), "{:?}", olga.status());
}
