//! Mentions (MN1) in a live room: a comment that names people is an exclusive step like any
//! comment, and who it names travels with it, to the other editors and to the saved file.

use gridcraft_live::{Ran, workbook_from_state};
use gridcraft_model::Comment;
use serde_json::json;

use crate::support::{Room, a1};

const ID: &str = "{0A1B2C3D-0000-4000-8000-00000000ABCD}";
const REPLY: &str = "{0A1B2C3D-0000-4000-8000-00000000ABCE}";

fn comment(wb: &gridcraft_model::Workbook) -> Option<Comment> {
    wb.sheet(0).and_then(|s| s.comments.get(&a1("B2")).cloned())
}

#[test]
fn a_mention_travels_with_its_comment_to_everyone_and_the_file() {
    let mut room = Room::with_steps(2);
    let ann = json!({"kind": "user", "id": "ann", "label": "Ann"});
    let r = room.run(0, "review.newComment", json!({"cell": "B2", "text": "@Ann look", "mentions": [ann], "id": ID}));
    assert_eq!(r, Ok(Ran::Queued), "a comment is a step");
    assert!(comment(room.wb(0)).is_none(), "nothing is committed before the room runs the step");
    room.settle();
    let mine = comment(room.wb(0)).expect("the comment landed");
    assert_eq!(mine.find_entry(ID), Some(0), "with the id asked for");
    assert_eq!(mine.entry_mentions(0).len(), 1);
    assert_eq!(comment(room.wb(1)), Some(mine.clone()), "the other editor has the mention too");
    let saved = workbook_from_state(&room.base(), &room.replica_state(1), None).unwrap();
    assert_eq!(comment(&saved), Some(mine), "and so does what the document service saves");
    assert_eq!(room.peers[0].live.core().live().unconfirmed_edits(), 0, "the room confirmed the step");

    let mail = json!({"kind": "email", "id": "guest@example.org", "label": "guest@example.org"});
    room.run(1, "review.replyComment", json!({"cell": "B2", "text": "cc @guest@example.org", "mentions": [mail], "id": REPLY})).unwrap();
    room.settle();
    let c = comment(room.wb(0)).unwrap();
    assert_eq!(c.find_entry(REPLY), Some(1), "a reply's mention reaches the thread's author");
    assert_eq!(c.entry_mentions(1)[0].id, "guest@example.org");
}
