use gridcraft_engine::model::{Mention, MentionKind};
use gridcraft_ui_egui::mentions::{MentionIn, MentionOut, Request};
use serde_json::{Value as Json, json};

use super::{build, parse, wants};

fn msg(v: Json) -> Option<MentionIn> {
    parse(&v.to_string())
}

#[test]
fn the_host_turns_mentions_on_only_with_a_literal_true_and_passes_the_anchor() {
    let on = msg(json!({"type": "gridcraft:host", "saves": true, "mentions": true, "focusComment": "c:{X}"}));
    assert_eq!(on, Some(MentionIn::Host { mentions: true, focus_comment: Some("c:{X}".into()) }));
    for not_true in [json!("true"), json!(1), Json::Null] {
        let off = msg(json!({"type": "gridcraft:host", "mentions": not_true}));
        assert_eq!(off, Some(MentionIn::Host { mentions: false, focus_comment: None }));
    }
    let long = "c:".to_owned() + &"x".repeat(600);
    assert!(matches!(msg(json!({"type": "gridcraft:host", "focusComment": long})), Some(MentionIn::Host { focus_comment: None, .. })));
}

#[test]
fn search_results_keep_good_rows_only_and_at_most_eight() {
    let mut people: Vec<Json> = (0..12)
        .map(|i| json!({"kind": "user", "id": format!("u{i}"), "label": format!("U {i}"), "detail": "Nextcloud user", "access": i % 2 == 0}))
        .collect();
    people.insert(0, json!({"kind": "group", "id": "g", "label": "G"}));
    people.insert(1, json!({"kind": "email", "id": "not an address", "label": "x"}));
    let Some(MentionIn::SearchResult { id, people }) = msg(json!({"type": "gridcraft:mention-search-result", "id": "s-3", "people": people})) else {
        panic!("a result")
    };
    assert_eq!(id, "s-3");
    assert_eq!(people.len(), 8);
    assert!(people[0].access && !people[1].access);
}

#[test]
fn send_and_share_answers_are_read() {
    let need = json!({"kind": "email", "id": "Guest@Example.org", "label": "guest@example.org"});
    let Some(MentionIn::SendResult { sent, need_share, skipped, .. }) = msg(json!({
        "type": "gridcraft:mention-send-result", "id": "m-1", "sent": ["ann"], "needShare": [need],
        "skipped": [{"id": "bob", "reason": "mail_failed"}]
    })) else {
        panic!("a send result")
    };
    assert_eq!(sent, vec!["ann".to_owned()], "who got the notification, for a mail_failed that is no failed mention");
    assert_eq!(need_share[0].id, "guest@example.org");
    assert_eq!(skipped, vec![("bob".to_owned(), "mail_failed".to_owned())]);
    let share = msg(
        json!({"type": "gridcraft:mention-share-result", "id": "m-2", "shared": [], "sent": [], "failed": [{"id": "x@y.org", "reason": "mail_share_off"}]}),
    );
    assert_eq!(share, Some(MentionIn::ShareResult { id: "m-2".into(), sent: vec![], failed: vec![("x@y.org".into(), "mail_share_off".into())] }));
    assert!(matches!(msg(json!({"type": "gridcraft:mention-send-failed", "id": "m-3"})), Some(MentionIn::SendFailed { .. })));
}

#[test]
fn bad_ids_and_other_messages_are_not_ours() {
    assert_eq!(msg(json!({"type": "gridcraft:mention-search-result", "id": "a b", "people": []})), None);
    assert_eq!(msg(json!({"type": "wordcraft:mention-search-result", "id": "s-1", "people": []})), None);
    assert!(wants("gridcraft:mention-send-result") && wants("gridcraft:host"));
    assert!(!wants("gridcraft:open"), "a workbook is never serialised here");
}

#[test]
fn what_the_app_sends_has_the_contract_shape() {
    let ann = Mention::new(MentionKind::User, "ann", "Ann").unwrap();
    let r = Request { id: "m-1".into(), comment_id: "{C}".into(), mentions: vec![ann], excerpt: "@Ann look".into(), anchor: "c:{C}".into() };
    let send: Json = serde_json::from_str(&build(&MentionOut::Send(r.clone()))).unwrap();
    assert_eq!(
        send,
        json!({"type": "gridcraft:mention-send", "id": "m-1", "commentId": "{C}", "mentions": [{"kind": "user", "id": "ann", "label": "Ann"}], "excerpt": "@Ann look", "anchor": "c:{C}"})
    );
    let share: Json = serde_json::from_str(&build(&MentionOut::Share(r))).unwrap();
    assert_eq!(share["type"], "gridcraft:mention-share");
    let search: Json = serde_json::from_str(&build(&MentionOut::Search { id: "s-1".into(), q: "an".into() })).unwrap();
    assert_eq!(search, json!({"type": "gridcraft:mention-search", "id": "s-1", "q": "an"}));
}
