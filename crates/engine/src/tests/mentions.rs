//! Mentions in threaded comments (MN1): `review.newComment` and `review.replyComment` keep who
//! an entry names with `@`, give that entry a stable id, and say it back.

use gridcraft_core::CellRef;
use gridcraft_model::{Comment, MentionKind};
use serde_json::{Value as Json, json};

use super::s;
use crate::Session;

fn thread(s: &Session, cell: &str) -> Comment {
    s.doc().unwrap().wb.active().unwrap().comments[&CellRef::parse(cell).unwrap()].clone()
}

fn ann() -> Json {
    json!({"kind": "user", "id": "ann", "label": "Ann Lee"})
}

fn mail() -> Json {
    json!({"kind": "email", "id": "Guest@Example.org", "label": "guest@example.org"})
}

#[test]
fn a_new_comment_keeps_its_mentions_and_says_its_id() {
    let mut s = s();
    let r =
        s.execute("review.newComment", json!({"cell": "B2", "text": "@Ann Lee and @guest@example.org, look", "mentions": [ann(), mail()]})).unwrap();
    let c = thread(&s, "B2");
    let id = r["id"].as_str().expect("the entry's id comes back");
    assert_eq!(c.find_entry(id), Some(0), "the id names the thread");
    let kinds: Vec<MentionKind> = c.entry_mentions(0).iter().map(|m| m.kind).collect();
    assert_eq!(kinds, vec![MentionKind::User, MentionKind::Email]);
    assert_eq!(c.entry_mentions(0)[1].id, "guest@example.org", "an address is kept lowercase");
}

#[test]
fn a_mention_whose_name_is_not_in_the_text_is_not_kept() {
    let mut s = s();
    s.execute("review.newComment", json!({"cell": "B2", "text": "no names here", "mentions": [ann()]})).unwrap();
    assert!(thread(&s, "B2").entry_mentions(0).is_empty());
}

#[test]
fn a_given_id_is_used_so_a_queued_step_is_known_before_it_runs() {
    let mut s = s();
    let id = "{0A1B2C3D-0000-4000-8000-00000000ABCD}";
    let r = s.execute("review.newComment", json!({"cell": "B2", "text": "@Ann Lee", "mentions": [ann()], "id": id})).unwrap();
    assert_eq!(r["id"], json!(id));
    let bad = s.execute("review.replyComment", json!({"cell": "B2", "text": "@Ann Lee", "mentions": [ann()], "id": "x\"/>"})).unwrap();
    assert_ne!(bad["id"], json!("x\"/>"), "an id that is not GUID-shaped is replaced");
    assert!(gridcraft_model::is_entry_id(bad["id"].as_str().unwrap()));
}

#[test]
fn replies_have_their_own_mentions_and_ids() {
    let mut s = s();
    let first = s.execute("review.newComment", json!({"cell": "B2", "text": "@Ann Lee look", "mentions": [ann()]})).unwrap();
    let reply = s.execute("review.replyComment", json!({"cell": "B2", "text": "and @guest@example.org", "mentions": [mail()]})).unwrap();
    let c = thread(&s, "B2");
    assert_ne!(first["id"], reply["id"]);
    assert_eq!(c.find_entry(reply["id"].as_str().unwrap()), Some(1));
    assert_eq!(c.entry_mentions(1).len(), 1);
    assert_eq!(c.entry_mentions(0).len(), 1, "the thread's mentions stay");
}

#[test]
fn editing_a_comment_keeps_its_id_and_the_mentions_still_named() {
    let mut s = s();
    let first = s.execute("review.newComment", json!({"cell": "B2", "text": "@Ann Lee look", "mentions": [ann()]})).unwrap();
    // The edit adds a name: the list sent is the whole new list.
    let edit =
        s.execute("review.newComment", json!({"cell": "B2", "text": "@Ann Lee and @guest@example.org look", "mentions": [ann(), mail()]})).unwrap();
    assert_eq!(first["id"], edit["id"], "the thread keeps its id");
    assert_eq!(thread(&s, "B2").entry_mentions(0).len(), 2);
    // An edit with no list keeps those the text still shows.
    s.execute("review.newComment", json!({"cell": "B2", "text": "only @guest@example.org now"})).unwrap();
    let c = thread(&s, "B2");
    assert_eq!(c.entry_mentions(0).iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), vec!["guest@example.org"]);
}

#[test]
fn comments_without_mentions_stay_as_they_were() {
    let mut s = s();
    let r = s.execute("review.newComment", json!({"cell": "B2", "text": "plain"})).unwrap();
    let c = thread(&s, "B2");
    assert!(c.ids.is_empty() && c.mentions.is_empty(), "no id or list is made for a plain comment");
    assert!(r.get("id").is_none_or(Json::is_null));
}

#[test]
fn mentions_survive_undo_redo_and_a_json_save() {
    let mut s = s();
    s.execute("review.newComment", json!({"cell": "B2", "text": "@Ann Lee", "mentions": [ann()]})).unwrap();
    s.execute("edit.undo", json!({})).unwrap();
    s.execute("edit.redo", json!({})).unwrap();
    let before = thread(&s, "B2");
    assert_eq!(before.entry_mentions(0).len(), 1);
    let bytes = crate::io::save_bytes(&s.doc().unwrap().wb, "book.json").unwrap();
    let (back, _) = crate::io::open_bytes("book.json", &bytes).unwrap();
    assert_eq!(back.active().unwrap().comments[&CellRef::parse("B2").unwrap()], before);
}
