//! Comment @mentions (MN1): the `@` picker in the comment editors, the mentions sent to the
//! hosting page once their comment is committed, and the "can't open this file" prompt.
//!
//! The page (craft_office) answers the bridge: [`MentionOut`] goes to it, [`MentionIn`] comes
//! back ([`MentionHost`]). Without a host, or until the host says `mentions: true`, there is no
//! picker and nothing is sent: an `@` is plain text.
//!
//! - Picker ([`Picker`]): typing `@` and up to 64 characters in a comment editor asks the page
//!   for people (`mention-search`, debounced); Up and Down move through the rows, Enter or Tab
//!   or a click takes one, Escape closes it. Taking one writes `@label ` in the text and keeps
//!   who it is beside the text (the comment's mention list), so editing the label later does not
//!   change who was meant.
//! - Sending ([`Outbox`]): each new mention goes to the page once per (comment id, person), after
//!   the comment is committed: at once on a window of its own, and in a live room only once the
//!   room has confirmed the step that wrote it.
//! - The page answers `needShare` for people who cannot open the file yet: the Comments pane
//!   asks "<name> can't open this file" with **Share and mention** (which shares, then sends) or
//!   Cancel (the comment stays, nobody is told).

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use gridcraft_engine::model::{Comment, Mention, MentionKind, Workbook};
use serde_json::Value as Json;

/// Longest query sent, in characters (the contract's 0..64).
pub const MAX_QUERY_CHARS: usize = 64;
/// Most rows a search shows.
pub const MAX_ROWS: usize = 8;
/// How long typing pauses before the page is asked, in seconds.
pub const DEBOUNCE_SECS: f64 = 0.25;
/// Most mentions one `mention-send` carries (the page's limit); more go in further calls.
pub const MAX_PER_SEND: usize = 10;
/// The longest excerpt sent, in characters.
pub const EXCERPT_CHARS: usize = 300;
/// How long a committed comment's mentions wait for the room before they are given up, seconds.
pub const WAIT_SECS: f64 = 120.0;

/// A row of the picker: who, what to show under the name, and whether they can open the file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Person {
    pub mention: Mention,
    /// The address, or "Nextcloud user".
    pub detail: String,
    /// False only when the page knows they cannot open this file now (the "can't open" hint). The page
    /// sends `null` to a caller who may not share the file: unknown reads as true, so no hint shows and the
    /// server's `needShare` decides.
    pub access: bool,
}

/// What the app asks of the page.
#[derive(Clone, Debug, PartialEq)]
pub enum MentionOut {
    /// `gridcraft:mention-search {id, q}`.
    Search { id: String, q: String },
    /// `gridcraft:mention-send {id, commentId, mentions, excerpt, anchor}`.
    Send(Request),
    /// `gridcraft:mention-share {id, commentId, mentions, excerpt, anchor}`.
    Share(Request),
}

/// The body of a send or a share.
#[derive(Clone, Debug, PartialEq)]
pub struct Request {
    pub id: String,
    pub comment_id: String,
    pub mentions: Vec<Mention>,
    pub excerpt: String,
    pub anchor: String,
}

/// What the page answers (or tells unasked).
#[derive(Clone, Debug, PartialEq)]
pub enum MentionIn {
    /// The `gridcraft:host` fields this feature reads: `mentions`, `focusComment`.
    Host {
        mentions: bool,
        focus_comment: Option<String>,
    },
    SearchResult {
        id: String,
        people: Vec<Person>,
    },
    SearchFailed {
        id: String,
    },
    /// `sent`: the ids told (a user here can also be in `skipped` with `mail_failed`: notified,
    /// not emailed).
    SendResult {
        id: String,
        sent: Vec<String>,
        need_share: Vec<Mention>,
        skipped: Vec<(String, String)>,
    },
    SendFailed {
        id: String,
        error: String,
    },
    ShareResult {
        id: String,
        sent: Vec<String>,
        failed: Vec<(String, String)>,
    },
    ShareFailed {
        id: String,
        error: String,
    },
}

/// The page's answers, waiting for the next frame.
pub type MentionInbox = Arc<Mutex<Vec<MentionIn>>>;
type Post = Box<dyn Fn(&MentionOut) -> Result<(), String>>;

/// The host's side of mentions: the hosting page (web, `?host=parent`), or the desktop's
/// craft_office routes for the file of a live session.
pub struct MentionHost {
    pub post: Post,
    pub inbox: MentionInbox,
    /// The workbook (`DocState::uid`) the host's file is, when it serves only that one (the
    /// desktop's live session: its server knows that file alone); `None` serves every workbook.
    pub doc: Option<u64>,
}

