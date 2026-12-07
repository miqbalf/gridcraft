//! The live co-editing interface: another editor's selection, the command gate, the status line,
//! and the cell editor that stays on its row while rows move under it.
//!
//! Alice is the window under test; Bob is a plain session in the same in-memory room whom the
//! test drives by hand.

use std::sync::Arc;

use craft_collab::{ClientMsg, Hub};
use craft_live::Access;
use craft_live::testing::{MemRelay, ROOM};
use egui::{Color32, Context, RawInput, Rect, Shape, pos2, vec2};
use egui_kittest::kittest::{NodeT as _, Queryable as _};
use gridcraft_engine::core::{CellRef, Value};
use gridcraft_engine::model::{Cell, Sheet, Workbook};
use gridcraft_engine::{Session, io};
use gridcraft_live::{BaseFile, GridLive};
use gridcraft_ui_egui::live::DynHub;
use gridcraft_ui_egui::{Services, SheetApp, theme};
use serde_json::json;

const FILE: &str = "book.xlsx";

fn a1(s: &str) -> CellRef {
    gridcraft_engine::core::RangeRef::parse(s).map(|r| r.start).expect("a cell")
}

/// Two sheets; column A holds 1..8 on the first.
fn base_bytes() -> Vec<u8> {
    let mut wb = Workbook::new();
    if wb.sheets.len() < 2 {
        let name = wb.next_sheet_name();
        wb.sheets.push(Arc::new(Sheet::new(name)));
    }
    if let Some(s) = wb.sheet_mut(0) {
        for r in 0..8u32 {
            s.set_cell(CellRef::new(r, 0), Cell::value(Value::Number(f64::from(r + 1))));
        }
    }
    io::save_bytes(&wb, FILE).expect("base saves")
}

/// The other editor: an engine session on a plain in-memory hub.
struct Bob {
    session: Session,
    live: GridLive<craft_live::testing::MemHub>,
}

impl Bob {
    fn pump(&mut self) {
        self.live.pump(&mut self.session);
        self.live.send_selection(&self.session);
    }

    fn run(&mut self, id: &str, params: serde_json::Value) {
        self.live.run(&mut self.session, id, params).expect("bob's command runs");
    }

    fn select(&mut self, range: &str, active: &str) {
        self.session.run("selection.set", json!({"range": range, "active": active})).expect("selects");
    }
}

/// Alice's hub, noting the rooms she told the relay she left.
struct Spy {
    inner: craft_live::testing::MemHub,
    left: Arc<std::sync::Mutex<Vec<String>>>,
}

impl Hub for Spy {
    fn send(&mut self, msg: ClientMsg) -> craft_collab::Result<()> {
        if let ClientMsg::Leave { doc } = &msg {
            self.left.lock().expect("lock").push(doc.clone());
        }
        self.inner.send(msg)
    }

    fn poll(&mut self) -> Vec<craft_collab::ServerMsg> {
        self.inner.poll()
    }

    fn connected(&self) -> bool {
        self.inner.connected()
    }

    fn set_space(&mut self, space: u32) {
        self.inner.set_space(space);
    }
}

struct Rig {
    left: Arc<std::sync::Mutex<Vec<String>>>,
    /// Alice's link, for the relay's link controls.
    alice: craft_live::testing::MemHub,
    relay: MemRelay,
    bytes: Vec<u8>,
    bob: Bob,
}

fn join(relay: &MemRelay, bytes: &[u8], uid: &str, name: &str, access: Access) -> (Session, GridLive<craft_live::testing::MemHub>) {
    let hub = relay.connect(uid, name, access == Access::Edit);
    let mut session = Session::new();
    let base = BaseFile { bytes, name: FILE, expected_sha256: None };
    let live = GridLive::start(hub, ROOM, &base, access, uid, &mut session).expect("starts");
    (session, live)
}

/// Alice's window, joined to the room; Bob is already in it.
fn rig(alice_access: Access) -> (Rig, SheetApp) {
    rig_with(alice_access, Services::default())
}

/// The same, with the host's services.
fn rig_with(alice_access: Access, services: Services) -> (Rig, SheetApp) {
    let relay = MemRelay::new();
    let bytes = base_bytes();
    let (session, live) = join(&relay, &bytes, "bob", "Bob", Access::Edit);
    let mut t = 0.0;
    let mut bob = Bob { session, live };
    bob.live.set_clock(Box::new(move || {
        t += 1000.0;
        t
    }));
    // Alice joins through a boxed hub, as a host picking its transport at run time does.
    let hub = relay.connect("alice", "Alice", alice_access == Access::Edit);
    let alice = hub.clone();
    let mut session = Session::new();
    let base = BaseFile { bytes: &bytes, name: FILE, expected_sha256: None };
    let left = Arc::new(std::sync::Mutex::new(Vec::new()));
    let hub = Spy { inner: hub, left: Arc::clone(&left) };
    let live = GridLive::start(DynHub(Box::new(hub)), ROOM, &base, alice_access, "alice", &mut session).expect("starts");
    let app = crate::common::prepare(SheetApp::new(session, Services { live: Some(live), ..services }));
    (Rig { left, alice, relay, bytes, bob }, app)
}

type Harness = crate::common::Harness;

fn harness(app: SheetApp) -> Harness {
    crate::common::harness_with(crate::common::builder().with_size(vec2(1200.0, 800.0)), app, 3)
}

/// Lets both windows take in everything in flight.
fn settle(rig: &mut Rig, h: &mut Harness) {
    let mut quiet = 0;
    for _ in 0..80 {
        rig.bob.pump();
        h.step();
        if rig.relay.quiet() {
            quiet += 1;
            if quiet >= 3 {
                return;
            }
        } else {
            quiet = 0;
        }
    }
}

fn value(app: &SheetApp, sheet: usize, cell: &str) -> Value {
    app.session.active().and_then(|d| d.wb.sheet(sheet)).and_then(|s| s.cell(a1(cell))).map(|c| c.value.clone()).unwrap_or(Value::Empty)
}

fn bob_value(rig: &Rig, cell: &str) -> Value {
    rig.bob.session.active().and_then(|d| d.wb.sheet(0)).and_then(|s| s.cell(a1(cell))).map(|c| c.value.clone()).unwrap_or(Value::Empty)
}

fn notice_text(app: &SheetApp) -> String {
    app.notice.as_ref().map(|n| n.text.clone()).unwrap_or_default()
}

// --- presence drawing ---------------------------------------------------------------------

#[test]
fn remote_selection_is_drawn_with_a_named_accessibility_node() {
    let (mut rig, app) = rig(Access::Edit);
    let mut h = harness(app);
    rig.bob.select("B3:D9", "B3");
    settle(&mut rig, &mut h);
    h.get_by_label("Bob's selection, B3:D9 on Sheet1");
}

fn frame(ctx: &Context, app: &mut SheetApp) -> egui::FullOutput {
    let mut output =
        ctx.run_ui(RawInput { screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1200.0, 800.0))), ..Default::default() }, |ui| {
            let ctx = ui.ctx().clone();
            app.logic(&ctx);
            app.ui(ui);
        });
    output.textures_delta.clear();
    output
}

/// Runs plain frames (no harness), pumping Bob between them.
fn frames(rig: &mut Rig, ctx: &Context, app: &mut SheetApp) -> egui::FullOutput {
    let mut last = frame(ctx, app);
    for _ in 0..40 {
        rig.bob.pump();
        last = frame(ctx, app);
    }
    last
}

