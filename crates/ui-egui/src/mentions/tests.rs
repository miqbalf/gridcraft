use std::sync::Arc;

use gridcraft_engine::core::CellRef;
use gridcraft_engine::model::{Comment, Mention, MentionKind, Sheet, Workbook};
use serde_json::json;

use super::*;

fn ann() -> Person {
    Person { mention: Mention::new(MentionKind::User, "ann", "Ann Lee").unwrap(), detail: "Nextcloud user".into(), access: true }
}

fn bob() -> Person {
    Person { mention: Mention::new(MentionKind::User, "bob", "Bob").unwrap(), detail: "Nextcloud user".into(), access: false }
}

#[test]
fn an_at_sign_starts_a_query_only_at_a_word_start() {
    assert_eq!(active_query("hi @an", 6), Some((3, "an".into())));
    assert_eq!(active_query("@", 1), Some((0, String::new())));
    assert_eq!(active_query("mail me@x", 9), None, "an address is no mention");
    assert_eq!(active_query("@ann\nnext", 9), None, "a line break ends it");
    assert_eq!(active_query("@ ann", 5), None);
    let long = format!("@{}", "a".repeat(MAX_QUERY_CHARS + 2));
    assert_eq!(active_query(&long, long.chars().count()), None, "too long to be a name");
}

/// An address typed after `@` stays one query to its end, so the page can offer the address
/// (it does only for a whole address); a plain address in the text still opens nothing.
#[test]
fn an_address_after_an_at_is_one_query() {
    let text = "hi @sweeping.speed@gmail.com";
    assert_eq!(active_query(text, text.chars().count()), Some((3, "sweeping.speed@gmail.com".into())));
    assert_eq!(active_query("@bob@", 5), Some((0, "bob@".into())), "the list stays open while the domain is typed");
    assert_eq!(active_query("mail bob@x.org", 14), None, "an address without a leading @");
    assert_eq!(active_query("@bob@x@y", 8), None, "two more @ is no address");
    assert_eq!(active_query("@bob@x y", 8), None, "an address has no space");
    assert_eq!(active_query("@@x", 3), None);
}

#[test]
fn the_page_is_asked_once_typing_pauses_and_only_the_newest_answer_shows() {
    let mut p = Picker::default();
    assert_eq!(p.update("@a", 2, 0.0), None, "not while typing");
    assert_eq!(p.update("@an", 3, 0.1), None);
    let first = p.update("@an", 3, 0.1 + DEBOUNCE_SECS + 0.01);
    assert_eq!(first, Some(MentionOut::Search { id: "s-1".into(), q: "an".into() }));
    assert_eq!(p.update("@an", 3, 5.0), None, "the same query is asked once");
    // Typing goes on: an answer to the old query is dropped.
    p.update("@ann", 4, 5.0);
    let second = p.update("@ann", 4, 6.0);
    assert!(matches!(second, Some(MentionOut::Search { ref q, .. }) if q == "ann"));
    p.answer("s-1", vec![bob()]);
    assert!(!p.open(), "a stale answer shows nothing");
    p.answer("s-2", vec![ann(), bob()]);
    assert_eq!(p.rows.len(), 2);
}

#[test]
fn keys_move_through_rows_and_choose_writes_the_label() {
    let mut p = Picker::default();
    p.update("Hi @an", 6, 0.0);
    p.update("Hi @an", 6, 1.0);
    p.answer("s-1", vec![ann(), bob()]);
    assert_eq!(p.key(PickKey::Down), None);
    assert_eq!(p.highlight, 1);
    p.key(PickKey::Down);
    assert_eq!(p.highlight, 0, "Down wraps");
    p.key(PickKey::Up);
    let chosen = p.key(PickKey::Choose).expect("a row is chosen");
    assert_eq!(chosen.mention.id, "bob");
    let (text, caret) = p.take("Hi @an!", 6, &chosen);
    assert_eq!(text, "Hi @Bob !");
    assert_eq!(caret, "Hi @Bob ".chars().count());
    assert!(!p.open());
    assert_eq!(p.update(&text, caret, 9.0), None, "a finished mention does not ask again");
}

