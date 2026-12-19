//! Comment @mentions on the desktop (MN1): the picker, the notifications and "Share and mention"
//! of the web app, for the file of a live session, over craft_office's assist routes with the
//! udinCraft launcher's short-lived assist token instead of a browser session.
//!
//! - The token is the live session file's `"assist"` (`{"token", "expiresAt", …}`), which the
//!   launcher renews with the ticket; the file is read again every [`RELOAD_SECS`]. Mentions are on
//!   only while it holds a usable token for the session's `server` and `fileId`; without one (an
//!   older launcher or server, signed out, expired, or refused by the server) there is no picker
//!   and an `@` is plain text, as on a page without mentions.
//! - The requests are the editor page's (craft_office `src/mentions.js`): the same bodies, caps,
//!   timeout and answers, with the session's `fileId` added; the server's answer becomes the
//!   page's message ([`gridcraft_ui_egui::mentions::wire`]), so the window reads both alike. Only
//!   the routes differ: `/assist/v1/mentions/*`, the token in [`TOKEN_HEADER`].
//! - Each request runs on a thread of its own, never on the UI thread.
//! - Requests go only to the session's server, which must be https (http only on this computer),
//!   and follow no redirect. Neither the token nor a comment is ever logged; a failure logs its code.
//! - One difference from the page: a refused or missing token is [`SIGNED_OUT`] (sign in through
//!   the launcher), not the page's `session_expired`, which tells the user to reload a page the
//!   desktop does not have.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use gridcraft_ui_egui::mentions::{MentionHost, MentionIn, MentionInbox, MentionOut, Request, SIGNED_OUT, mentions_json, wire};
use serde_json::{Map, Value as Json, json};

/// The mention routes for the assist token, under the server's base URL. `index.php` works with
/// and without pretty URLs.
pub const SEARCH_PATH: &str = "/index.php/apps/craft_office/assist/v1/mentions/search";
pub const NOTIFY_PATH: &str = "/index.php/apps/craft_office/assist/v1/mentions/notify";
pub const SHARE_PATH: &str = "/index.php/apps/craft_office/assist/v1/mentions/share";
/// The header the token goes in (never the URL, so it stays out of access logs).
pub const TOKEN_HEADER: &str = "X-Craft-Assist-Token";
/// How often the session file is read for a renewed token, in seconds.
pub const RELOAD_SECS: f64 = 2.0;
/// The page's request timeout (`TIMEOUT_MS`).
const TIMEOUT: Duration = Duration::from_secs(20);
/// Largest answer read: eight people, or a few lists of ids.
const MAX_ANSWER_BYTES: u64 = 256 * 1024;
/// The page's caps (`LIMITS`, the same as the routes').
const MAX_Q: usize = 64;
const MAX_COMMENT_ID: usize = 128;
const MAX_ANCHOR: usize = 512;
const MAX_MENTIONS: usize = 10;
const MAX_PERSON_ID: usize = 254;
const MAX_LABEL: usize = 256;
const MAX_EXCERPT: usize = 4000;
/// Most people a search answer passes on (the page's `slice(0, 8)`).
const MAX_PEOPLE: usize = 8;

/// A usable token, where to use it, and the file it is for. No `Debug`: the token is a secret.
#[derive(Clone, PartialEq)]
pub struct Creds {
    pub server: String,
    pub token: String,
    pub file_id: u64,
}

/// The token in a live session file's `json`, if it is one this window can use at `now`: a
/// server on https (http only on this computer), the file's id, a token, and an expiry ahead.
#[must_use]
pub fn creds_from(json: &str, now: chrono::DateTime<chrono::Utc>) -> Option<Creds> {
    let v: Json = serde_json::from_str(json).ok()?;
    let server = v.get("server")?.as_str()?.trim_end_matches('/').to_owned();
    if !server_allowed(&server) {
        return None;
    }
    let file_id = v.get("fileId")?.as_u64().filter(|id| *id > 0)?;
    let a = v.get("assist")?;
    let token = a.get("token")?.as_str()?.to_owned();
    if token.is_empty() || token.len() > 4096 || !token.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b)) {
        return None;
    }
    let expires = chrono::DateTime::parse_from_rfc3339(a.get("expiresAt")?.as_str()?).ok()?;
    if expires.with_timezone(&chrono::Utc) <= now {
        return None;
    }
    Some(Creds { server, token, file_id })
}