#[test]
fn badge_and_outline_share_a_colour() {
    let (mut rig, mut app) = rig(Access::Edit);
    let carol = {
        let (session, live) = join(&rig.relay, &rig.bytes, "carol", "Carol", Access::Edit);
        Bob { session, live }
    };
    let mut carol = carol;
    let ctx = Context::default();
    theme::apply(&ctx, false);
    rig.bob.select("B3", "B3");
    carol.select("D5", "D5");
    let mut out = frame(&ctx, &mut app);
    for _ in 0..40 {
        rig.bob.pump();
        carol.pump();
        out = frame(&ctx, &mut app);
    }
    let mut outlines: Vec<Color32> = Vec::new();
    let mut badges: Vec<Color32> = Vec::new();
    for clipped in &out.shapes {
        if let Shape::Rect(r) = &clipped.shape {
            if r.fill == Color32::TRANSPARENT && r.stroke.width == 2.0 {
                outlines.push(r.stroke.color);
            }
            if r.fill != Color32::TRANSPARENT && r.rect.width() == 24.0 && r.rect.height() == 24.0 {
                badges.push(r.fill);
            }
        }
    }
    let live = app.live().expect("live");
    assert_eq!(live.peers().len(), 2, "both other editors are here");
    for colour in live.colours() {
        assert!(outlines.contains(&colour), "an outline is drawn in {colour:?}: {outlines:?}");
        assert!(badges.contains(&colour), "a badge is drawn in {colour:?}: {badges:?}");
    }
}

#[test]
fn peer_on_another_sheet_shows_a_tab_dot() {
    let (mut rig, mut app) = rig(Access::Edit);
    let ctx = Context::default();
    theme::apply(&ctx, false);
    let dots =
        |out: &egui::FullOutput, colour: Color32| out.shapes.iter().filter(|s| matches!(&s.shape, Shape::Circle(c) if c.fill == colour)).count();
    frames(&mut rig, &ctx, &mut app);
    rig.bob.select("B3", "B3");
    let out = frames(&mut rig, &ctx, &mut app);
    let colour = app.live().expect("live").colours()[0];
    let same_sheet = dots(&out, colour);
    rig.bob.session.run("sheet.activate", json!({"sheet": 1})).expect("sheet");
    rig.bob.select("C2", "C2");
    let out = frames(&mut rig, &ctx, &mut app);
    assert!(dots(&out, colour) > same_sheet, "a dot on the other sheet's tab ({} vs {same_sheet})", dots(&out, colour));
}

#[test]
fn clicking_a_badge_jumps_to_the_peer_cell() {
    let (mut rig, app) = rig(Access::Edit);
    let mut h = harness(app);
    rig.bob.select("D9", "D9");
    settle(&mut rig, &mut h);
    assert_ne!(h.state().session.active().expect("doc").selection.active, a1("D9"));
    h.get_by_label("Bob").click();
    h.run_steps(3);
    assert_eq!(h.state().session.active().expect("doc").selection.active, a1("D9"));
}

#[test]
fn viewer_is_labelled_viewing() {
    // Bob only reads: Alice's presence bar says so (the roster has no access, so the host says).
    let (mut rig, app) = rig(Access::Edit);
    let mut h = harness(app);
    settle(&mut rig, &mut h);
    let id = h.state().live().expect("live").peers()[0].id.clone();
    h.state_mut().live_mut().expect("live").set_viewers([id]);
    settle(&mut rig, &mut h);
    h.get_by_label("Bob (viewing)");
    // And a window that only reads says so about itself.
    let (mut rig, app) = rig_viewer();
    let mut h = harness(app);
    settle(&mut rig, &mut h);
    h.get_by_label("Viewing only");
}

#[test]
fn a_peer_the_relay_says_only_views_is_labelled_viewing() {
    // Carol joins read-only. The relay's roster now says so (craft-live `Peer.access`), so Alice's
    // presence bar labels her "viewing" with no hint from the host.
    let (mut rig, app) = rig(Access::Edit);
    let (mut carol_session, mut carol) = join(&rig.relay, &rig.bytes, "carol", "Carol", Access::Read);
    let mut h = harness(app);
    for _ in 0..4 {
        let _ = carol.pump(&mut carol_session);
        settle(&mut rig, &mut h);
    }
    let live = h.state().live().expect("live");
    let carol_id = live.peers().iter().find(|p| p.display == "Carol").map(|p| p.id.clone()).expect("Carol is in the roster");
    assert!(live.is_viewer(&carol_id), "the roster's access marks Carol as viewing");
    h.get_by_label("Carol (viewing)");
    // Bob edits: no label.
    h.get_by_label("Bob");
}

#[test]
fn ui_inspect_reports_the_live_session() {
    // A browser test reads presence, the info bar and waiting copies through `ui.inspect`.
    let (mut rig, app) = rig(Access::Edit);
    let mut h = harness(app);
    rig.bob.select("D9:E10", "D9");
    settle(&mut rig, &mut h);
    let ctx = h.ctx.clone();
    let r = gridcraft_ui_egui::control::inspect(h.state(), &ctx);
    let live = &r["live"];
    assert!(live["status"].as_str().is_some_and(|s| s.starts_with("Live")), "status: {live}");
    assert_eq!(live["readOnly"], json!(false));
    assert_eq!(live["peers"][0]["display"], json!("Bob"), "{live}");
    assert_eq!(live["peers"][0]["cell"], json!("D9"), "{live}");
    assert_eq!(live["peers"][0]["ranges"], json!(["D9:E10"]), "{live}");
    assert_eq!(live["peers"][0]["viewing"], json!(false));
    assert_eq!(live["copiesWaiting"], json!(0));
    assert!(r.get("notice").is_some(), "the info bar is reported (null when empty)");
    // A window that is not live says so.
    let plain = gridcraft_ui_egui::control::inspect(&crate::common::prepare(SheetApp::new(Session::new(), Services::default())), &ctx);
    assert!(plain["live"].is_null());
}

fn rig_viewer() -> (Rig, SheetApp) {
    rig(Access::Read)
}

// --- the command gate and the status line ---------------------------------------------------

#[test]
fn gated_command_is_greyed_with_the_reason() {
    let (mut rig, app) = rig(Access::Edit);
    let mut h = harness(app);
    h.state_mut().ui.ribbon_tab = "Data".into();
    settle(&mut rig, &mut h);
    assert!(h.state().live_gates("data.subtotal"), "the gate refuses it");
    let button = h.get_by_label("Subtotal");
    assert!(button.accesskit_node().is_disabled(), "greyed");
    // A command the session shares stays enabled.
    h.state_mut().ui.ribbon_tab = "Home".into();
    settle(&mut rig, &mut h);
    assert!(!h.get_by_label("Paste").accesskit_node().is_disabled());
    // The reason shows as the tooltip of the greyed button.
    h.state_mut().ui.ribbon_tab = "Data".into();
    settle(&mut rig, &mut h);
    h.get_by_label("Subtotal").hover();
    for _ in 0..6 {
        h.step();
    }
    h.get_by_label_contains(gridcraft_live::NOT_YET_TEXT);
    // A Data command the session shares (G0) is not greyed.
    assert!(!h.state().live_gates("data.removeDuplicates"));
    assert!(!h.get_by_label("Remove Duplicates").accesskit_node().is_disabled());
    // The refusal says why.
    let err = h.state_mut().run("data.subtotal", json!({})).expect_err("refused");
    assert!(err.contains(gridcraft_live::NOT_YET_TEXT), "{err}");
}

#[test]
fn read_only_blocks_typing_and_says_so() {
    let (mut rig, app) = rig(Access::Read);
    let mut h = harness(app);
    settle(&mut rig, &mut h);
    h.state_mut().begin_edit(Some("typed".into()), false);
    assert!(h.state().editor.is_none(), "no entry is opened");
    let said = h.state().message.as_ref().map(|(_, m)| m.clone()).unwrap_or_default();
    assert!(said.to_lowercase().contains("read"), "{said}");
    let err = h.state_mut().run("cell.set", json!({"cell": "B2", "input": "9"})).expect_err("refused");
    assert!(err.to_lowercase().contains("read"), "{err}");
    assert_eq!(value(h.state(), 0, "B2"), Value::Empty);
}