impl MentionHost {
    /// Whether comments in workbook `doc` get the picker and their mentions sent.
    #[must_use]
    pub fn serves(&self, doc: u64) -> bool {
        self.doc.is_none_or(|d| d == doc)
    }
}

/// The anchor of a comment entry, for the page's deep link (`focusComment`).
#[must_use]
pub fn anchor(comment_id: &str) -> String {
    format!("c:{comment_id}")
}

/// The comment entry an anchor names, when it is one of ours.
#[must_use]
pub fn anchor_entry(anchor: &str) -> Option<&str> {
    anchor.strip_prefix("c:").filter(|id| gridcraft_engine::model::is_entry_id(id))
}

/// Where an entry is: (sheet index, cell, entry index).
#[must_use]
pub fn find_entry(wb: &Workbook, id: &str) -> Option<(usize, gridcraft_engine::core::CellRef, usize)> {
    wb.sheets.iter().enumerate().find_map(|(si, s)| s.comments.iter().find_map(|(cell, c)| c.find_entry(id).map(|k| (si, *cell, k))))
}

/// The excerpt sent with a mention: the text, cut at a word to [`EXCERPT_CHARS`], with "…".
#[must_use]
pub fn excerpt(text: &str) -> String {
    let text = text.trim();
    if text.chars().count() <= EXCERPT_CHARS {
        return text.to_owned();
    }
    let cut: String = text.chars().take(EXCERPT_CHARS).collect();
    let at_word = cut.rfind(char::is_whitespace).filter(|i| *i > EXCERPT_CHARS / 2).map_or(cut.as_str(), |i| &cut[..i]);
    format!("{}…", at_word.trim_end())
}

// ---------------------------------------------------------------- the picker

/// The `@` being typed: the character index of the `@` and the text after it up to the caret.
/// Only an `@` at the start or after a space or an opening bracket counts (not one inside an
/// address), and the query is at most [`MAX_QUERY_CHARS`] characters with no line break. An
/// email address typed after the `@` (`@bob@x.org`) is one query, `bob@x.org`, so the page can
/// offer the address: the query then holds that one `@` and no space.
#[must_use]
pub fn active_query(text: &str, caret: usize) -> Option<(usize, String)> {
    let chars: Vec<char> = text.chars().collect();
    let caret = caret.min(chars.len());
    let mut i = caret;
    let mut inner = false;
    while i > 0 {
        i -= 1;
        let c = chars[i];
        if c == '\n' || caret - i > MAX_QUERY_CHARS + 1 || (inner && c.is_whitespace()) {
            return None;
        }
        if c == '@' {
            let starts = i == 0 || chars[i - 1].is_whitespace() || matches!(chars[i - 1], '(' | '[' | '{' | '"' | '\'');
            if !starts {
                // The `@` inside an address: look on for the one that starts the word.
                if inner {
                    return None;
                }
                inner = true;
                continue;
            }
            let q: String = chars[i + 1..caret].iter().collect();
            // A name is typed without a leading space; an address has no space at all.
            if q.starts_with(char::is_whitespace) || (inner && (q.starts_with('@') || q.contains(char::is_whitespace))) {
                return None;
            }
            return Some((i, q));
        }
    }
    None
}

/// The picker of one text field.
#[derive(Clone, Debug, Default)]
pub struct Picker {
    /// The field it belongs to.
    pub field: String,
    /// Character index of the `@`.
    pub at: usize,
    pub query: String,
    pub rows: Vec<Person>,
    pub highlight: usize,
    /// When the query last changed (seconds).
    changed_at: f64,
    /// The search asked for: (request id, query).
    asked: Option<(String, String)>,
    /// The `@` the person closed or completed: the picker stays shut for it.
    done_at: Option<usize>,
    /// Searches asked for, for their ids (`s-<n>`).
    seq: u64,
}

/// What a key did to an open picker.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PickKey {
    Up,
    Down,
    Choose,
    Close,
}

impl Picker {
    /// Moves the picker to another field, closed; request ids keep counting.
    pub fn for_field(&mut self, field: &str) {
        let seq = self.seq;
        *self = Picker { field: field.to_owned(), seq, ..Default::default() };
    }

    /// Whether the picker shows rows now.
    #[must_use]
    pub fn open(&self) -> bool {
        !self.rows.is_empty()
    }