/// https with a host, or http to this computer (a test server, the dev stack). No user info,
/// query or fragment.
#[must_use]
pub fn server_allowed(server: &str) -> bool {
    let (rest, local_only) = if let Some(r) = server.strip_prefix("https://") {
        (r, false)
    } else if let Some(r) = server.strip_prefix("http://") {
        (r, true)
    } else {
        return false;
    };
    let authority = rest.split('/').next().unwrap_or_default();
    if authority.is_empty() || authority.contains('@') || server.contains(['?', '#', ' ', '\\']) {
        return false;
    }
    let host = if let Some(v6) = authority.strip_prefix('[') {
        v6.split(']').next().unwrap_or_default()
    } else {
        authority.split(':').next().unwrap_or_default()
    };
    !host.is_empty() && (!local_only || matches!(host, "localhost" | "127.0.0.1" | "::1"))
}

/// One HTTP request: a GET with its query, or a POST with its JSON body.
#[derive(Clone, Debug, PartialEq)]
pub enum Call {
    Get { url: String, query: Vec<(String, String)> },
    Post { url: String, body: String },
}

/// The HTTP layer: sends `call` with the token header and gives the status and, for a 200, the
/// body; `Err` when no answer came. Errors carry nothing, so nothing can quote the token.
pub type Transport = Arc<dyn Fn(&Call, &str) -> Result<(u16, String), ()> + Send + Sync>;

/// An HTTP status as the page's error code (`errorCode`), except that signed out is the
/// desktop's [`SIGNED_OUT`].
#[must_use]
pub fn error_code(status: u16) -> &'static str {
    match status {
        // Signed out (the token expired or was refused), or the request token expired: the
        // launcher's sign-in gives a new one.
        401 | 412 => SIGNED_OUT,
        429 => "busy",
        400 => "bad_request",
        403 => "forbidden",
        404 => "not_found",
        _ => "unavailable",
    }
}

/// What a request came to: the page's message for the window (none for a request without a
/// usable id, which the page leaves unanswered too), and whether the server refused the token.
pub struct Answer {
    pub message: Option<MentionIn>,
    pub refused: bool,
}

/// The `kind` of the page's answer messages for `out`.
fn kind(out: &MentionOut) -> &'static str {
    match out {
        MentionOut::Search { .. } => "mention-search",
        MentionOut::Send(_) => "mention-send",
        MentionOut::Share(_) => "mention-share",
    }
}

fn id_of(out: &MentionOut) -> &str {
    match out {
        MentionOut::Search { id, .. } => id,
        MentionOut::Send(r) | MentionOut::Share(r) => &r.id,
    }
}

/// The page's message `<kind>-<suffix> {id, ...fields}`, as the window reads it.
fn message(kind: &str, suffix: &str, id: &str, fields: Map<String, Json>) -> Option<MentionIn> {
    let mut m = fields;
    m.insert("type".into(), json!(format!("gridcraft:{kind}-{suffix}")));
    m.insert("id".into(), json!(id));
    wire::parse(&Json::Object(m).to_string())
}

fn failed(kind: &str, id: &str, error: &str) -> Option<MentionIn> {
    let mut m = Map::new();
    m.insert("error".into(), json!(error));
    message(kind, "failed", id, m)
}

/// The notify or share body from a send or share (`commentBody`), or `None` when it is not one
/// the routes take.
fn comment_body(r: &Request, file_id: u64) -> Option<Json> {
    let mentions_ok = (1..=MAX_MENTIONS).contains(&r.mentions.len())
        && r.mentions.iter().all(|m| (1..=MAX_PERSON_ID).contains(&m.id.chars().count()) && m.label.chars().count() <= MAX_LABEL);
    let comment_ok = (1..=MAX_COMMENT_ID).contains(&r.comment_id.chars().count());
    if !mentions_ok || !comment_ok || r.anchor.chars().count() > MAX_ANCHOR {
        return None;
    }
    let excerpt: String = r.excerpt.chars().take(MAX_EXCERPT).collect();
    Some(json!({"fileId": file_id, "commentId": r.comment_id, "mentions": mentions_json(&r.mentions), "excerpt": excerpt, "anchor": r.anchor}))
}