#[test]
fn status_line_names_the_lock_holder_while_waiting() {
    let (mut rig, app) = rig(Access::Edit);
    let mut h = harness(app);
    settle(&mut rig, &mut h);
    // A third window holds the structure lock and never lets go.
    let mut holder = rig.relay.connect("dan", "Dan", true);
    holder.send(ClientMsg::Lock { doc: ROOM.into(), scope: "grid/struct".into(), kind: None, slow: false }).expect("sends");
    settle(&mut rig, &mut h);
    h.state_mut().run("home.insertRows", json!({"rows": "2:2"})).expect("queued behind the lock");
    settle(&mut rig, &mut h);
    h.get_by_label_contains("Waiting for Dan");
}

// --- the cell editor stays on its row ---------------------------------------------------------

fn start_editing(h: &mut Harness, cell: &str, text: &str) {
    h.state_mut().run("selection.set", json!({"cell": cell})).expect("selects");
    h.state_mut().begin_edit(Some(text.into()), false);
    assert!(h.state().editor.is_some(), "the editor opened");
}

#[test]
fn open_editor_keeps_its_draft_through_a_remote_change_elsewhere() {
    let (mut rig, app) = rig(Access::Edit);
    let mut h = harness(app);
    settle(&mut rig, &mut h);
    start_editing(&mut h, "B6", "hello");
    rig.bob.run("cell.set", json!({"cell": "C2", "input": "7"}));
    settle(&mut rig, &mut h);
    let ed = h.state().editor.as_ref().expect("still open");
    assert_eq!((ed.cell, ed.text.as_str()), (a1("B6"), "hello"));
    assert!(h.state_mut().commit_edit(0, 0, false, false));
    settle(&mut rig, &mut h);
    assert_eq!(value(h.state(), 0, "B6"), Value::Text("hello".into()));
    assert_eq!(bob_value(&rig, "B6"), Value::Text("hello".into()));
}

#[test]
fn open_editor_follows_its_row_through_a_remote_insert() {
    // The answer to the spec's open question: the editor moves with its row, and Enter commits
    // to the moved cell (as Google Sheets does), not to the cell now at the old position.
    let (mut rig, app) = rig(Access::Edit);
    let mut h = harness(app);
    settle(&mut rig, &mut h);
    start_editing(&mut h, "B6", "hello");
    rig.bob.run("home.insertRows", json!({"rows": "2:2"}));
    settle(&mut rig, &mut h);
    assert_eq!(h.state().editor.as_ref().expect("still open").cell, a1("B7"), "the editor moved down with its row");
    assert!(h.state_mut().commit_edit(0, 0, false, false));
    settle(&mut rig, &mut h);
    for (what, v) in [("alice", value(h.state(), 0, "B7")), ("bob", bob_value(&rig, "B7"))] {
        assert_eq!(v, Value::Text("hello".into()), "{what}: committed to the moved cell");
    }
    assert_eq!(value(h.state(), 0, "B6"), Value::Empty, "nothing landed in the old position");
}

#[test]
fn open_editor_follows_its_row_through_a_remote_delete_above() {
    let (mut rig, app) = rig(Access::Edit);
    let mut h = harness(app);
    settle(&mut rig, &mut h);
    start_editing(&mut h, "B6", "hello");
    rig.bob.run("home.deleteRows", json!({"rows": "2:3"}));
    settle(&mut rig, &mut h);
    assert_eq!(h.state().editor.as_ref().expect("still open").cell, a1("B4"), "the editor moved up with its row");
    assert!(h.state_mut().commit_edit(0, 0, false, false));
    settle(&mut rig, &mut h);
    assert_eq!(value(h.state(), 0, "B4"), Value::Text("hello".into()));
    assert_eq!(bob_value(&rig, "B4"), Value::Text("hello".into()));
}

#[test]
fn deleting_the_editors_own_row_closes_it_and_keeps_the_text_in_a_notice() {
    let (mut rig, app) = rig(Access::Edit);
    let mut h = harness(app);
    settle(&mut rig, &mut h);
    start_editing(&mut h, "B6", "my precious entry");
    rig.bob.run("home.deleteRows", json!({"rows": "6:6"}));
    settle(&mut rig, &mut h);
    assert!(h.state().editor.is_none(), "the editor closed");
    let told = notice_text(h.state());
    assert!(told.contains("my precious entry"), "the typed text is not lost: {told:?}");
    assert_eq!(value(h.state(), 0, "B6"), Value::Empty, "it was not written into the neighbour that took the row's place");
}

#[test]
fn a_formula_in_an_open_editor_is_read_at_commit_against_the_current_grid() {
    let (mut rig, app) = rig(Access::Edit);
    let mut h = harness(app);
    settle(&mut rig, &mut h);
    start_editing(&mut h, "B6", "=A8");
    rig.bob.run("home.insertRows", json!({"rows": "2:2"}));
    settle(&mut rig, &mut h);
    assert!(h.state_mut().commit_edit(0, 0, false, false));
    settle(&mut rig, &mut h);
    // A8 is now the old A7 (7), because a row went in above it: the text was read when entered.
    assert_eq!(value(h.state(), 0, "B7"), Value::Number(7.0));
    assert_eq!(bob_value(&rig, "B7"), Value::Number(7.0));
}

#[test]
fn a_session_attached_after_construction_edits_live() {
    let relay = MemRelay::new();
    let bytes = base_bytes();
    let (session, live) = join(&relay, &bytes, "bob", "Bob", Access::Edit);
    let bob = Bob { session, live };
    let hub = relay.connect("alice", "Alice", true);
    let alice = hub.clone();
    let mut session = Session::new();
    let base = BaseFile { bytes: &bytes, name: FILE, expected_sha256: None };
    let live = GridLive::start(DynHub(Box::new(hub)), ROOM, &base, Access::Edit, "alice", &mut session).expect("starts");
    // The window is built first, with no session, then the host attaches it.
    let mut app = crate::common::prepare(SheetApp::new(session, Services::default()));
    assert!(app.live().is_none());
    app.attach_live(live).expect("attaches");
    let second = {
        let hub = relay.connect("zed", "Zed", true);
        let mut s = Session::new();
        GridLive::start(DynHub(Box::new(hub)), ROOM, &base, Access::Edit, "zed", &mut s).expect("starts")
    };
    assert!(app.attach_live(second).is_err(), "a second session is refused");
    let mut h = harness(app);
    let mut rig = Rig { left: Arc::default(), alice, relay, bytes, bob };
    settle(&mut rig, &mut h);
    h.state_mut().run("cell.set", json!({"cell": "B2", "input": "5"})).expect("runs through the session");
    settle(&mut rig, &mut h);
    assert_eq!(bob_value(&rig, "B2"), Value::Number(5.0), "the change reached the other editor");
}

#[test]
fn a_dropdown_whose_label_clashes_with_a_refused_command_stays_enabled() {
    // "Clear" is also the label of `data.clearFilter` (refused), but Home's Clear menu holds
    // commands the session shares.
    let (mut rig, app) = rig(Access::Edit);
    let mut h = harness(app);
    settle(&mut rig, &mut h);
    assert!(!h.get_by_label("Clear").accesskit_node().is_disabled());
}

#[test]
fn typing_in_another_workbook_is_not_written_into_the_live_one() {
    let (mut rig, app) = rig(Access::Edit);
    let mut h = harness(app);
    settle(&mut rig, &mut h);
    let live_doc = h.state().session.active().expect("doc").uid;
    h.state_mut().run("file.new", json!({})).expect("a second workbook opens");
    assert_ne!(h.state().session.active().expect("doc").uid, live_doc, "the new workbook is active");
    h.state_mut().run("selection.set", json!({"cell": "C3"})).expect("selects");
    h.state_mut().begin_edit(Some("private".into()), false);
    assert!(h.state_mut().commit_edit(0, 0, false, false));
    settle(&mut rig, &mut h);
    let active = h.state().session.active().expect("doc");
    assert_ne!(active.uid, live_doc, "still in the second workbook");
    assert_eq!(
        active.wb.sheet(0).and_then(|s| s.cell(a1("C3"))).map(|c| c.value.clone()),
        Some(Value::Text("private".into())),
        "it went into its own workbook"
    );
    assert_eq!(bob_value(&rig, "C3"), Value::Empty, "nothing reached the other editor");
    let live = h.state().session.documents().iter().find(|d| d.uid == live_doc).expect("live doc");
    assert_eq!(live.wb.sheet(0).and_then(|s| s.cell(a1("C3"))).map(|c| c.value.clone()), None, "and the live workbook is untouched");
}

