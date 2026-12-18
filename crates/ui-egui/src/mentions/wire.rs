//! The `gridcraft:` mention messages as JSON (MN1; the contract is craft_office's
//! `docs/superpowers/specs/2026-12-16-comment-mentions-design.md`): what the page sends is checked
//! field by field and capped, and what the app sends is built as the page reads it. Pure: the web
//! app's `mention` (wasm) posts and listens with it, and the desktop's mention host turns the
//! server's answers into these messages as the page does.

use gridcraft_engine::model::Mention;
use serde_json::{Value as Json, json};

use super::{MAX_ROWS, MentionIn, MentionOut, Person, Request, mentions_json, person_from_json};

const PREFIX: &str = "gridcraft:";
/// The longest `focusComment` anchor taken (the contract's 512).
const MAX_ANCHOR: usize = 512;
/// The longest error or reason kept.
const MAX_ERROR: usize = 200;
/// Most entries read from one answer's lists.
const MAX_LIST: usize = 50;

/// Whether `kind` (a message's `type`) is one this module reads; the listener checks it before
/// it serialises anything (`gridcraft:open` carries a whole workbook).
#[must_use]
pub fn wants(kind: &str) -> bool {
    matches!(
        kind.strip_prefix(PREFIX),
        Some(
            "host"
                | "mention-search-result"
                | "mention-search-failed"
                | "mention-send-result"
                | "mention-send-failed"
                | "mention-share-result"
                | "mention-share-failed"
        )
    )
}

/// One message from the page, or `None` when it is not a usable mention message.
#[must_use]
pub fn parse(json: &str) -> Option<MentionIn> {
    let v: Json = serde_json::from_str(json).ok()?;
    let kind = v.get("type")?.as_str()?.strip_prefix(PREFIX)?;
    match kind {
        "host" => Some(MentionIn::Host {
            // Only a literal `true` turns the picker on (never for a guest of a share link).
            mentions: v.get("mentions").and_then(Json::as_bool) == Some(true),
            focus_comment: v.get("focusComment").and_then(Json::as_str).filter(|a| !a.is_empty() && a.len() <= MAX_ANCHOR).map(str::to_owned),
        }),
        "mention-search-result" => Some(MentionIn::SearchResult {
            id: id(&v)?,
            people: list(&v, "people").iter().filter_map(person_from_json).take(MAX_ROWS).collect::<Vec<Person>>(),
        }),
        "mention-search-failed" => Some(MentionIn::SearchFailed { id: id(&v)? }),
        "mention-send-result" => Some(MentionIn::SendResult {
            id: id(&v)?,
            sent: ids(&v, "sent"),
            need_share: list(&v, "needShare").iter().filter_map(Mention::from_json).collect(),
            skipped: reasons(&v, "skipped"),
        }),
        "mention-send-failed" => Some(MentionIn::SendFailed { id: id(&v)?, error: error(&v) }),
        "mention-share-result" => Some(MentionIn::ShareResult { id: id(&v)?, sent: ids(&v, "sent"), failed: reasons(&v, "failed") }),
        "mention-share-failed" => Some(MentionIn::ShareFailed { id: id(&v)?, error: error(&v) }),
        _ => None,
    }
}

/// A message to the page as JSON.
#[must_use]
pub fn build(out: &MentionOut) -> String {
    let body = |kind: &str, r: &Request| {
        json!({
            "type": format!("{PREFIX}{kind}"),
            "id": r.id,
            "commentId": r.comment_id,
            "mentions": mentions_json(&r.mentions),
            "excerpt": r.excerpt,
            "anchor": r.anchor,
        })
    };
    match out {
        MentionOut::Search { id, q } => json!({"type": format!("{PREFIX}mention-search"), "id": id, "q": q}),
        MentionOut::Send(r) => body("mention-send", r),
        MentionOut::Share(r) => body("mention-share", r),
    }
    .to_string()
}

/// The request id: ours are `s-<n>` and `m-<n>`; anything else is not an answer to us.
fn id(v: &Json) -> Option<String> {
    let id = v.get("id")?.as_str()?;
    (!id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')).then(|| id.to_owned())
}

fn list<'a>(v: &'a Json, key: &str) -> &'a [Json] {
    v.get(key).and_then(Json::as_array).map_or(&[], |l| &l[..l.len().min(MAX_LIST)])
}

fn short(s: &str) -> String {
    s.chars().filter(|c| !c.is_control()).take(MAX_ERROR).collect()
}

fn error(v: &Json) -> String {
    v.get("error").and_then(Json::as_str).map_or_else(|| "unavailable".to_owned(), short)
}

/// A list of person ids (`sent`): strings only, each short.
fn ids(v: &Json, key: &str) -> Vec<String> {
    list(v, key).iter().filter_map(Json::as_str).map(short).collect()
}

/// `[{id, reason}]` as (who, why).
fn reasons(v: &Json, key: &str) -> Vec<(String, String)> {
    list(v, key)
        .iter()
        .filter_map(|e| Some((short(e.get("id")?.as_str()?), e.get("reason").and_then(Json::as_str).map(short).unwrap_or_default())))
        .collect()
}

#[cfg(test)]
mod tests;
