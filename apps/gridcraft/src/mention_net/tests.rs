use std::sync::{Arc, Mutex};

use gridcraft_engine::model::{Mention, MentionKind};
use gridcraft_ui_egui::mentions::{MentionIn, MentionOut, Request};
use serde_json::{Value as Json, json};

use super::*;

type Seen = Arc<Mutex<Vec<(Call, String)>>>;

/// A fake HTTP layer: records each call with its token and answers `status` with `body`.
fn fake(status: u16, body: Json) -> (Transport, Seen) {
    let seen = Seen::default();
    let log = seen.clone();
    let t: Transport = Arc::new(move |call: &Call, token: &str| {
        log.lock().unwrap().push((call.clone(), token.to_owned()));
        Ok((status, if status == 200 { body.to_string() } else { String::new() }))
    });
    (t, seen)
}

fn creds() -> Creds {
    Creds { server: "https://cloud.example".into(), token: "tok.1".into(), file_id: 42 }
}

fn ann() -> Mention {
    Mention::new(MentionKind::User, "ann", "Ann Lee").unwrap()
}

fn request() -> Request {
    Request {
        id: "m-1".into(),
        comment_id: "{6B29FC40-CA47-1067-B31D-00DD010662DA}".into(),
        mentions: vec![ann()],
        excerpt: "@Ann Lee look".into(),
        anchor: "c:{6B29FC40-CA47-1067-B31D-00DD010662DA}".into(),
    }
}

fn session_json(token: &str, expires: chrono::DateTime<chrono::Utc>) -> String {
    json!({"v": 1, "server": "https://cloud.example/", "fileId": 42, "ticket": "t", "relayUrl": "/craft", "room": "oc:42",
        "assist": {"token": token, "expiresAt": expires.to_rfc3339(), "proof": true, "ai": false}})
    .to_string()
}

#[test]
fn only_a_live_token_for_a_safe_server_and_a_file_is_used() {
    let now = chrono::Utc::now();
    let later = now + chrono::Duration::minutes(10);
    let c = creds_from(&session_json("tok.1", later), now).expect("a usable token");
    assert!(c.server == "https://cloud.example" && c.file_id == 42 && c.token == "tok.1");
    assert!(creds_from(&session_json("tok.1", now - chrono::Duration::seconds(1)), now).is_none(), "expired");
    assert!(creds_from(&session_json("bad token\n", later), now).is_none(), "not a token");
    let mut no_assist: Json = serde_json::from_str(&session_json("tok.1", later)).unwrap();
    no_assist.as_object_mut().unwrap().remove("assist");
    assert!(creds_from(&no_assist.to_string(), now).is_none(), "an older launcher passes none");
    let mut no_file: Json = serde_json::from_str(&session_json("tok.1", later)).unwrap();
    no_file.as_object_mut().unwrap().remove("fileId");
    assert!(creds_from(&no_file.to_string(), now).is_none(), "no file to mention in");
    let mut plain: Json = serde_json::from_str(&session_json("tok.1", later)).unwrap();
    plain["server"] = json!("http://cloud.example");
    assert!(creds_from(&plain.to_string(), now).is_none(), "the token never goes over plain http to another host");
    assert!(server_allowed("http://127.0.0.1:8080") && !server_allowed("https://u@cloud.example"));
}

#[test]
fn a_search_asks_the_token_route_for_the_session_file_and_passes_at_most_eight_people() {
    let people: Vec<Json> = (0..12)
        .map(|i| json!({"kind": "user", "id": format!("u{i}"), "label": format!("User {i}"), "detail": "Nextcloud user", "access": null}))
        .collect();
    let (t, seen) = fake(200, json!({"people": people}));
    let a = answer(&t, &creds(), &MentionOut::Search { id: "s-1".into(), q: "us".into() });
    let Some(MentionIn::SearchResult { id, people }) = a.message else { panic!("a result") };
    assert_eq!(id, "s-1");
    assert!(!people.is_empty() && people.len() <= 8);
    assert!(people[0].access, "unknown access reads as able to open it, as on the page");
    let seen = seen.lock().unwrap();
    let (Call::Get { url, query }, token) = &seen[0] else { panic!("a GET") };
    assert_eq!(url, &format!("https://cloud.example{SEARCH_PATH}"));
    assert!(url.contains("/assist/v1/mentions/search"));
    assert!(query.contains(&("fileId".into(), "42".into())) && query.contains(&("q".into(), "us".into())));
    assert_eq!(token, "tok.1", "the token goes in the header, not the URL");
    assert!(!url.contains("tok.1"));
}