#[test]
fn closing_the_live_workbook_ends_the_session_and_the_window_stays_usable() {
    let (mut rig, app) = rig(Access::Edit);
    let mut h = harness(app);
    settle(&mut rig, &mut h);
    h.state_mut().run("file.close", json!({"force": true})).expect("closes");
    settle(&mut rig, &mut h);
    assert!(h.state().live().is_none(), "the session ended with its workbook");
    assert!(notice_text(h.state()).to_lowercase().contains("live editing ended"), "{:?}", notice_text(h.state()));
    assert_eq!(h.state().session.live_undo_doc(), None, "the engine's hooks came off");
    h.state_mut().run("cell.set", json!({"cell": "A1", "input": "x"})).expect("the window still edits");
}

#[test]
fn a_deleted_row_draft_is_kept_whatever_else_the_room_says() {
    let (mut rig, app) = rig(Access::Edit);
    let mut h = harness(app);
    settle(&mut rig, &mut h);
    start_editing(&mut h, "B6", "short draft");
    rig.bob.run("home.deleteRows", json!({"rows": "6:6"}));
    // Another notice arrives in the same and in later frames.
    h.state_mut().live_mut().expect("live").live_mut().core_mut().push_notice("Something else happened".into());
    settle(&mut rig, &mut h);
    h.state_mut().live_mut().expect("live").live_mut().core_mut().push_notice("And again".into());
    settle(&mut rig, &mut h);
    let said = h.state().message.as_ref().map(|(_, m)| m.clone()).unwrap_or_default();
    assert!(said.contains("short draft"), "the entry stays in the message box until it is closed: {said:?}");
}

#[test]
fn notices_from_one_pump_are_all_shown_one_after_the_other() {
    let (mut rig, app) = rig(Access::Edit);
    let mut h = harness(app);
    settle(&mut rig, &mut h);
    let live = h.state_mut().live_mut().expect("live").live_mut();
    live.core_mut().push_notice("First thing".into());
    live.core_mut().push_notice("Second thing".into());
    settle(&mut rig, &mut h);
    assert!(notice_text(h.state()).contains("First thing"), "{:?}", notice_text(h.state()));
    h.state_mut().notice = None;
    settle(&mut rig, &mut h);
    assert!(notice_text(h.state()).contains("Second thing"), "{:?}", notice_text(h.state()));
}

#[test]
fn a_session_started_on_another_engine_session_is_refused() {
    let relay = MemRelay::new();
    let bytes = base_bytes();
    // Started on a scratch session, then handed to a window that has another one.
    let hub = relay.connect("alice", "Alice", true);
    let mut scratch = Session::new();
    let base = BaseFile { bytes: &bytes, name: FILE, expected_sha256: None };
    let live = GridLive::start(DynHub(Box::new(hub)), ROOM, &base, Access::Edit, "alice", &mut scratch).expect("starts");
    let mut own = Session::new();
    own.new_workbook();
    let mut app = crate::common::prepare(SheetApp::new(own, Services::default()));
    assert!(app.attach_live(live).is_err(), "no edit hook on this window's session");
    assert!(app.live().is_none());
    // The same through the constructor: refused with a message, not dropped silently.
    let hub = relay.connect("alice2", "Alice", true);
    let mut scratch = Session::new();
    let live = GridLive::start(DynHub(Box::new(hub)), ROOM, &base, Access::Edit, "alice2", &mut scratch).expect("starts");
    let mut own = Session::new();
    own.new_workbook();
    let app = crate::common::prepare(SheetApp::new(own, Services { live: Some(live), ..Default::default() }));
    assert!(app.live().is_none());
    // Told on the first frame, in the language the window has by then (the preferences load after
    // construction).
    assert!(app.message.is_none(), "not before the language is known");
    let mut h = harness(app);
    h.step();
    assert!(h.state().message.as_ref().is_some_and(|(_, m)| m.contains("not started")), "{:?}", h.state().message);
}

/// Hovers the control and returns whether the refusal reason shows as its tooltip.
fn hover_shows_reason(h: &mut Harness, label: &str) -> bool {
    h.get_by_label(label).hover();
    for _ in 0..6 {
        h.step();
    }
    h.query_by_label_contains(gridcraft_live::NOT_YET_TEXT).is_some()
}

#[test]
fn a_refused_split_button_and_gallery_are_greyed_with_the_reason() {
    let (mut rig, app) = rig(Access::Edit);
    let mut h = harness(app);
    settle(&mut rig, &mut h);
    // The main part of the Merge & Center split button, gated by its command id.
    assert!(h.state().live_gates("home.mergeCenter"), "the gate refuses it");
    let merge = h.get_all_by_label("Merge & Center").next().expect("the control exists");
    assert!(merge.accesskit_node().is_disabled(), "the split button is greyed");
    assert!(hover_shows_reason(&mut h, "Merge & Center"), "its reason shows on hover");
    // A gallery whose items carry no command of their own.
    h.state_mut().ui.ribbon_tab = "Insert".into();
    settle(&mut rig, &mut h);
    assert!(h.state().live_gates("insert.shape"));
    assert!(h.get_by_label("Shapes").accesskit_node().is_disabled(), "the Shapes gallery is greyed");
    assert!(hover_shows_reason(&mut h, "Shapes"), "its reason shows on hover");
    // A control the session shares stays enabled.
    h.state_mut().ui.ribbon_tab = "Home".into();
    settle(&mut rig, &mut h);
    assert!(!h.get_by_label("Paste").accesskit_node().is_disabled());
}

#[test]
fn the_notice_queue_is_capped_and_its_count_stays_true() {
    let (mut rig, app) = rig(Access::Edit);
    let mut h = harness(app);
    settle(&mut rig, &mut h);
    let live = h.state_mut().live_mut().expect("live").live_mut();
    for i in 1..=30 {
        live.core_mut().push_notice(format!("Note number {i}."));
    }
    settle(&mut rig, &mut h);
    // 20 are kept, the oldest 10 went; one is on show and 19 wait.
    let shown = notice_text(h.state());
    assert!(shown.contains("Note number 11."), "{shown:?}");
    assert!(shown.contains("+19 more"), "{shown:?}");
    // Dismissing shows the next, and the count goes down with it.
    h.state_mut().notice = None;
    settle(&mut rig, &mut h);
    let shown = notice_text(h.state());
    assert!(shown.contains("Note number 12.") && shown.contains("+18 more"), "{shown:?}");
}

#[test]
fn ending_live_editing_leaves_the_room_by_name() {
    let (mut rig, app) = rig(Access::Edit);
    let mut h = harness(app);
    settle(&mut rig, &mut h);
    assert!(rig.left.lock().expect("lock").is_empty(), "still in the room");
    h.state_mut().run("file.close", json!({"force": true})).expect("closes");
    settle(&mut rig, &mut h);
    assert_eq!(*rig.left.lock().expect("lock"), vec![ROOM.to_owned()], "Alice told the relay she left, once");
}

/// Every dropdown, gallery and split button the ribbon draws, by tooltip.
fn ribbon_menu_tips() -> Vec<String> {
    let app = crate::common::prepare(SheetApp::new(Session::new(), Services::default()));
    let mut h = crate::common::harness_with(crate::common::builder().with_size(vec2(2600.0, 900.0)), app, 3);
    for tab in gridcraft_ui_egui::ribbon::TABS {
        h.state_mut().ui.ribbon_tab = (*tab).into();
        for _ in 0..4 {
            h.step();
        }
    }
    gridcraft_ui_egui::live::menu_tips_seen(&h.ctx)
}

