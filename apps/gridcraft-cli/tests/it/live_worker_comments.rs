//! Comments and notes in a live room are saved by the worker on its own (owner, 2026-12-16: "a
//! comment is not saved if we don't save manually"). Every comment command runs as an exclusive
//! step whose change lies only in the room's `extras` (the sheet's `comments` part), never in the
//! cells. The real worker loop ([`Room::step`]) on a relay with the step rules, a fake Nextcloud
//! and a clock the test moves: after each change nobody saves, and the file Nextcloud holds must
//! still get the change within the worker's quiet period plus a margin.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

// The worker's document service, compiled once for the whole test binary by `live_worker.rs`.
use crate::live_worker::service;

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use craft_live::testing::{MemHub, MemRelay};
use craft_live::{Access, SERVICE_UID};
use craft_live_worker::{Clock, Flow, Nextcloud, QUIET_MS, Room, RoomFiles, Secret};
use gridcraft_core::{CellRef, Value};
use gridcraft_engine::{Session, io};
use gridcraft_live::{BaseFile, GridLive};
use gridcraft_model::{Cell, Comment, Workbook};
use serde_json::{Value as Json, json};
use service::GridService;
use sha2::Digest;

const FILE: &str = "book.xlsx";
const NC_ROOM: &str = "dev:42:7";
const TOKEN: &str = "grantTokenAbc123";
const PREFIX: &str = "/index.php/apps/craft_office/api/v1";

#[derive(Default)]
struct NcState {
    file: Vec<u8>,
    etag: String,
    base: Vec<u8>,
    puts: usize,
}

type Nc = Arc<Mutex<NcState>>;

