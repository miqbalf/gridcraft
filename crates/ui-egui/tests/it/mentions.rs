//! Comment @mentions (MN1) in the window: the `@` picker in the New Comment dialog, by keyboard
//! and by mouse, and in a live room a mention that is sent once, after the room confirmed the
//! comment's step and not before.

use std::sync::{Arc, Mutex};

use craft_live::Access;
use craft_live::testing::{MemRelay, ROOM};
use egui::{Event, Key, vec2};
use egui_kittest::kittest::Queryable as _;
use gridcraft_engine::model::{Mention, MentionKind, Workbook};
use gridcraft_engine::{Session, io};
use gridcraft_live::{BaseFile, GridLive};
use gridcraft_ui_egui::live::DynHub;
use gridcraft_ui_egui::mentions::{MentionHost, MentionIn, MentionInbox, MentionOut, Person};
use gridcraft_ui_egui::{Services, SheetApp};
use serde_json::{Value as Json, json};

type Harness = egui_kittest::Harness<'static, SheetApp>;
type Posted = Arc<Mutex<Vec<MentionOut>>>;

fn host() -> (MentionHost, Posted, MentionInbox) {
    let posted = Posted::default();
    let inbox = MentionInbox::default();
    let sink = posted.clone();
    let host = MentionHost {
        post: Box::new(move |out: &MentionOut| {
            sink.lock().unwrap().push(out.clone());
            Ok(())
        }),
        inbox: inbox.clone(),
        doc: None,
    };
    (host, posted, inbox)
}

fn harness(app: SheetApp) -> Harness {
    let mut h = crate::common::builder().with_step_dt(1.0 / 60.0).with_size(vec2(1200.0, 800.0)).build_ui_state(
        |ui, app: &mut SheetApp| {
            app.logic(ui.ctx());
            app.ui(ui);
        },
        app,
    );
    h.run_steps(4);
    h
}

fn ann() -> Person {
    Person { mention: Mention::new(MentionKind::User, "ann", "Ann Lee").unwrap(), detail: "Nextcloud user".into(), access: true }
}

fn bob() -> Person {
    Person { mention: Mention::new(MentionKind::User, "bob", "Bob").unwrap(), detail: "Nextcloud user".into(), access: false }
}

fn type_text(h: &mut Harness, text: &str) {
    for c in text.chars() {
        h.input_mut().events.push(Event::Text(c.to_string()));
        h.run_steps(1);
    }
}

fn searches(posted: &Posted) -> Vec<(String, String)> {
    posted.lock().unwrap().iter().filter_map(|o| if let MentionOut::Search { id, q } = o { Some((id.clone(), q.clone())) } else { None }).collect()
}

fn dialog_value(h: &Harness, key: &str) -> Json {
    h.state().dialog.as_ref().and_then(|d| d.values.get(key)).cloned().unwrap_or(Json::Null)
}

/// The New Comment dialog with the page offering mentions, `@an` typed and Ann and Bob offered.
fn picker_open() -> (Harness, Posted, MentionInbox) {
    let (host, posted, inbox) = host();
    let mut session = Session::new();
    session.new_workbook();
    let app = crate::common::prepare(SheetApp::new(session, Services { mentions: Some(host), ..Services::default() }));
    inbox.lock().unwrap().push(MentionIn::Host { mentions: true, focus_comment: None });
    let mut h = harness(app);
    h.state_mut().open_dialog("comment", json!({"threaded": true}));
    h.run_steps(3);
    type_text(&mut h, "Hi @an");
    assert!(searches(&posted).is_empty(), "the page is not asked while typing goes on");
    h.run_steps(30);
    let asked = searches(&posted);
    assert_eq!(asked.len(), 1, "one search once typing pauses: {asked:?}");
    assert_eq!(asked[0].1, "an");
    inbox.lock().unwrap().push(MentionIn::SearchResult { id: asked[0].0.clone(), people: vec![ann(), bob()] });
    h.run_steps(3);
    (h, posted, inbox)
}

#[test]
fn the_keyboard_picks_a_person_into_the_comment() {
    let (mut h, _, _) = picker_open();
    // Someone who cannot open the file yet says so in their row.
    h.get_by_label("Bob  ·  Nextcloud user  ·  can't open this file yet");
    h.key_press(Key::ArrowDown);
    h.run_steps(1);
    h.key_press(Key::Enter);
    h.run_steps(2);
    assert_eq!(dialog_value(&h, "text"), json!("Hi @Bob "), "Enter takes the row instead of starting a line");
    assert_eq!(dialog_value(&h, "mentions"), json!([{"kind": "user", "id": "bob", "label": "Bob"}]));
}