#[test]
fn every_ribbon_dropdown_and_gallery_is_classified_for_the_live_gate() {
    let tips = ribbon_menu_tips();
    assert!(tips.len() > 30, "the walk found the ribbon's menus: {tips:?}");
    let unknown: Vec<&String> = tips.iter().filter(|t| gridcraft_ui_egui::live::menu_tip_class(t).is_none()).collect();
    assert!(
        unknown.is_empty(),
        "these controls open a popup the live gate does not know: add each to MENU_COMMANDS (its command is refused), \
         PER_ITEM_TIPS (menu_items greys its items) or OPEN_TIPS (it runs nothing refused): {unknown:#?}"
    );
}

#[test]
fn every_gate_table_entry_names_a_real_refused_command() {
    let (_rig, app) = rig(Access::Edit);
    let drawn = ribbon_menu_tips();
    for (tip, id) in gridcraft_ui_egui::live::menu_tables() {
        if let Some(id) = id {
            assert!(app.live_gates(id), "{tip}: {id} is not refused, so the entry greys a working control");
        }
        // Controls on contextual tabs (a chart or table selected) are not drawn in this walk.
        let contextual = ["Add Chart Element", "Change Chart Type"].contains(&tip);
        assert!(contextual || drawn.iter().any(|t| t == tip), "{tip}: no such control is drawn, the entry is stale");
    }
}

#[test]
fn the_remaining_galleries_and_one_sided_menus_are_greyed_or_left_usable_as_they_should() {
    let (mut rig, app) = rig(Access::Edit);
    let mut h = harness(app);
    h.state_mut().ui.ribbon_tab = "Insert".into();
    settle(&mut rig, &mut h);
    // Icons, an Equation and a chart gallery run refused commands.
    for label in ["Icons", "Pie or Doughnut", "Column or Bar"] {
        let found = h.query_all_by_label(label).next().map(|n| n.accesskit_node().is_disabled());
        assert!(found != Some(false), "{label} is greyed (or has no label of its own)");
    }
    assert!(h.get_by_label("Icons").accesskit_node().is_disabled());
    assert!(hover_shows_reason(&mut h, "Icons"));
    // Data Validation holds "Circle Invalid Data", which the session shares: the menu stays open.
    h.state_mut().ui.ribbon_tab = "Data".into();
    settle(&mut rig, &mut h);
    assert!(!h.get_by_label("Data Validation").accesskit_node().is_disabled());
    // Run Macro: the main part is refused, the arrow (the Macros dialog) is not.
    h.state_mut().ui.ribbon_tab = "Automate".into();
    settle(&mut rig, &mut h);
    assert!(h.get_by_label("Run Macro").accesskit_node().is_disabled(), "the main part is greyed");
    assert!(!h.get_by_label("Run Macro options").accesskit_node().is_disabled(), "the menu stays usable");
}

#[test]
fn a_key_tip_opens_the_symbol_gallery_while_live() {
    // Without live editing the key tip opens the Symbol gallery ...
    let mut h = harness(crate::common::prepare(SheetApp::new(Session::new(), Services::default())));
    h.state_mut().ui.ribbon_tab = "Insert".into();
    h.step();
    h.state_mut().ui.keytip_invoke_next = Some("insert.symbol");
    for _ in 0..4 {
        h.step();
    }
    assert!(h.query_by_label("\u{20ac}").is_some(), "the gallery opened");
    // ... and while editing live too: Insert Symbol writes a cell, which the session shares (G0).
    // (A greyed control's key tip shows the reason instead: `popup_command`. While live, no
    // gallery opened by a key tip runs a refused command any more.)
    let (mut rig, app) = rig(Access::Edit);
    let mut h = harness(app);
    h.state_mut().ui.ribbon_tab = "Insert".into();
    settle(&mut rig, &mut h);
    assert!(!h.state().live_gates("insert.symbol"));
    h.state_mut().ui.keytip_invoke_next = Some("insert.symbol");
    for _ in 0..4 {
        h.step();
    }
    assert!(h.query_by_label("\u{20ac}").is_some(), "the gallery opened");
    assert!(!notice_text(h.state()).contains(gridcraft_live::NOT_YET_TEXT), "{:?}", notice_text(h.state()));
}

// --- unmerged copies --------------------------------------------------------------------------

type Copies = std::rc::Rc<std::cell::RefCell<Vec<(String, Vec<u8>)>>>;

/// A host page that stores copies and answers each (`copy-N`), and a browser download.
fn copy_services() -> (Services, Copies, Copies) {
    let (posted, downloaded): (Copies, Copies) = Default::default();
    let (p, d) = (posted.clone(), downloaded.clone());
    let services = Services {
        save_copy: Some(Box::new(move |name: &str, bytes: &[u8]| {
            p.borrow_mut().push((name.to_owned(), bytes.to_vec()));
            Ok(Some(format!("copy-{}", p.borrow().len())))
        })),
        download_copy: Some(Box::new(move |name: &str, _mime: &str, bytes: &[u8]| {
            d.borrow_mut().push((name.to_owned(), bytes.to_vec()));
            Ok(())
        })),
        ..Default::default()
    };
    (services, posted, downloaded)
}

fn copy_value(copy: &(String, Vec<u8>), cell: &str) -> Value {
    let (wb, _) = io::open_bytes(&copy.0, &copy.1).expect("the copy opens");
    wb.sheet(0).and_then(|s| s.cell(a1(cell))).map(|c| c.value.clone()).unwrap_or(Value::Empty)
}

/// The person clicks the info bar's Save a copy.
fn save_a_copy(h: &mut Harness) {
    let action = h.state().notice.as_ref().and_then(|n| n.action.clone()).expect("the info bar offers the copy");
    h.state_mut().open_dialog(&action.1, json!({}));
}

/// Alice types while her link is down: the edit waits for the room.
fn type_offline(rig: &mut Rig, h: &mut Harness, text: &str) {
    rig.relay.drop_link(&rig.alice);
    h.step();
    h.state_mut().run("cell.set", json!({"cell": "E5", "input": text})).expect("typed");
    h.step();
}

#[test]
fn closing_the_live_workbook_with_offline_edits_hands_the_page_a_copy_kept_until_it_is_stored() {
    let (services, posted, _) = copy_services();
    let (mut rig, app) = rig_with(Access::Edit, services);
    let mut h = harness(app);
    settle(&mut rig, &mut h);
    type_offline(&mut rig, &mut h, "offline");
    assert!(h.state().live_unconfirmed(), "the edit is not in the room yet");
    h.state_mut().run("file.close", json!({"force": true})).expect("closes");
    h.step();
    h.state_mut().hand_over_copies(0.0);
    save_a_copy(&mut h);
    let copy = posted.borrow().first().cloned().expect("the page got the copy");
    assert!(copy.0.starts_with("book (unmerged "), "{}", copy.0);
    assert_eq!(copy_value(&copy, "E5"), Value::Text("offline".into()));
    assert!(h.state().copies_unsaved(), "kept until the page says it stored it");
    assert!(h.state_mut().copy_answered("copy-1", Ok(None)));
    assert!(!h.state().copies_unsaved(), "stored");
    assert!(notice_text(h.state()).contains("Saved a copy"), "{:?}", notice_text(h.state()));
}

#[test]
fn a_copy_the_page_could_not_store_waits_and_save_a_copy_downloads_it() {
    let (services, posted, downloaded) = copy_services();
    let (mut rig, app) = rig_with(Access::Edit, services);
    let mut h = harness(app);
    settle(&mut rig, &mut h);
    type_offline(&mut rig, &mut h, "offline");
    h.state_mut().run("file.close", json!({"force": true})).expect("closes");
    h.step();
    save_a_copy(&mut h);
    assert_eq!(posted.borrow().len(), 1);
    assert!(h.state_mut().copy_answered("copy-1", Err("quota".into())));
    assert!(h.state().copies_waiting(), "it waits again");
    let action = h.state().notice.as_ref().and_then(|n| n.action.clone()).expect("the info bar offers it");
    h.state_mut().hand_over_copies(0.0);
    assert_eq!(posted.borrow().len(), 1, "nothing goes to the page unasked");
    h.state_mut().open_dialog(&action.1, json!({}));
    let copy = downloaded.borrow().first().cloned().expect("downloaded");
    assert_eq!(copy_value(&copy, "E5"), Value::Text("offline".into()));
    assert!(!h.state().copies_unsaved());
}