#[test]
fn escape_closes_the_picker_for_that_at_sign() {
    let mut p = Picker::default();
    p.update("@an", 3, 0.0);
    p.update("@an", 3, 1.0);
    p.answer("s-1", vec![ann()]);
    p.key(PickKey::Close);
    assert!(!p.open());
    assert_eq!(p.update("@ann", 4, 9.0), None, "closed for this @");
    p.update("@ann @b", 7, 20.0);
    assert!(p.update("@ann @b", 7, 21.0).is_some(), "a new @ asks again");
}

fn book(comment: Option<Comment>) -> Workbook {
    let mut wb = Workbook::new();
    if wb.sheets.is_empty() {
        wb.sheets.push(Arc::new(Sheet::new("Sheet1")));
    }
    if let Some(c) = comment {
        Arc::make_mut(&mut wb.sheets[0]).comments.insert(CellRef::new(1, 1), c);
    }
    wb
}

const ENTRY: &str = "{0A1B2C3D-0000-4000-8000-00000000ABCD}";

fn thread(text: &str, people: &[&Person]) -> Comment {
    let mut c = Comment {
        author: "Ada".into(),
        text: text.into(),
        replies: vec![],
        threaded: true,
        resolved: false,
        visible: false,
        dates: vec![],
        note_box: None,
        ids: vec![],
        mentions: vec![],
    };
    let list: Vec<Mention> = people.iter().map(|p| p.mention.clone()).collect();
    c.set_entry_mentions(0, &list, || ENTRY.into());
    c
}

#[test]
fn a_mention_is_sent_once_after_its_comment_is_committed() {
    let mut out = Outbox::default();
    out.expect(7, ENTRY, vec![ann().mention], 0.0);
    let empty = book(None);
    let done = book(Some(thread("@Ann Lee look", &[&ann()])));
    // A live step not run yet: the comment is not there.
    assert!(out.due(|_| Some(&empty), |_| true, 1.0).is_empty());
    // It ran, but the room has not confirmed it.
    assert!(out.due(|_| Some(&done), |_| false, 2.0).is_empty());
    let due = out.due(|_| Some(&done), |_| true, 3.0);
    assert_eq!(due.len(), 1);
    assert_eq!(due[0].mentions, vec![ann().mention]);
    assert!(out.due(|_| Some(&done), |_| true, 4.0).is_empty(), "sent once");
    // The same person in the same comment again (an edit): not sent again.
    out.expect(7, ENTRY, vec![ann().mention], 5.0);
    assert!(out.due(|_| Some(&done), |_| true, 6.0).is_empty());
}

#[test]
fn a_mention_edited_away_before_the_commit_is_not_sent_and_a_lost_step_is_given_up() {
    let mut out = Outbox::default();
    out.expect(7, ENTRY, vec![ann().mention, bob().mention], 0.0);
    let only_bob = book(Some(thread("@Bob look", &[&bob()])));
    let due = out.due(|_| Some(&only_bob), |_| true, 1.0);
    assert_eq!(due[0].mentions, vec![bob().mention]);
    out.expect(7, "{0A1B2C3D-0000-4000-8000-00000000FFFF}", vec![ann().mention], 2.0);
    assert!(out.waiting());
    out.due(|_| Some(&only_bob), |_| true, 2.0 + WAIT_SECS + 1.0);
    assert!(!out.waiting(), "a comment that never lands is given up");
}

#[test]
fn only_mentions_new_to_the_entry_count() {
    let before = [ann().mention];
    let params = json!({"text": "@Ann Lee and @Bob", "mentions": [ann().mention.to_json(), bob().mention.to_json()]});
    assert_eq!(new_mentions(&params, &before), vec![bob().mention]);
    let gone = json!({"text": "nobody", "mentions": [bob().mention.to_json()]});
    assert!(new_mentions(&gone, &[]).is_empty(), "a name not in the text is not sent");
}