    /// Follows the field's text and caret (a character index). Returns the search to ask for
    /// when typing has paused [`DEBOUNCE_SECS`] on a query not asked yet.
    pub fn update(&mut self, text: &str, caret: usize, now: f64) -> Option<MentionOut> {
        let Some((at, query)) = active_query(text, caret).filter(|(at, _)| Some(*at) != self.done_at) else {
            self.close_rows();
            if active_query(text, caret).is_none() {
                self.done_at = None;
            }
            return None;
        };
        if at != self.at || query != self.query {
            self.at = at;
            self.query = query;
            self.changed_at = now;
        }
        let asked = self.asked.as_ref().is_some_and(|(_, q)| *q == self.query);
        if asked || now - self.changed_at < DEBOUNCE_SECS {
            return None;
        }
        self.seq += 1;
        let id = format!("s-{}", self.seq);
        self.asked = Some((id.clone(), self.query.clone()));
        Some(MentionOut::Search { id, q: self.query.chars().take(MAX_QUERY_CHARS).collect() })
    }

    /// How long until a search is due, in seconds, while one waits for typing to pause.
    #[must_use]
    pub fn due_in(&self, now: f64) -> Option<f64> {
        let asked = self.asked.as_ref().is_some_and(|(_, q)| *q == self.query);
        (!asked && self.done_at != Some(self.at)).then(|| (self.changed_at + DEBOUNCE_SECS - now).max(0.0))
    }

    /// The page's answer: shown when it answers the newest search, else dropped.
    pub fn answer(&mut self, id: &str, people: Vec<Person>) {
        if self.asked.as_ref().is_some_and(|(asked, _)| asked == id) {
            self.rows = people.into_iter().take(MAX_ROWS).collect();
            self.highlight = 0;
            // No one by that name with a space typed: it was not a mention.
            if self.rows.is_empty() && self.query.contains(char::is_whitespace) {
                self.done_at = Some(self.at);
            }
        }
    }

    /// A key while rows show. `Choose` gives the row to take.
    pub fn key(&mut self, key: PickKey) -> Option<Person> {
        if self.rows.is_empty() {
            return None;
        }
        match key {
            PickKey::Up => self.highlight = self.highlight.checked_sub(1).unwrap_or(self.rows.len() - 1),
            PickKey::Down => self.highlight = (self.highlight + 1) % self.rows.len(),
            PickKey::Choose => return self.rows.get(self.highlight).cloned(),
            PickKey::Close => {
                self.done_at = Some(self.at);
                self.close_rows();
            }
        }
        None
    }

    /// Takes `person` at the `@` being typed: the text with `@query` replaced by `@label `, and
    /// the caret after it (a character index).
    pub fn take(&mut self, text: &str, caret: usize, person: &Person) -> (String, usize) {
        let chars: Vec<char> = text.chars().collect();
        let (at, end) = (self.at.min(chars.len()), caret.clamp(self.at, chars.len()));
        let token = format!("{} ", person.mention.token());
        let mut out: String = chars[..at].iter().collect();
        out.push_str(&token);
        out.extend(&chars[end..]);
        self.done_at = Some(at);
        self.close_rows();
        (out, at + token.chars().count())
    }

    fn close_rows(&mut self) {
        self.rows.clear();
        self.highlight = 0;
    }
}

// ---------------------------------------------------------------- sending

/// A committed comment entry's new mentions, waiting to be sent.
#[derive(Clone, Debug)]
struct Pending {
    doc: u64,
    entry: String,
    mentions: Vec<Mention>,
    since: f64,
}

/// The mentions waiting for their comment to be committed, and those already sent.
#[derive(Debug, Default)]
pub struct Outbox {
    pending: Vec<Pending>,
    /// (comment id, kind, person id) sent from this window.
    sent: HashSet<(String, MentionKind, String)>,
}

/// A send that is due: the entry, the mentions to send and the entry's text now.
#[derive(Clone, Debug, PartialEq)]
pub struct Due {
    pub entry: String,
    pub mentions: Vec<Mention>,
    pub text: String,
}

impl Outbox {
    /// After a comment command: `entry` of workbook `doc` will hold `mentions`, which it did not
    /// before.
    pub fn expect(&mut self, doc: u64, entry: &str, mentions: Vec<Mention>, now: f64) {
        if mentions.is_empty() || entry.is_empty() {
            return;
        }
        self.pending.push(Pending { doc, entry: entry.to_owned(), mentions, since: now });
    }