#[test]
fn a_send_posts_the_pages_body_and_reads_need_share_and_skips() {
    let (t, seen) = fake(
        200,
        json!({"sent": ["ann"], "needShare": [{"kind": "user", "id": "bob", "label": "Bob"}],
        "skipped": [{"id": "ann", "reason": "mail_failed"}]}),
    );
    let a = answer(&t, &creds(), &MentionOut::Send(request()));
    let Some(MentionIn::SendResult { id, sent, need_share, skipped }) = a.message else { panic!("a result") };
    assert_eq!(id, "m-1");
    assert_eq!(sent, vec!["ann".to_owned()]);
    assert_eq!(need_share.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), vec!["bob"]);
    assert_eq!(skipped, vec![("ann".to_owned(), "mail_failed".to_owned())]);
    let seen = seen.lock().unwrap();
    let (Call::Post { url, body }, _) = &seen[0] else { panic!("a POST") };
    assert!(url.ends_with("/assist/v1/mentions/notify"));
    let body: Json = serde_json::from_str(body).unwrap();
    let r = request();
    assert_eq!(
        body,
        json!({"fileId": 42, "commentId": r.comment_id, "mentions": [{"kind": "user", "id": "ann", "label": "Ann Lee"}],
            "excerpt": r.excerpt, "anchor": r.anchor})
    );
}

#[test]
fn a_share_posts_to_the_share_route_and_reads_what_failed() {
    let (t, seen) = fake(200, json!({"shared": [], "sent": [], "failed": [{"id": "ann", "reason": "password_required"}]}));
    let a = answer(&t, &creds(), &MentionOut::Share(request()));
    assert_eq!(a.message, Some(MentionIn::ShareResult { id: "m-1".into(), sent: vec![], failed: vec![("ann".into(), "password_required".into())] }));
    let (Call::Post { url, .. }, _) = &seen.lock().unwrap()[0] else { panic!("a POST") };
    assert!(url.ends_with("/assist/v1/mentions/share"));
}

#[test]
fn statuses_become_the_pages_error_codes() {
    for (status, code) in [
        (401, "signed_out"),
        (412, "signed_out"),
        (429, "busy"),
        (400, "bad_request"),
        (403, "forbidden"),
        (404, "not_found"),
        (500, "unavailable"),
    ] {
        let (t, _) = fake(status, Json::Null);
        let a = answer(&t, &creds(), &MentionOut::Send(request()));
        assert_eq!(a.message, Some(MentionIn::SendFailed { id: "m-1".into(), error: code.into() }), "{status}");
        assert_eq!(a.refused, status == 401, "only a 401 refuses the token");
    }
    let (t, _) = fake(200, json!({"sent": []}));
    let a = answer(&t, &creds(), &MentionOut::Send(request()));
    assert_eq!(a.message, Some(MentionIn::SendFailed { id: "m-1".into(), error: "unavailable".into() }), "an answer without its lists");
    let down: Transport = Arc::new(|_: &Call, _: &str| Err(()));
    let a = answer(&down, &creds(), &MentionOut::Share(request()));
    assert_eq!(a.message, Some(MentionIn::ShareFailed { id: "m-1".into(), error: "unavailable".into() }));
    let (t, _) = fake(500, Json::Null);
    assert_eq!(
        answer(&t, &creds(), &MentionOut::Search { id: "s-2".into(), q: "a".into() }).message,
        Some(MentionIn::SearchFailed { id: "s-2".into() })
    );
}