fn reply(status: StatusCode, headers: &[(&'static str, String)], body: Vec<u8>) -> Response {
    let mut r = (status, body).into_response();
    for (k, v) in headers {
        if let Ok(v) = HeaderValue::from_str(v) {
            r.headers_mut().insert(*k, v);
        }
    }
    r
}

async fn get_file(State(st): State<Nc>, Path(_room): Path<String>) -> Response {
    let s = st.lock().unwrap();
    reply(StatusCode::OK, &[("ETag", format!("\"{}\"", s.etag)), ("Content-Disposition", format!("attachment; filename=\"{FILE}\""))], s.file.clone())
}

async fn put_file(State(st): State<Nc>, headers: HeaderMap, Path(_room): Path<String>, body: Bytes) -> Response {
    let if_match = headers.get("If-Match").and_then(|v| v.to_str().ok()).unwrap_or("").trim_matches('"').to_owned();
    let mut s = st.lock().unwrap();
    if if_match != s.etag {
        return reply(StatusCode::PRECONDITION_FAILED, &[], Vec::new());
    }
    s.puts += 1;
    s.file = body.to_vec();
    s.etag = format!("etag-after-{}", s.puts);
    reply(StatusCode::OK, &[("Content-Type", "application/json".into())], json!({ "etag": s.etag }).to_string().into_bytes())
}

async fn get_base(State(st): State<Nc>, Path(_room): Path<String>) -> Response {
    let b = st.lock().unwrap().base.clone();
    let sha: String = sha2::Sha256::digest(&b).iter().map(|x| format!("{x:02x}")).collect();
    reply(StatusCode::OK, &[("X-Craft-Base-Sha256", sha)], b)
}

async fn ok(Path(_room): Path<(String, String)>) -> Response {
    reply(StatusCode::OK, &[], Vec::new())
}

async fn fake_nextcloud(file: Vec<u8>) -> (String, Nc) {
    let st: Nc = Arc::new(Mutex::new(NcState { base: file.clone(), file, etag: "etag-0".into(), puts: 0 }));
    let app = Router::new()
        .route(&format!("{PREFIX}/file/{{room}}"), get(get_file).put(put_file))
        .route(&format!("{PREFIX}/base/{{room}}"), get(get_base))
        .route(&format!("{PREFIX}/room/{{room}}/{{what}}"), post(ok))
        .with_state(st.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), st)
}

struct TestClock(AtomicU64);

impl Clock for TestClock {
    fn now_ms(&self) -> u64 {
        self.0.load(Ordering::SeqCst)
    }
    fn unix_ms(&self) -> i64 {
        1_795_269_780_000 + i64::try_from(self.now_ms()).unwrap()
    }
}

struct World {
    nc: Nc,
    clock: Arc<TestClock>,
    room: Room<MemHub, GridService>,
    session: Session,
    live: GridLive<MemHub>,
}

fn base_bytes() -> Vec<u8> {
    let mut wb = Workbook::new();
    if let Some(s) = wb.sheet_mut(0) {
        for r in 0..4u32 {
            s.set_cell(CellRef::new(r, 0), Cell::value(Value::Number(f64::from(r + 1))));
        }
    }
    io::save_bytes(&wb, FILE).unwrap()
}

/// The comment the file holds at `cell` of the first sheet.
fn comment_in(bytes: &[u8], cell: &str) -> Option<Comment> {
    let (wb, _) = io::open_bytes(FILE, bytes).expect("the saved file opens");
    let at = CellRef::parse(cell).expect("a cell");
    wb.sheet(0).and_then(|s| s.comments.get(&at).cloned())
}

impl World {
    async fn new(bytes: Vec<u8>) -> World {
        let (base, nc) = fake_nextcloud(bytes.clone()).await;
        let secret = Secret::new("CRAFT_WORKER_SECRET", Some(&"w".repeat(64))).expect("secret");
        let client = Nextcloud::new(&base, Arc::new(secret)).expect("client");
        let (tx, rx) = tokio::sync::watch::channel(TOKEN.to_owned());
        std::mem::forget(tx);
        let files = RoomFiles::new(Arc::new(client), NC_ROOM.to_owned(), rx);
        let relay = MemRelay::with_steps();
        let clock = Arc::new(TestClock(AtomicU64::new(0)));
        let c = clock.clone();
        relay.set_clock(move || c.now_ms() as f64);
        let hub = relay.connect_with_caps(SERVICE_UID, "Document service", true, &["step"]);
        let room = Room::open_with(Arc::new(GridService), hub, files, clock.clone()).await.expect("room opens");
        let mut session = Session::new();
        let hub = relay.connect_with_caps("alice", "alice", true, &["steps"]);
        let b = BaseFile { bytes: &bytes, name: FILE, expected_sha256: None };
        let mut live = GridLive::start(hub, &format!("doc:{NC_ROOM}"), &b, Access::Edit, "alice", &mut session).expect("editor starts");
        let c = clock.clone();
        live.set_clock(Box::new(move || c.now_ms() as f64));
        let mut w = World { nc, clock, room, session, live };
        for _ in 0..10 {
            w.tick(200).await;
        }
        assert!(w.live.editable(), "the editor is live");
        assert_eq!(w.live.steps_refusal(), None, "steps are on");
        w
    }

    async fn tick(&mut self, ms: u64) {
        self.clock.0.fetch_add(ms, Ordering::SeqCst);
        self.live.pump(&mut self.session);
        assert_eq!(self.room.step().await, Flow::Continue, "the room stays open");
        self.live.pump(&mut self.session);
    }

    /// Run `id` as the editor and let its step go through (never a manual save).
    async fn run(&mut self, id: &str, params: Json) {
        self.live.run(&mut self.session, id, params).unwrap_or_else(|e| panic!("{id}: {e}"));
        for _ in 0..20 {
            self.tick(50).await;
        }
    }

    /// Wait up to the quiet period plus 20 s for a new write; the file Nextcloud holds then.
    async fn saved_after(&mut self, puts_before: usize, what: &str) -> Vec<u8> {
        let mut waited = 0;
        while waited < QUIET_MS + 20_000 {
            self.tick(1_000).await;
            waited += 1_000;
            if self.nc.lock().unwrap().puts > puts_before {
                self.tick(1_000).await;
                return self.nc.lock().unwrap().file.clone();
            }
        }
        panic!("{what}: the worker never saved the change on its own (no write in {} s)", waited / 1000);
    }

    fn puts(&self) -> usize {
        self.nc.lock().unwrap().puts
    }
}

#[tokio::test]
async fn every_comment_and_note_change_is_saved_without_a_manual_save() {
    let mut w = World::new(base_bytes()).await;

    let p = w.puts();
    w.run("review.newComment", json!({"cell": "A1", "text": "first note", "author": "Ann"})).await;
    let saved = w.saved_after(p, "new comment").await;
    let c = comment_in(&saved, "A1").expect("the comment is in the file");
    assert!(c.text.contains("first note"), "{c:?}");

    let p = w.puts();
    w.run("review.replyComment", json!({"cell": "A1", "text": "a reply", "author": "Bob"})).await;
    let saved = w.saved_after(p, "reply").await;
    let c = comment_in(&saved, "A1").expect("the comment is in the file");
    assert!(c.replies.iter().any(|(_, t)| t.contains("a reply")), "reply in the file: {c:?}");

    // Writing on a cell that has a comment edits it.
    let p = w.puts();
    w.run("review.newComment", json!({"cell": "A1", "text": "first note, edited"})).await;
    let saved = w.saved_after(p, "edit").await;
    let c = comment_in(&saved, "A1").expect("the comment is in the file");
    assert!(c.text.contains("first note, edited"), "edit in the file: {c:?}");
    assert!(c.replies.iter().any(|(_, t)| t.contains("a reply")), "the reply stays: {c:?}");

    let p = w.puts();
    w.run("review.resolveComment", json!({"cell": "A1", "resolved": true})).await;
    let saved = w.saved_after(p, "resolve").await;
    assert!(comment_in(&saved, "A1").expect("the comment is in the file").resolved, "resolved in the file");

    // A legacy note on another cell.
    let p = w.puts();
    w.run("review.newNote", json!({"cell": "B2", "text": "a note"})).await;
    let saved = w.saved_after(p, "note").await;
    assert!(comment_in(&saved, "B2").is_some_and(|c| c.text.contains("a note")), "note in the file");

    let p = w.puts();
    w.run("review.deleteComment", json!({"cell": "A1"})).await;
    let saved = w.saved_after(p, "delete").await;
    assert!(comment_in(&saved, "A1").is_none(), "deleted in the file");
    assert!(comment_in(&saved, "B2").is_some(), "the other note stays");
}