#[test]
fn a_session_the_host_ends_keeps_the_edits_the_room_never_confirmed() {
    let (services, posted, _) = copy_services();
    let (mut rig, app) = rig_with(Access::Edit, services);
    let mut h = harness(app);
    settle(&mut rig, &mut h);
    type_offline(&mut rig, &mut h, "unsent");
    h.state_mut().end_live_for("Your access changed. Reopen the file.");
    h.step();
    assert!(!h.state().live_unconfirmed(), "a broken link's edits are the copy now");
    assert!(h.state().copies_unsaved(), "and the copy counts");
    save_a_copy(&mut h);
    let copy = posted.borrow().first().cloned().expect("the page got the copy");
    assert_eq!(copy_value(&copy, "E5"), Value::Text("unsent".into()));
}

#[test]
fn a_copy_the_page_never_answers_goes_back_to_the_download_list() {
    let (services, posted, downloaded) = copy_services();
    let (mut rig, app) = rig_with(Access::Edit, services);
    let mut h = harness(app);
    settle(&mut rig, &mut h);
    type_offline(&mut rig, &mut h, "offline");
    h.state_mut().run("file.close", json!({"force": true})).expect("closes");
    h.step();
    h.state_mut().hand_over_copies(100.0);
    save_a_copy(&mut h);
    assert_eq!(posted.borrow().len(), 1);
    assert!(!h.state().copies_waiting(), "handed over, waiting for the answer");
    h.state_mut().hand_over_copies(100.0 + gridcraft_ui_egui::live::COPY_ANSWER_SECS / 2.0);
    assert!(!h.state().copies_waiting(), "still waiting");
    h.state_mut().hand_over_copies(100.0 + gridcraft_ui_egui::live::COPY_ANSWER_SECS);
    assert!(h.state().copies_waiting(), "no answer in time: it waits to be downloaded");
    assert_eq!(posted.borrow().len(), 1, "not handed to the silent page again");
    let action = h.state().notice.as_ref().and_then(|n| n.action.clone()).expect("the info bar offers it");
    h.state_mut().open_dialog(&action.1, json!({}));
    assert_eq!(downloaded.borrow().len(), 1, "downloaded");
    assert!(!h.state_mut().copy_answered("copy-1", Ok(None)), "a late answer names no copy");
}

#[test]
fn a_run_taken_back_is_offered_on_its_own_notice_and_never_saved_unasked() {
    let (services, posted, _) = copy_services();
    let (mut rig, app) = rig_with(Access::Edit, services);
    let mut h = harness(app);
    settle(&mut rig, &mut h);
    h.state_mut().run("home.insertRows", json!({"rows": "3:3"})).expect("queued");
    rig.relay.lapse("grid/struct");
    let mut raw = rig.relay.connect("bob-raw", "Bob", true);
    raw.send(ClientMsg::Lock { doc: ROOM.into(), scope: "grid/struct".into(), kind: None, slow: false }).expect("sent");
    settle(&mut rig, &mut h);
    h.state_mut().hand_over_copies(0.0);
    assert!(posted.borrow().is_empty(), "offered, not saved");
    assert!(h.state().copies_waiting());
    // The info bar shows one notice at a time (the undo history's comes first): go to the take-back's.
    let is_take_back = |text: &str| gridcraft_live::TAKE_BACK_TEXTS.iter().any(|t| text.starts_with(t));
    let mut seen = Vec::new();
    for _ in 0..5 {
        let text = notice_text(h.state());
        if is_take_back(&text) {
            break;
        }
        seen.push(text);
        h.state_mut().notice = None;
        h.step();
    }
    let notice = h.state().notice.clone().expect("a notice");
    assert!(is_take_back(&notice.text), "the take-back notice, after {seen:?}: {:?}", notice.text);
    assert!(seen.iter().all(|t| !t.contains(gridcraft_live::UNMERGED_TEXT)), "no second notice for the copy: {seen:?}");
    assert!(!notice.text.contains(gridcraft_live::UNMERGED_TEXT), "one notice");
    let action = notice.action.expect("it offers the copy");
    h.state_mut().open_dialog(&action.1, json!({}));
    let copy = posted.borrow().first().cloned().expect("saved when asked");
    assert_eq!(copy_value(&copy, "A4"), Value::Number(3.0), "the copy holds the inserted row");
}

/// Fix round 2, N3 (ruling: offer every copy, never save it automatically): nothing reaches the
/// page or the downloads until the person clicks Save a copy.
#[test]
fn copies_are_saved_only_when_the_person_asks() {
    let (services, posted, downloaded) = copy_services();
    let (mut rig, app) = rig_with(Access::Edit, services);
    let mut h = harness(app);
    settle(&mut rig, &mut h);
    type_offline(&mut rig, &mut h, "offline");
    h.state_mut().run("file.close", json!({"force": true})).expect("closes");
    for t in 0..5 {
        h.state_mut().hand_over_copies(f64::from(t));
        h.step();
    }
    assert!(posted.borrow().is_empty() && downloaded.borrow().is_empty(), "nothing saved unasked");
    assert!(h.state().copies_waiting() && h.state().copies_unsaved(), "it waits, and the page stays dirty");
    save_a_copy(&mut h);
    assert_eq!(posted.borrow().len(), 1, "saved when asked");
}

/// N1: a waiting copy stays reachable when its notice is dismissed or replaced.
#[test]
fn a_waiting_copy_is_offered_again_when_its_notice_goes() {
    let (services, posted, _) = copy_services();
    let (mut rig, app) = rig_with(Access::Edit, services);
    let mut h = harness(app);
    settle(&mut rig, &mut h);
    type_offline(&mut rig, &mut h, "offline");
    h.state_mut().run("file.close", json!({"force": true})).expect("closes");
    h.step();
    // Dismissed (the info bar's close button).
    h.state_mut().notice = None;
    h.step();
    assert!(h.state().notice.as_ref().is_some_and(|n| n.action.is_some()), "offered again: {:?}", h.state().notice);
    // Replaced by a notice that has no action of its own.
    h.state_mut().notice = Some(gridcraft_ui_egui::Notice { text: "Something else".into(), kind: gridcraft_ui_egui::NoticeKind::Info, action: None });
    h.step();
    let notice = h.state().notice.clone().expect("a notice");
    assert!(notice.text.contains("Something else"), "the other notice is kept: {:?}", notice.text);
    assert!(notice.action.is_some(), "and the copy is still offered on it");
    save_a_copy(&mut h);
    assert_eq!(posted.borrow().len(), 1);
}

/// N2 (desktop layer): a cancelled Save dialog keeps the copy, and nothing says it was saved.
#[test]
fn a_cancelled_save_dialog_keeps_the_copy() {
    let services = Services { pick_save: Some(Box::new(|_: &str| None)), ..Default::default() };
    let (mut rig, app) = rig_with(Access::Edit, services);
    let mut h = harness(app);
    settle(&mut rig, &mut h);
    type_offline(&mut rig, &mut h, "offline");
    h.state_mut().run("file.close", json!({"force": true})).expect("closes");
    h.step();
    save_a_copy(&mut h);
    h.step();
    assert!(h.state().copies_waiting(), "the copy waits after the cancel");
    let text = notice_text(h.state());
    assert!(!text.contains("Saved a copy") && !text.contains("Downloaded"), "{text:?}");
    assert!(h.state().notice.as_ref().is_some_and(|n| n.action.is_some()), "still offered");
}

// --- a renewed ticket -------------------------------------------------------------------------