#[test]
fn a_request_the_routes_would_refuse_is_never_sent() {
    let (t, seen) = fake(200, json!({}));
    let mut r = request();
    r.mentions = (0..11).map(|i| Mention::new(MentionKind::User, &format!("u{i}"), "U").unwrap()).collect();
    let a = answer(&t, &creds(), &MentionOut::Send(r));
    assert_eq!(a.message, Some(MentionIn::SendFailed { id: "m-1".into(), error: "bad_request".into() }));
    let long: String = "a".repeat(65);
    assert_eq!(answer(&t, &creds(), &MentionOut::Search { id: "s-1".into(), q: long }).message, Some(MentionIn::SearchFailed { id: "s-1".into() }));
    assert!(seen.lock().unwrap().is_empty());
}

fn dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("gridcraft-mention-net-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn hosts(net: &MentionNet) -> Vec<bool> {
    net.inbox.lock().unwrap().drain(..).filter_map(|m| if let MentionIn::Host { mentions, .. } = m { Some(mentions) } else { None }).collect()
}

/// Waits for the request thread's answer.
fn next_answer(net: &MentionNet) -> MentionIn {
    for _ in 0..500 {
        if let Some(m) = net.inbox.lock().unwrap().pop() {
            return m;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("no answer came");
}

/// A desktop window has no page to reload: every failure its host can give reads without one.
#[test]
fn no_desktop_failure_tells_the_user_to_reload_a_page() {
    for status in [400, 401, 403, 404, 412, 429, 500, 503] {
        let text = gridcraft_ui_egui::mentions::error_text(error_code(status));
        assert!(!text.contains("page"), "{status}: {text}");
    }
    let signed_out = gridcraft_ui_egui::mentions::error_text(error_code(401));
    assert!(signed_out.contains("udinCraft Launcher"), "a refused token sends the user to the launcher: {signed_out}");
}

#[test]
fn mentions_follow_the_launchers_token_and_a_refused_one_turns_them_off() {
    let d = dir("follow");
    let file = d.join("s.json");
    let later = chrono::Utc::now() + chrono::Duration::minutes(10);
    std::fs::write(&file, session_json("tok.1", later)).unwrap();
    let (t, seen) = fake(401, Json::Null);
    let mut net = MentionNet::new(file.clone(), t, egui::Context::default());
    net.frame(0.0);
    assert_eq!(hosts(&net), vec![true], "a usable token turns mentions on");
    let host = net.host(7);
    assert!(host.serves(7) && !host.serves(8), "only the live session's workbook");
    (host.post)(&MentionOut::Send(request())).unwrap();
    assert_eq!(next_answer(&net), MentionIn::SendFailed { id: "m-1".into(), error: "signed_out".into() });
    net.frame(0.5);
    assert_eq!(hosts(&net), vec![false], "the server refused the token: no picker");
    net.frame(5.0);
    assert!(hosts(&net).is_empty(), "the refused token stays unused while the file still holds it");
    // With no token, a send is answered at once and goes nowhere.
    (host.post)(&MentionOut::Send(request())).unwrap();
    assert_eq!(next_answer(&net), MentionIn::SendFailed { id: "m-1".into(), error: "signed_out".into() });
    assert_eq!(seen.lock().unwrap().len(), 1);
    // The launcher renews it.
    std::fs::write(&file, session_json("tok.2", later)).unwrap();
    net.frame(10.0);
    assert_eq!(hosts(&net), vec![true]);
    (host.post)(&MentionOut::Search { id: "s-1".into(), q: "a".into() }).unwrap();
    let _ = next_answer(&net);
    assert_eq!(seen.lock().unwrap().last().map(|(_, token)| token.clone()), Some("tok.2".into()), "the renewed token is used");
    // Signed out: the launcher drops the token from the file.
    let mut none: Json = serde_json::from_str(&session_json("tok.2", later)).unwrap();
    none.as_object_mut().unwrap().remove("assist");
    std::fs::write(&file, none.to_string()).unwrap();
    net.frame(20.0);
    assert_eq!(hosts(&net), vec![false]);
    let _ = std::fs::remove_dir_all(&d);
}