#[test]
fn need_share_becomes_a_prompt_and_share_carries_the_comment() {
    let mut m = Mentions::default();
    let sends = m.sends(vec![Due { entry: ENTRY.into(), mentions: vec![ann().mention, bob().mention], text: "@Ann Lee @Bob".into() }]);
    let MentionOut::Send(req) = &sends[0] else { panic!("a send") };
    assert_eq!(req.anchor, anchor(ENTRY));
    assert_eq!(anchor_entry(&req.anchor), Some(ENTRY));
    assert!(m.answer_send(&req.id, &[], vec![bob().mention], vec![]).prompt);
    assert_eq!(m.prompts.len(), 1);
    assert!(!m.answer_send(&req.id, &[], vec![bob().mention], vec![]).prompt, "an answer counts once");
    let prompt = m.prompts.remove(0);
    let MentionOut::Share(share) = m.share(&prompt) else { panic!("a share") };
    assert_eq!((share.comment_id.as_str(), share.mentions.clone()), (ENTRY, vec![bob().mention]));
}

#[test]
fn many_mentions_go_in_several_sends() {
    let mut m = Mentions::default();
    let people: Vec<Mention> = (0..MAX_PER_SEND + 3).map(|i| Mention::new(MentionKind::User, &format!("u{i}"), &format!("U{i}")).unwrap()).collect();
    let sends = m.sends(vec![Due { entry: ENTRY.into(), mentions: people, text: String::new() }]);
    assert_eq!(sends.len(), 2);
}

#[test]
fn the_excerpt_is_cut_at_a_word() {
    let long = "word ".repeat(200);
    let e = excerpt(&long);
    assert!(e.chars().count() <= EXCERPT_CHARS + 1 && e.ends_with("word…"), "{e}");
    assert_eq!(excerpt(" short "), "short");
}

#[test]
fn page_codes_become_sentences_and_unknown_ones_say_unreachable() {
    for (code, text) in [
        ("disabled", DISABLED_TEXT),
        ("bad_request", BAD_REQUEST_TEXT),
        ("forbidden", FORBIDDEN_TEXT),
        ("not_found", NOT_FOUND_TEXT),
        ("busy", BUSY_TEXT),
        ("unavailable", UNAVAILABLE_TEXT),
        ("no_share_permission", NO_SHARE_PERMISSION_TEXT),
        ("mail_share_off", MAIL_SHARE_OFF_TEXT),
        ("share_failed", SHARE_FAILED_REASON_TEXT),
    ] {
        assert_eq!(error_text(code), text, "{code}");
    }
    assert_eq!(error_text("<b>x</b>"), UNAVAILABLE_TEXT, "a code we do not know is never shown raw");
    assert_eq!(skip_text("mail_failed"), Some(MAIL_FAILED_TEXT));
    assert_eq!(skip_text("notify_failed"), Some(NOTIFY_FAILED_TEXT));
    for quiet in ["self", "unknown", "invalid", "already_sent"] {
        assert_eq!(skip_text(quiet), None, "{quiet} is not worth telling");
    }
}

#[test]
fn people_not_told_are_named_by_their_label_not_their_id() {
    let mut m = Mentions::default();
    let sends = m.sends(vec![Due { entry: ENTRY.into(), mentions: vec![ann().mention, bob().mention], text: "@Ann Lee @Bob".into() }]);
    let MentionOut::Send(req) = &sends[0] else { panic!("a send") };
    let told = m.answer_send(&req.id, &[], vec![], vec![("ann".into(), "mail_failed".into()), ("bob".into(), "already_sent".into())]);
    assert_eq!(told.not_told, vec![("Ann Lee".to_owned(), MAIL_FAILED_TEXT)]);
    assert!(!told.prompt);
    let MentionOut::Share(share) = m.share(&SharePrompt { comment_id: ENTRY.into(), people: vec![bob().mention], excerpt: String::new() }) else {
        panic!("a share")
    };
    let failed = m.answer_share(&share.id, &[], vec![("bob".into(), "mail_share_off".into())]);
    assert_eq!(failed.not_told, vec![("Bob".to_owned(), MAIL_SHARE_OFF_TEXT)]);
    assert!(m.answer_share(&share.id, &[], vec![("bob".into(), "share_failed".into())]).not_told.is_empty(), "an answer counts once");
}