#[test]
fn a_click_picks_a_person_and_ok_keeps_the_mention_with_its_id() {
    let (mut h, _, _) = picker_open();
    h.get_by_label("Ann Lee  ·  Nextcloud user").click();
    h.run_steps(2);
    assert_eq!(dialog_value(&h, "text"), json!("Hi @Ann Lee "));
    let ctx = h.ctx.clone();
    gridcraft_ui_egui::control::handle(h.state_mut(), &ctx, "ui.dialog.confirm", &json!({}));
    h.run_steps(2);
    let app = h.state();
    let sheet = app.session.active().unwrap().wb.active().unwrap();
    let c = sheet.comments.values().next().expect("the comment was added");
    assert_eq!(c.entry_mentions(0), &[ann().mention]);
    assert!(c.entry_id(0).is_some(), "a mentioning comment has an id");
}

#[test]
fn escape_closes_the_picker_and_keeps_the_text() {
    let (mut h, _, _) = picker_open();
    h.key_press(Key::Escape);
    h.run_steps(2);
    assert!(h.state().dialog.is_some(), "Escape closes the rows, not the dialog");
    assert_eq!(dialog_value(&h, "text"), json!("Hi @an"));
    assert!(h.query_by_label("Ann Lee  ·  Nextcloud user").is_none());
}

#[test]
fn a_solo_comment_sends_its_mention_once_and_need_share_asks_before_sharing() {
    let (host, posted, inbox) = host();
    let mut session = Session::new();
    session.new_workbook();
    let app = crate::common::prepare(SheetApp::new(session, Services { mentions: Some(host), ..Services::default() }));
    inbox.lock().unwrap().push(MentionIn::Host { mentions: true, focus_comment: None });
    let mut h = harness(app);
    let params = json!({"cell": "B2", "text": "@Bob look", "mentions": [bob().mention.to_json()]});
    h.state_mut().run("review.newComment", params).unwrap();
    h.run_steps(3);
    let sends: Vec<_> = posted.lock().unwrap().iter().filter_map(|o| if let MentionOut::Send(r) = o { Some(r.clone()) } else { None }).collect();
    assert_eq!(sends.len(), 1);
    let send = &sends[0];
    assert_eq!(send.anchor, format!("c:{}", send.comment_id));
    inbox.lock().unwrap().push(MentionIn::SendResult { id: send.id.clone(), sent: vec![], need_share: vec![bob().mention], skipped: vec![] });
    h.run_steps(3);
    assert!(h.state().session.comments_pane, "the prompt shows in the Comments pane");
    h.get_by_label("Bob can't open this file.");
    h.get_by_label("Share and mention").click();
    h.run_steps(2);
    let shares = posted.lock().unwrap().iter().filter(|o| matches!(o, MentionOut::Share(r) if r.comment_id == send.comment_id)).count();
    assert_eq!(shares, 1, "Share and mention asks the page to share, for that comment");
    assert!(h.query_by_label("Bob can't open this file.").is_none());
    h.run_steps(10);
    assert_eq!(posted.lock().unwrap().iter().filter(|o| matches!(o, MentionOut::Send(_))).count(), 1, "sent once");
}

#[test]
fn a_host_for_one_workbook_gives_the_others_no_picker_and_sends_nothing_for_them() {
    let (mut host, posted, inbox) = host();
    let mut session = Session::new();
    session.new_workbook();
    let served = session.active().unwrap().uid;
    session.new_workbook();
    assert_ne!(session.active().unwrap().uid, served, "another workbook is active");
    host.doc = Some(served);
    let app = crate::common::prepare(SheetApp::new(session, Services { mentions: Some(host), ..Services::default() }));
    inbox.lock().unwrap().push(MentionIn::Host { mentions: true, focus_comment: None });
    let mut h = harness(app);
    h.state_mut().run("review.newComment", json!({"cell": "B2", "text": "@Bob look", "mentions": [bob().mention.to_json()]})).unwrap();
    h.run_steps(5);
    assert_eq!(sends(&posted), 0, "a comment in another workbook tells nobody");
    h.state_mut().open_dialog("comment", json!({"threaded": true}));
    h.run_steps(3);
    type_text(&mut h, "Hi @an");
    h.run_steps(30);
    assert!(searches(&posted).is_empty(), "no picker in another workbook");
    h.state_mut().dialog = None;
    let i = h.state().session.document_index(served).unwrap();
    h.state_mut().session.set_active(i);
    h.state_mut().run("review.newComment", json!({"cell": "B2", "text": "@Bob look", "mentions": [bob().mention.to_json()]})).unwrap();
    h.run_steps(5);
    assert_eq!(sends(&posted), 1, "the served workbook's mention goes");
}