/// The request for `out`, or `None` when the page would answer `bad_request` without asking.
fn call_for(creds: &Creds, out: &MentionOut) -> Option<Call> {
    let url = |path: &str| format!("{}{path}", creds.server);
    match out {
        MentionOut::Search { q, .. } => (q.chars().count() <= MAX_Q)
            .then(|| Call::Get { url: url(SEARCH_PATH), query: vec![("fileId".into(), creds.file_id.to_string()), ("q".into(), q.clone())] }),
        MentionOut::Send(r) => comment_body(r, creds.file_id).map(|b| Call::Post { url: url(NOTIFY_PATH), body: b.to_string() }),
        MentionOut::Share(r) => comment_body(r, creds.file_id).map(|b| Call::Post { url: url(SHARE_PATH), body: b.to_string() }),
    }
}

/// A successful answer's fields as the page passes them on, or `None` when a list is missing.
fn result_fields(out: &MentionOut, body: &Map<String, Json>) -> Option<Map<String, Json>> {
    let lists: &[&str] = match out {
        MentionOut::Search { .. } => &["people"],
        MentionOut::Send(_) => &["sent", "needShare", "skipped"],
        MentionOut::Share(_) => &["shared", "sent", "failed"],
    };
    let mut fields = Map::new();
    for key in lists {
        let list = body.get(*key)?.as_array()?;
        let list = if *key == "people" { list.iter().take(MAX_PEOPLE).cloned().collect() } else { list.clone() };
        fields.insert((*key).to_owned(), Json::Array(list));
    }
    Some(fields)
}

/// One request, answered as the editor page answers it (`createMentionHandler`).
pub fn answer(transport: &Transport, creds: &Creds, out: &MentionOut) -> Answer {
    let (kind, id) = (kind(out), id_of(out));
    let fail = |error: &str, refused: bool| {
        if !refused {
            log::warn!("mentions: {kind} failed: {error}");
        }
        Answer { message: failed(kind, id, error), refused }
    };
    let Some(call) = call_for(creds, out) else { return fail("bad_request", false) };
    let body = match transport(&call, &creds.token) {
        Ok((200, body)) => body,
        Ok((status, _)) => return fail(error_code(status), status == 401),
        Err(()) => return fail("unavailable", false),
    };
    let fields = serde_json::from_str::<Json>(&body).ok().and_then(|v| v.as_object().and_then(|o| result_fields(out, o)));
    match fields {
        Some(f) => Answer { message: message(kind, "result", id, f), refused: false },
        None => fail("unavailable", false),
    }
}

/// The token in use and those the server refused.
#[derive(Default)]
struct Shared {
    creds: Option<Creds>,
    /// Tokens the server answered 401 to: never used again, even while the file still holds them.
    refused: Vec<String>,
}

/// The desktop mention host for a live session: [`MentionNet::host`] goes to the app's services,
/// and [`MentionNet::frame`] runs once a frame.
pub struct MentionNet {
    session_file: PathBuf,
    transport: Transport,
    shared: Arc<Mutex<Shared>>,
    inbox: MentionInbox,
    ctx: egui::Context,
    /// What the window was last told: mentions on or off.
    told: Option<bool>,
    last_read: Option<f64>,
}

impl MentionNet {
    #[must_use]
    pub fn new(session_file: PathBuf, transport: Transport, ctx: egui::Context) -> MentionNet {
        MentionNet { session_file, transport, shared: Arc::default(), inbox: MentionInbox::default(), ctx, told: None, last_read: None }
    }