#[test]
fn a_renewed_ticket_switches_links_and_no_typing_is_lost() {
    // The host hands the hub a renewed ticket before the old one expires; the relay drops the
    // old link at its expiry. The window switches to a link opened with the new ticket first,
    // so typing before, during and after the switch reaches Bob and the window stays live.
    let relay = MemRelay::new();
    let bytes = base_bytes();
    let (session, live) = join(&relay, &bytes, "bob", "Bob", Access::Edit);
    let mut bob = Bob { session, live };
    let first = relay.connect("alice", "Alice", true);
    let old = first.clone();
    let opened: Arc<std::sync::Mutex<Vec<(craft_live::testing::MemHub, String)>>> = Arc::default();
    let (to, log) = (relay.clone(), Arc::clone(&opened));
    let hub = DynHub::renewing(first, move |r: &craft_collab::Reopen<'_>| {
        let hub = to.connect("alice", "Alice", true);
        log.lock().expect("lock").push((hub.clone(), r.ticket.to_owned()));
        Ok(hub)
    });
    let mut session = Session::new();
    let base = BaseFile { bytes: &bytes, name: FILE, expected_sha256: None };
    let live = GridLive::start(hub, ROOM, &base, Access::Edit, "alice", &mut session).expect("starts");
    let app = crate::common::prepare(SheetApp::new(session, Services { live: Some(live), ..Services::default() }));
    bob.live.set_clock(Box::new({
        let mut t = 0.0;
        move || {
            t += 1000.0;
            t
        }
    }));
    let mut rig = Rig { left: Arc::default(), alice: old.clone(), relay: relay.clone(), bytes: bytes.clone(), bob };
    let mut h = harness(app);
    // Every info bar text the window shows, frame by frame (one at a time: nothing is queued
    // ahead of a link notice here, so any would show at once).
    let mut shown: Vec<String> = Vec::new();
    let watch = |rig: &mut Rig, h: &mut Harness, shown: &mut Vec<String>| {
        for _ in 0..40 {
            rig.bob.pump();
            h.step();
            let text = notice_text(h.state());
            if !text.is_empty() && shown.last() != Some(&text) {
                shown.push(text);
            }
        }
    };
    watch(&mut rig, &mut h, &mut shown);
    h.state_mut().run("cell.set", json!({"cell": "D1", "input": "before"})).expect("types");
    watch(&mut rig, &mut h, &mut shown);
    // The renewal, as the web host's `refresh_ticket` hands it over, and typing right after it.
    h.state_mut().live_mut().expect("live").live_mut().renew_ticket("renewed".to_owned());
    h.state_mut().run("cell.set", json!({"cell": "D2", "input": "during"})).expect("types");
    watch(&mut rig, &mut h, &mut shown);
    // The old ticket expires: the relay drops its link.
    relay.drop_link(&old);
    h.state_mut().run("cell.set", json!({"cell": "D3", "input": "after"})).expect("types");
    watch(&mut rig, &mut h, &mut shown);
    settle(&mut rig, &mut h);
    for (cell, want) in [("D1", "before"), ("D2", "during"), ("D3", "after")] {
        assert_eq!(bob_value(&rig, cell), Value::Text(want.into()), "Bob has {cell}");
        assert_eq!(value(h.state(), 0, cell), Value::Text(want.into()), "Alice has {cell}");
    }
    let opened = opened.lock().expect("lock");
    assert_eq!(opened.len(), 1, "one new link, for the one renewal");
    assert_eq!(opened[0].1, "renewed", "opened with the renewed ticket");
    assert!(opened[0].0.connected(), "the new link is the one in use");
    let status = h.state().live().expect("live").live().status().clone();
    assert!(matches!(status, craft_live::LiveStatus::Live { .. }), "the window stayed live: {status:?}");
    // The link's own words are "Not connected to the other editors; …" and "Reconnected to the
    // other editors." (craft-collab), and the window's "Reconnecting to the other editors. …"
    // (craft-live): none may show for a switch, nor anything else.
    assert!(shown.is_empty(), "the switch showed nothing in the info bar: {shown:?}");
}

// --- Share for the page's live workbook (SH2) ------------------------------------------------

/// A window framed by a page that shares files: its services, and the count of share requests.
fn page_sharing() -> (Services, Arc<std::sync::atomic::AtomicUsize>) {
    let asked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = Arc::clone(&asked);
    let services = Services {
        host_share: Some(Box::new(move || {
            counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        })),
        ..Default::default()
    };
    (services, asked)
}

/// Share, run now, asks the page once more and shows no "No Nextcloud connected".
fn share_asks_the_page(app: &mut SheetApp, asked: &std::sync::atomic::AtomicUsize, case: &str) {
    let before = asked.load(std::sync::atomic::Ordering::SeqCst);
    app.toast = None;
    let r = app.run("file.share", json!({})).expect("Share runs");
    assert_eq!(asked.load(std::sync::atomic::Ordering::SeqCst), before + 1, "{case}: {r}: the page is asked to share the live workbook it joined");
    assert!(app.toast.is_none(), "{case}: no \"No Nextcloud connected\" for the page's own live file");
}

/// The page's window on a live session started on `hub` with `access`, attached after the window
/// exists, as the web host does.
fn page_window(hub: DynHub, access: Access, uid: &str) -> (SheetApp, Arc<std::sync::atomic::AtomicUsize>) {
    let bytes = base_bytes();
    let mut session = Session::new();
    let base = BaseFile { bytes: &bytes, name: FILE, expected_sha256: None };
    let live = GridLive::start(hub, ROOM, &base, access, uid, &mut session).expect("starts");
    let (services, asked) = page_sharing();
    let mut app = crate::common::prepare(SheetApp::new(session, services));
    app.attach_live(live).expect("attaches");
    (app, asked)
}

/// On the web the page's file opens live (the live join opens the room's workbook, not the page's
/// own open), and Share must still ask the page for it.
#[test]
fn share_asks_the_page_for_the_live_workbook_it_joined() {
    let relay = MemRelay::new();
    let (mut app, asked) = page_window(DynHub(Box::new(relay.connect("alice", "Alice", true))), Access::Edit, "alice");
    share_asks_the_page(&mut app, &asked, "an editor");
}

/// A read-only or guest ticket: Share is not an edit, so the live gate does not refuse it; whether
/// this person may share is the Nextcloud page's call.
#[test]
fn share_asks_the_page_for_a_viewer_of_the_live_workbook() {
    let relay = MemRelay::new();
    let bytes = base_bytes();
    let _bob = join(&relay, &bytes, "bob", "Bob", Access::Edit);
    let (mut app, asked) = page_window(DynHub(Box::new(relay.connect("vic", "Vic", false))), Access::Read, "vic");
    share_asks_the_page(&mut app, &asked, "a read-only viewer");
}

/// The live session ended (the page reopened the file elsewhere, access changed): the workbook is
/// still the page's file, so Share still asks the page.
#[test]
fn share_asks_the_page_after_the_live_session_ended() {
    let relay = MemRelay::new();
    let (app, asked) = page_window(DynHub(Box::new(relay.connect("alice", "Alice", true))), Access::Edit, "alice");
    let mut h = harness(app);
    h.run_steps(3);
    h.state_mut().end_live_for("The live session was restarted. Reopen the file.");
    h.run_steps(3);
    let status = h.state().live().expect("the window keeps the ended session until the workbook closes").live().status().clone();
    assert!(!matches!(status, craft_live::LiveStatus::Live { .. }), "the session ended: {status:?}");
    share_asks_the_page(h.state_mut(), &asked, "after the live session ended");
}