    /// Whether mentions wait to be sent.
    #[must_use]
    pub fn waiting(&self) -> bool {
        !self.pending.is_empty()
    }

    /// The sends due now. `workbook(doc)` is the workbook as this window has it; `settled(doc)`
    /// says whether everything this window wrote to it is committed (no live room, or the room
    /// confirmed every edit). A mention goes once its entry is there with it and the workbook is
    /// settled, and never twice for the same comment and person.
    pub fn due<'a>(&mut self, workbook: impl Fn(u64) -> Option<&'a Workbook>, settled: impl Fn(u64) -> bool, now: f64) -> Vec<Due> {
        let mut out = Vec::new();
        let mut keep = Vec::new();
        for p in std::mem::take(&mut self.pending) {
            let entry = workbook(p.doc)
                .and_then(|wb| find_entry(wb, &p.entry).and_then(|(si, cell, k)| Some((wb.sheets.get(si)?.comments.get(&cell)?.clone(), k))));
            match entry {
                Some((c, k)) if settled(p.doc) => {
                    if let Some(due) = self.take_due(&p, &c, k) {
                        out.push(due);
                    }
                }
                // Not committed yet (a queued or unconfirmed step): wait, but not for ever (a step
                // the room took back never lands).
                _ if now - p.since < WAIT_SECS => keep.push(p),
                _ => log::warn!("a comment's mentions were not sent: the comment was not committed"),
            }
        }
        self.pending = keep;
        out
    }

    /// The mentions of `p` the entry still has, not sent before; marks them sent.
    fn take_due(&mut self, p: &Pending, c: &Comment, k: usize) -> Option<Due> {
        let now_in: Vec<Mention> = c.entry_mentions(k).to_vec();
        let mut mentions = Vec::new();
        for m in &p.mentions {
            if now_in.iter().any(|n| n.key() == m.key()) && self.sent.insert((p.entry.clone(), m.kind, m.id.clone())) {
                mentions.push(now_in.iter().find(|n| n.key() == m.key()).cloned().unwrap_or_else(|| m.clone()));
            }
        }
        (!mentions.is_empty()).then(|| Due { entry: p.entry.clone(), mentions, text: c.entry_text(k).unwrap_or_default().to_owned() })
    }
}

/// The new mentions of a comment command: those `params` asks for that the text shows, minus
/// those the entry had before (`before`).
#[must_use]
pub fn new_mentions(params: &Json, before: &[Mention]) -> Vec<Mention> {
    let text = params.get("text").and_then(Json::as_str).unwrap_or_default();
    let asked: Vec<Mention> =
        params.get("mentions").and_then(Json::as_array).map(|l| l.iter().filter_map(Mention::from_json).collect()).unwrap_or_default();
    gridcraft_engine::model::mentions_in(text, &asked).into_iter().filter(|m| !before.iter().any(|b| b.key() == m.key())).collect()
}

/// A prompt in the Comments pane: these people can't open the file yet.
#[derive(Clone, Debug, PartialEq)]
pub struct SharePrompt {
    pub comment_id: String,
    pub people: Vec<Mention>,
    pub excerpt: String,
}

/// All of the window's mention state.
#[derive(Default)]
pub struct Mentions {
    /// The host said `mentions: true`.
    pub enabled: bool,
    pub picker: Picker,
    /// The people chosen in each field's text, by field.
    pub drafts: HashMap<String, Vec<Mention>>,
    pub outbox: Outbox,
    /// Sends and shares asked for, by request id.
    asked: HashMap<String, Asked>,
    pub prompts: Vec<SharePrompt>,
    /// A comment the page asked to show (`focusComment`), and since when (seconds).
    pub focus: Option<(String, f64)>,
    /// The last `focusComment` taken: the page repeats it (a restored page, the closing host
    /// message), and the same value again must not move the person's place.
    last_focus: Option<String>,
    /// The entry the Comments pane shows marked, and whether it still has to scroll to it.
    pub shown: Option<String>,
    pub scroll: bool,
    seq: u64,
}

impl Mentions {
    /// A request id: `m-<n>`.
    pub fn next_id(&mut self) -> String {
        self.seq += 1;
        format!("m-{}", self.seq)
    }