#[test]
fn the_same_focus_comment_again_is_not_acted_on() {
    let mut m = Mentions::default();
    assert!(m.host_focus(Some("c:A".into()), 1.0));
    m.focus = None;
    assert!(!m.host_focus(Some("c:A".into()), 2.0), "a repeated host message (page restore, closing share:false) keeps the person's place");
    assert!(m.focus.is_none());
    assert!(!m.host_focus(None, 3.0));
    assert!(m.host_focus(Some("c:B".into()), 4.0), "another comment is shown");
}

#[test]
fn the_codes_added_by_the_server_review_read_as_sentences() {
    assert_eq!(error_text("session_expired"), SESSION_EXPIRED_TEXT);
    assert_eq!(error_text("password_required"), PASSWORD_REQUIRED_TEXT);
    assert_eq!(error_text("rate_limited"), RATE_LIMITED_TEXT);
    assert_eq!(skip_text("rate_limited"), Some(RATE_LIMITED_TEXT), "a person told too often today is named");
    assert_eq!(skip_text("unknown"), None, "the server no longer sends it; were it to, it says nothing");
    for text in [SESSION_EXPIRED_TEXT, PASSWORD_REQUIRED_TEXT, RATE_LIMITED_TEXT, NOT_EMAILED_TEXT] {
        assert!(!text.contains('_'), "no raw code in {text}");
    }
}

#[test]
fn signed_out_on_the_desktop_names_the_launcher_and_the_web_keeps_its_page() {
    let desktop = error_text("signed_out");
    assert_ne!(desktop, UNAVAILABLE_TEXT, "a code this build knows");
    assert!(desktop.contains("udinCraft Launcher") && !desktop.contains("page"), "{desktop}");
    assert!(!desktop.contains('_'), "no raw code in {desktop}");
    assert!(error_text("session_expired").contains("reload the page"), "the web app's wording stays");
}

#[test]
fn a_user_notified_without_the_email_is_not_a_failed_mention() {
    let mut m = Mentions::default();
    let mail = Mention::new(MentionKind::Email, "guest@example.org", "Guest").unwrap();
    let sends = m.sends(vec![Due { entry: ENTRY.into(), mentions: vec![ann().mention, mail.clone()], text: "@Ann Lee @Guest".into() }]);
    let MentionOut::Send(req) = &sends[0] else { panic!("a send") };
    let told = m.answer_send(
        &req.id,
        &["ann".to_owned()],
        vec![],
        vec![("ann".into(), "mail_failed".into()), ("guest@example.org".into(), "mail_failed".into())],
    );
    assert_eq!(told.not_emailed, vec!["Ann Lee".to_owned()], "Ann got the notification: only the email is missing");
    assert_eq!(told.not_told, vec![("Guest".to_owned(), MAIL_FAILED_TEXT)], "the address was not reached at all");
}

#[test]
fn share_failures_for_self_or_invalid_say_nothing_and_new_reasons_are_named() {
    let mut m = Mentions::default();
    let prompt = SharePrompt { comment_id: ENTRY.into(), people: vec![ann().mention, bob().mention], excerpt: String::new() };
    let MentionOut::Share(share) = m.share(&prompt) else { panic!("a share") };
    let told = m.answer_share(
        &share.id,
        &["bob".to_owned()],
        vec![("ann".into(), "password_required".into()), ("bob".into(), "mail_failed".into()), ("ann".into(), "self".into())],
    );
    assert_eq!(told.not_told, vec![("Ann Lee".to_owned(), PASSWORD_REQUIRED_TEXT)]);
    assert_eq!(told.not_emailed, vec!["Bob".to_owned()]);
}

#[test]
fn access_unknown_to_the_caller_shows_no_hint() {
    let row = |access: Json| json!({"kind": "user", "id": "bob", "label": "Bob", "detail": "Nextcloud user", "access": access});
    assert!(!person_from_json(&row(json!(false))).expect("row").access, "known: no access, so the hint shows");
    assert!(person_from_json(&row(json!(true))).expect("row").access);
    // The page says null when the caller may not share the file: nobody knows, so no "can't open" hint.
    assert!(person_from_json(&row(Json::Null)).expect("row").access, "unknown: no hint");
    let missing = json!({"kind": "user", "id": "bob", "label": "Bob"});
    assert!(person_from_json(&missing).expect("row").access, "missing: no hint");
}