/// A renewed ticket switches the link under the same session: Share keeps asking the page.
#[test]
fn share_asks_the_page_after_a_renewed_ticket() {
    let relay = MemRelay::new();
    let to = relay.clone();
    let hub = DynHub::renewing(relay.connect("alice", "Alice", true), move |_: &craft_collab::Reopen<'_>| Ok(to.connect("alice", "Alice", true)));
    let (app, asked) = page_window(hub, Access::Edit, "alice");
    let mut h = harness(app);
    h.run_steps(3);
    h.state_mut().live_mut().expect("live").live_mut().renew_ticket("renewed".to_owned());
    h.run_steps(10);
    assert!(h.state().live().is_some(), "still live after the renewal");
    share_asks_the_page(h.state_mut(), &asked, "after a renewed ticket");
}

// --- Save when the room saves the file (desktop live) -------------------------------------

/// Alice's window with Save on the room's document service, as the desktop app runs it; the
/// count goes up whenever the window asks where to save.
fn rig_room_saves() -> (Rig, SheetApp, Arc<std::sync::atomic::AtomicUsize>) {
    let asked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = Arc::clone(&asked);
    let services = Services {
        room_saves: true,
        pick_save: Some(Box::new(move |_: &str| {
            count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            None
        })),
        ..Services::default()
    };
    let (rig, app) = rig_with(Access::Edit, services);
    (rig, app, asked)
}

fn live_dirty(app: &SheetApp) -> bool {
    let doc = app.live().expect("live").live().doc();
    app.session.documents().iter().any(|d| d.uid == doc && d.is_dirty())
}

#[test]
fn save_on_a_room_saved_workbook_writes_nothing_and_it_counts_as_saved() {
    let (mut rig, app, asked) = rig_room_saves();
    let mut h = harness(app);
    settle(&mut rig, &mut h);
    h.state_mut().run("cell.set", json!({"cell": "B2", "input": "7"})).expect("runs through the session");
    settle(&mut rig, &mut h);
    assert_eq!(bob_value(&rig, "B2"), Value::Number(7.0), "the room has the change");
    assert!(!live_dirty(h.state()), "once the room has every edit the workbook is saved, so closing does not ask");
    let saved = h.state_mut().run("file.save", json!({})).expect("Save is the room's");
    assert_eq!(saved["live"], json!(true));
    assert_eq!(asked.load(std::sync::atomic::Ordering::SeqCst), 0, "no Save As was asked for: nothing is written here");
}

#[test]
fn save_while_the_link_is_down_says_the_changes_are_not_saved_yet() {
    let (mut rig, app, asked) = rig_room_saves();
    let mut h = harness(app);
    settle(&mut rig, &mut h);
    rig.relay.drop_link(&rig.alice);
    settle(&mut rig, &mut h);
    h.state_mut().run("cell.set", json!({"cell": "C3", "input": "9"})).expect("kept while the link is down");
    settle(&mut rig, &mut h);
    let refused = h.state_mut().run("file.save", json!({})).expect_err("not saved while the room lacks the edit");
    assert!(refused.contains("Not saved yet"), "{refused}");
    assert!(live_dirty(h.state()), "the workbook still has unsaved changes");
    assert_eq!(asked.load(std::sync::atomic::Ordering::SeqCst), 0, "and nothing went to a local file");
    rig.relay.restore_link(&rig.alice);
    settle(&mut rig, &mut h);
    assert_eq!(bob_value(&rig, "C3"), Value::Number(9.0), "the kept edit reached the room");
    assert!(!live_dirty(h.state()), "then it counts as saved");
}

#[test]
fn a_web_window_saves_its_live_workbook_as_before() {
    // Without `room_saves` (the web host), Save goes on to the host's own save path.
    let asked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = Arc::clone(&asked);
    let services = Services {
        pick_save: Some(Box::new(move |_: &str| {
            count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            None
        })),
        ..Services::default()
    };
    let (mut rig, app) = rig_with(Access::Edit, services);
    let mut h = harness(app);
    settle(&mut rig, &mut h);
    h.state_mut().run("cell.set", json!({"cell": "B2", "input": "7"})).expect("runs");
    settle(&mut rig, &mut h);
    assert!(live_dirty(h.state()), "the window's own save decides");
    let _ = h.state_mut().run("file.save", json!({}));
    assert!(asked.load(std::sync::atomic::Ordering::SeqCst) > 0, "an unnamed workbook asks where to save");
}

#[test]
fn before_the_first_join_a_desktop_window_takes_no_typing_and_says_it_connects() {
    let (mut rig, app, _) = rig_room_saves();
    // The link is down before the window ever joined.
    rig.relay.drop_link(&rig.alice);
    let mut h = harness(app);
    settle(&mut rig, &mut h);
    assert!(h.state().live().expect("live").waiting_for_first_join(), "held until the first join");
    let (status, _) = h.state().live().expect("live").status_text(gridcraft_ui_egui::i18n::Language::default());
    assert!(status.contains("Connecting to live session"), "{status}");
    let before = value(h.state(), 0, "B2");
    h.state_mut().begin_edit(Some("typed early".into()), false);
    assert!(h.state().editor.is_none(), "no cell editor opens, so no draft can be lost");
    assert!(h.state_mut().run("cell.set", json!({"cell": "B2", "input": "typed early"})).is_err(), "nor does a command change it");
    assert_eq!(value(h.state(), 0, "B2"), before, "the workbook is unchanged");
    rig.relay.restore_link(&rig.alice);
    settle(&mut rig, &mut h);
    assert!(!h.state().live().expect("live").waiting_for_first_join(), "joined");
    h.state_mut().run("cell.set", json!({"cell": "B2", "input": "5"})).expect("editable once joined");
    settle(&mut rig, &mut h);
    assert_eq!(bob_value(&rig, "B2"), Value::Number(5.0));
}

/// DJF-A: the UI held typing before the first join, but the control channel answered typing as
/// done, and the value was then missing from the copy after the fallback. It refuses instead.
#[test]
fn before_the_first_join_the_control_channel_refuses_edits_out_loud() {
    use gridcraft_ui_egui::control::{Outcome, handle};
    use gridcraft_ui_egui::live::CONTROL_CONNECTING_TEXT;
    let (mut rig, app, _) = rig_room_saves();
    rig.relay.drop_link(&rig.alice);
    let mut h = harness(app);
    settle(&mut rig, &mut h);
    assert!(h.state().live().expect("live").waiting_for_first_join());
    let ctx = Context::default();
    let before = value(h.state(), 0, "G2");
    let call = |h: &mut Harness, method: &str, p: serde_json::Value| match handle(h.state_mut(), &ctx, method, &p) {
        Outcome::Done(j) => j,
        Outcome::Screenshot { .. } => panic!("no screenshot asked"),
    };
    // The harness's typing: click the cell, type, Enter.
    assert_eq!(call(&mut h, "ui.cell.click", json!({"cell": "G2"}))["ok"], json!(true), "moving around still works");
    for (method, p) in [
        ("ui.text", json!({"text": "55512"})),
        ("ui.edit.begin", json!({"text": "55512"})),
        ("ui.edit.commit", json!({})),
        ("ui.key", json!({"key": "Delete"})),
        ("engine.execute", json!({"command": "cell.set", "params": {"cell": "G2", "input": "55512"}})),
        ("cell.set", json!({"cell": "G2", "input": "55512"})),
    ] {
        let r = call(&mut h, method, p);
        assert_eq!(r["ok"], json!(false), "{method} is refused");
        assert_eq!(r["error"], json!(CONTROL_CONNECTING_TEXT), "{method} says why");
    }
    assert_eq!(call(&mut h, "ui.key", json!({"key": "Enter"}))["ok"], json!(true), "Enter only moves: no editor is open");
    assert_eq!(call(&mut h, "cell.get", json!({"cell": "G2"}))["ok"], json!(true), "reading still works");
    settle(&mut rig, &mut h);
    assert_eq!(value(h.state(), 0, "G2"), before, "nothing changed");
    assert!(h.state().editor.is_none());
    // Once joined, the same calls edit.
    rig.relay.restore_link(&rig.alice);
    settle(&mut rig, &mut h);
    assert!(!h.state().live().expect("live").waiting_for_first_join());
    let r = call(&mut h, "engine.execute", json!({"command": "cell.set", "params": {"cell": "G2", "input": "6"}}));
    assert_eq!(r["ok"], json!(true), "{r}");
    settle(&mut rig, &mut h);
    assert_eq!(bob_value(&rig, "G2"), Value::Number(6.0));
}