    /// The sends for what is due, each at most [`MAX_PER_SEND`] mentions.
    pub fn sends(&mut self, due: Vec<Due>) -> Vec<MentionOut> {
        let mut out = Vec::new();
        for d in due {
            let excerpt = excerpt(&d.text);
            for chunk in d.mentions.chunks(MAX_PER_SEND) {
                let id = self.next_id();
                self.asked.insert(id.clone(), Asked { comment_id: d.entry.clone(), excerpt: excerpt.clone(), mentions: chunk.to_vec() });
                out.push(MentionOut::Send(Request {
                    id,
                    comment_id: d.entry.clone(),
                    mentions: chunk.to_vec(),
                    excerpt: excerpt.clone(),
                    anchor: anchor(&d.entry),
                }));
            }
        }
        out
    }

    /// The share for a prompt the person accepted.
    pub fn share(&mut self, prompt: &SharePrompt) -> MentionOut {
        let id = self.next_id();
        self.asked
            .insert(id.clone(), Asked { comment_id: prompt.comment_id.clone(), excerpt: prompt.excerpt.clone(), mentions: prompt.people.clone() });
        MentionOut::Share(Request {
            id,
            comment_id: prompt.comment_id.clone(),
            mentions: prompt.people.clone(),
            excerpt: prompt.excerpt.clone(),
            anchor: anchor(&prompt.comment_id),
        })
    }

    /// The page answered a send: people who cannot open the file become a prompt, and those it
    /// could not reach are named by their label with why ([`skip_text`]). A person in `sent`
    /// whose email failed was notified: only the email is missing ([`Told::not_emailed`]).
    pub fn answer_send(&mut self, id: &str, sent: &[String], need_share: Vec<Mention>, skipped: Vec<(String, String)>) -> Told {
        let Some(asked) = self.asked.remove(id) else { return Told::default() };
        let mut told = told(&asked.mentions, sent, &skipped, skip_text);
        let people: Vec<Mention> = need_share
            .into_iter()
            .filter_map(Mention::checked)
            .map(|m| asked.mentions.iter().find(|a| a.key() == m.key()).cloned().unwrap_or(m))
            .collect();
        told.prompt = !people.is_empty();
        if told.prompt {
            self.prompts.push(SharePrompt { comment_id: asked.comment_id, people, excerpt: asked.excerpt });
        }
        told
    }

    /// The page answered a share: the people it could not share with or tell, by label, with
    /// why ([`share_text`]).
    pub fn answer_share(&mut self, id: &str, sent: &[String], failed: Vec<(String, String)>) -> Told {
        let Some(asked) = self.asked.remove(id) else { return Told::default() };
        told(&asked.mentions, sent, &failed, share_text)
    }

    /// The page failed a request: forget it. Whether it was ours.
    pub fn answered(&mut self, id: &str) -> bool {
        self.asked.remove(id).is_some()
    }

    /// The host's `focusComment`: taken (true) when it is a new value.
    pub fn host_focus(&mut self, focus: Option<String>, now: f64) -> bool {
        let Some(f) = focus.filter(|f| self.last_focus.as_ref() != Some(f)) else { return false };
        self.last_focus = Some(f.clone());
        self.focus = Some((f, now));
        true
    }
}

/// A send or share asked for: its comment, excerpt and the people in it.
#[derive(Clone, Debug)]
struct Asked {
    comment_id: String,
    excerpt: String,
    mentions: Vec<Mention>,
}

/// What a send's or share's answer asks the window to show.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Told {
    /// A "can't open this file" prompt was added.
    pub prompt: bool,
    /// People not reached: (label, why).
    pub not_told: Vec<(String, &'static str)>,
    /// People notified whose email could not be sent: labels.
    pub not_emailed: Vec<String>,
}

/// The labels of the people an answer's reasons name: a `mail_failed` for someone in `sent` is
/// "notified, not emailed"; any other reason `text` gives a sentence for is "not told". A person
/// the request did not name is left out (the page's id is never shown).
fn told(mentions: &[Mention], sent: &[String], reasons: &[(String, String)], text: fn(&str) -> Option<&'static str>) -> Told {
    let mut out = Told::default();
    for (who, why) in reasons {
        let Some(m) = mentions.iter().find(|m| m.id == *who) else { continue };
        if why == "mail_failed" && sent.contains(who) {
            out.not_emailed.push(m.label.clone());
        } else if let Some(t) = text(why) {
            out.not_told.push((m.label.clone(), t));
        }
    }
    out
}