    /// The [`MentionHost`] for workbook `doc` (the live session's): each request runs on a thread
    /// of its own, and its answer comes through the inbox.
    #[must_use]
    pub fn host(&self, doc: u64) -> MentionHost {
        let (shared, transport, inbox, ctx) = (self.shared.clone(), self.transport.clone(), self.inbox.clone(), self.ctx.clone());
        let post = Box::new(move |out: &MentionOut| {
            let creds = shared.lock().unwrap_or_else(PoisonError::into_inner).creds.clone();
            let Some(creds) = creds else {
                // Signed out since the comment was written: said, with the launcher to sign in.
                if let Some(m) = failed(kind(out), id_of(out), SIGNED_OUT) {
                    inbox.lock().unwrap_or_else(PoisonError::into_inner).push(m);
                }
                return Ok(());
            };
            let (shared, transport, inbox, ctx, out) = (shared.clone(), transport.clone(), inbox.clone(), ctx.clone(), out.clone());
            std::thread::Builder::new()
                .name("mentions".into())
                .spawn(move || {
                    let a = answer(&transport, &creds, &out);
                    if a.refused {
                        let mut s = shared.lock().unwrap_or_else(PoisonError::into_inner);
                        s.refused.push(creds.token.clone());
                        if s.creds.as_ref().is_some_and(|c| c.token == creds.token) {
                            s.creds = None;
                        }
                    }
                    if let Some(m) = a.message {
                        inbox.lock().unwrap_or_else(PoisonError::into_inner).push(m);
                    }
                    ctx.request_repaint();
                })
                .map(|_| ())
                .map_err(|e| e.to_string())
        });
        MentionHost { post, inbox: self.inbox.clone(), doc: Some(doc) }
    }

    /// Once a frame (`now` in seconds): reads the session file every [`RELOAD_SECS`], and tells
    /// the window when mentions turn on or off.
    pub fn frame(&mut self, now: f64) {
        if self.last_read.is_none_or(|t| now - t >= RELOAD_SECS || now < t) {
            self.last_read = Some(now);
            self.reload(chrono::Utc::now());
        }
        let on = self.shared.lock().unwrap_or_else(PoisonError::into_inner).creds.is_some();
        if self.told != Some(on) {
            self.told = Some(on);
            log::info!("mentions: {}", if on { "on" } else { "off (no usable assist token)" });
            self.inbox.lock().unwrap_or_else(PoisonError::into_inner).push(MentionIn::Host { mentions: on, focus_comment: None });
            self.ctx.request_repaint();
        }
    }

    fn reload(&mut self, now: chrono::DateTime<chrono::Utc>) {
        // A session file is small; a large one is not the launcher's.
        let found = std::fs::metadata(&self.session_file)
            .ok()
            .filter(|m| m.len() <= 64 * 1024)
            .and_then(|_| std::fs::read_to_string(&self.session_file).ok())
            .and_then(|text| creds_from(&text, now));
        let mut s = self.shared.lock().unwrap_or_else(PoisonError::into_inner);
        s.creds = found.filter(|c| !s.refused.contains(&c.token));
        // Only the latest refusals matter: the launcher renews into a new token.
        let keep = s.refused.len().saturating_sub(8);
        s.refused.drain(..keep);
    }
}

/// The HTTPS layer (ureq, rustls): no redirect is followed, so the token goes nowhere else.
#[must_use]
pub fn https() -> Transport {
    Arc::new(|call: &Call, token: &str| {
        let agent: ureq::Agent =
            ureq::Agent::config_builder().timeout_global(Some(TIMEOUT)).http_status_as_error(false).max_redirects(0).build().into();
        let sent = match call {
            Call::Get { url, query } => {
                let mut req = agent.get(url).header(TOKEN_HEADER, token).header("Accept", "application/json");
                for (k, v) in query {
                    req = req.query(k, v);
                }
                req.call()
            }
            Call::Post { url, body } => agent
                .post(url)
                .header(TOKEN_HEADER, token)
                .header("Content-Type", "application/json")
                .header("Accept", "application/json")
                .send(body.as_str()),
        };
        let mut res = sent.map_err(|_| ())?;
        let status = res.status().as_u16();
        if status != 200 {
            return Ok((status, String::new()));
        }
        let text = res.body_mut().with_config().limit(MAX_ANSWER_BYTES).read_to_string().map_err(|_| ())?;
        Ok((status, text))
    })
}

#[cfg(test)]
mod tests;