#[test]
fn focus_comment_selects_the_cell_and_opens_the_pane() {
    let (host, _, inbox) = host();
    let mut session = Session::new();
    session.new_workbook();
    session.execute("home.insertSheet", json!({"name": "Other"})).unwrap();
    session.execute("review.newComment", json!({"sheet": "Other", "cell": "C7", "text": "@Bob", "mentions": [bob().mention.to_json()]})).unwrap();
    let id =
        session.active().unwrap().wb.sheets.iter().find_map(|s| s.comments.values().next().and_then(|c| c.entry_id(0).map(str::to_owned))).unwrap();
    session.execute("sheet.activate", json!({"sheet": 0})).unwrap();
    let app = crate::common::prepare(SheetApp::new(session, Services { mentions: Some(host), ..Services::default() }));
    let mut h = harness(app);
    inbox.lock().unwrap().push(MentionIn::Host { mentions: true, focus_comment: Some(format!("c:{id}")) });
    h.run_steps(4);
    let app = h.state();
    let d = app.session.active().unwrap();
    assert_eq!(d.wb.active().unwrap().name, "Other");
    assert_eq!(d.selection.active.a1(), "C7");
    assert!(app.session.comments_pane);
}

// ---- live ----

const FILE: &str = "book.xlsx";

fn sends(posted: &Posted) -> usize {
    posted.lock().unwrap().iter().filter(|o| matches!(o, MentionOut::Send(_))).count()
}

#[test]
fn in_a_live_room_the_mention_goes_once_after_the_room_confirmed_the_step() {
    let bytes = io::save_bytes(&Workbook::new(), FILE).unwrap();
    let relay = MemRelay::with_steps();
    let mut saver = relay.connect_with_caps(craft_live::SERVICE_UID, "Service", true, &["step"]);
    let base = BaseFile { bytes: &bytes, name: FILE, expected_sha256: None };
    let mut bob_session = Session::new();
    let mut peer =
        GridLive::start(relay.connect_with_caps("bob", "Bob", true, &["steps"]), ROOM, &base, Access::Edit, "bob", &mut bob_session).unwrap();
    let mut session = Session::new();
    let alice = GridLive::start(
        DynHub(Box::new(relay.connect_with_caps("alice", "Alice", true, &["steps"]))),
        ROOM,
        &base,
        Access::Edit,
        "alice",
        &mut session,
    )
    .unwrap();
    let (host, posted, inbox) = host();
    let app = crate::common::prepare(SheetApp::new(session, Services { live: Some(alice), mentions: Some(host), ..Services::default() }));
    inbox.lock().unwrap().push(MentionIn::Host { mentions: true, focus_comment: None });
    let mut h = harness(app);
    macro_rules! pump {
        ($n:expr) => {
            for _ in 0..$n {
                let _ = craft_collab::Hub::poll(&mut saver);
                peer.pump(&mut bob_session);
                h.step();
            }
        };
    }
    pump!(20);
    let ran = h.state_mut().run("review.newComment", json!({"cell": "B2", "text": "@Bob look", "mentions": [bob().mention.to_json()]})).unwrap();
    assert_eq!(ran, json!({"queued": true}), "a comment is a step");
    assert_eq!(sends(&posted), 0, "nothing is sent before the step is committed");
    // Bob's window has the comment only once the room took the step; Alice's mention waits for
    // the room's confirmation of it, then goes once.
    let mut first = None;
    for i in 0..120 {
        pump!(1);
        if sends(&posted) > 0 && first.is_none() {
            first = Some(i);
            let confirmed = h.state().live().unwrap().live().core().live().unconfirmed_edits() == 0;
            assert!(confirmed, "sent only once the room confirmed every edit");
            let has = bob_session.active().and_then(|d| d.wb.sheet(0)).is_some_and(|s| !s.comments.is_empty());
            assert!(has, "the other editor has the comment by then");
        }
    }
    assert!(first.is_some(), "the mention was sent");
    assert_eq!(sends(&posted), 1, "and only once");
}