/// Told when the page could not send or share at all: `{error}` is [`error_text`].
pub const SEND_FAILED_TEXT: &str = "The mention could not be sent: {error}";
/// Told for each person not reached: `{error}` is [`skip_text`].
pub const NOT_TOLD_TEXT: &str = "{name} was not told: {error}";
/// Told for each person the file could not be shared with: `{error}` is [`error_text`].
pub const SHARE_FAILED_TEXT: &str = "Couldn't share with {name}: {error}";
pub const DISABLED_TEXT: &str = "mentions are turned off on this server";
pub const BAD_REQUEST_TEXT: &str = "the server did not accept the request";
pub const FORBIDDEN_TEXT: &str = "you are not allowed to do that";
pub const NOT_FOUND_TEXT: &str = "the file was not found";
pub const BUSY_TEXT: &str = "the server is busy, try again in a moment";
pub const UNAVAILABLE_TEXT: &str = "the server could not be reached";
pub const NO_SHARE_PERMISSION_TEXT: &str = "you are not allowed to share this file";
pub const MAIL_SHARE_OFF_TEXT: &str = "sharing by email is turned off on this server";
pub const SHARE_FAILED_REASON_TEXT: &str = "the file could not be shared";
pub const NOTIFY_FAILED_TEXT: &str = "the notification could not be delivered";
pub const MAIL_FAILED_TEXT: &str = "the email could not be sent";
pub const SESSION_EXPIRED_TEXT: &str = "your session has expired, reload the page and try again";
/// The desktop's assist token is missing, expired or refused ([`SIGNED_OUT`]): there is no page
/// to reload, the launcher signs in again.
pub const SIGNED_OUT_TEXT: &str = "you're signed out, sign in through udinCraft Launcher";
/// The desktop host's code for a missing or refused assist token (the page says
/// `session_expired` instead).
pub const SIGNED_OUT: &str = "signed_out";
pub const PASSWORD_REQUIRED_TEXT: &str = "this server needs a password for sharing by email";
pub const RATE_LIMITED_TEXT: &str = "they have already been told about this file many times today";
/// Told for each person notified whose email could not be sent.
pub const NOT_EMAILED_TEXT: &str = "{name} was notified, but the email could not be sent.";

/// The sentence for a page's error code; a code this build does not know reads as unreachable
/// (it is never shown raw).
#[must_use]
pub fn error_text(code: &str) -> &'static str {
    match code {
        "disabled" => DISABLED_TEXT,
        "bad_request" => BAD_REQUEST_TEXT,
        "forbidden" => FORBIDDEN_TEXT,
        "not_found" => NOT_FOUND_TEXT,
        "busy" => BUSY_TEXT,
        "session_expired" => SESSION_EXPIRED_TEXT,
        SIGNED_OUT => SIGNED_OUT_TEXT,
        "password_required" => PASSWORD_REQUIRED_TEXT,
        "rate_limited" => RATE_LIMITED_TEXT,
        "no_share_permission" => NO_SHARE_PERMISSION_TEXT,
        "mail_share_off" => MAIL_SHARE_OFF_TEXT,
        "share_failed" => SHARE_FAILED_REASON_TEXT,
        _ => UNAVAILABLE_TEXT,
    }
}

/// Why one person was skipped by a send, when it is worth telling: the notification or the email
/// did not go out, or they were told too often today. `self`, `invalid` and `already_sent` (and
/// any code this build does not know) are not told.
#[must_use]
pub fn skip_text(reason: &str) -> Option<&'static str> {
    match reason {
        "notify_failed" => Some(NOTIFY_FAILED_TEXT),
        "mail_failed" => Some(MAIL_FAILED_TEXT),
        "rate_limited" => Some(RATE_LIMITED_TEXT),
        _ => None,
    }
}

/// Why a share failed for one person: `self` and `invalid` are not told, the send's reasons read
/// as for a send, any other code as [`error_text`].
#[must_use]
pub fn share_text(reason: &str) -> Option<&'static str> {
    match reason {
        "self" | "invalid" => None,
        "notify_failed" | "mail_failed" | "rate_limited" => skip_text(reason),
        other => Some(error_text(other)),
    }
}

/// `{kind, id, label}` for each mention.
#[must_use]
pub fn mentions_json(list: &[Mention]) -> Json {
    Json::Array(list.iter().map(Mention::to_json).collect())
}

/// A picker row from the page's `{kind, id, label, detail, access}`.
#[must_use]
pub fn person_from_json(v: &Json) -> Option<Person> {
    let mention = Mention::from_json(v)?;
    let detail = v.get("detail").and_then(Json::as_str).unwrap_or_default().chars().take(200).collect();
    Some(Person { mention, detail, access: v.get("access").and_then(Json::as_bool).unwrap_or(true) })
}

pub mod wire;

#[cfg(test)]
mod tests;
