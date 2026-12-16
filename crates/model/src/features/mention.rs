//! Mentions in threaded comments (MN1): who a comment entry names with `@`.
//!
//! The text of a comment entry shows a mention as `@<label>`; the structured list beside the text
//! says who was meant, so a later edit of the label text does not change the person. A mention is
//! a Nextcloud account (`kind: user`, `id` = the uid) or an e-mail address (`kind: email`, `id` =
//! the lowercase address). In a file each maps to a stable person id: `nc:<uid>` or
//! `mailto:<address>` ([`Mention::person_id`]).

use serde::{Deserialize, Serialize};

use super::Comment;

/// The most mentions one comment entry keeps; more are dropped (hostile input).
pub const MAX_MENTIONS: usize = 50;
/// The longest label, in characters.
pub const MAX_LABEL_CHARS: usize = 128;
/// The longest Nextcloud uid, in characters.
pub const MAX_UID_CHARS: usize = 64;
/// The longest e-mail address, in bytes.
pub const MAX_EMAIL_BYTES: usize = 254;

/// What a mention names.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MentionKind {
    /// A Nextcloud account, by uid.
    User,
    /// An e-mail address.
    Email,
}

impl MentionKind {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Email => "email",
        }
    }

    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "user" => Some(Self::User),
            "email" => Some(Self::Email),
            _ => None,
        }
    }
}

/// One person a comment entry mentions.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Mention {
    pub kind: MentionKind,
    /// The Nextcloud uid, or the lowercase e-mail address.
    pub id: String,
    /// What the text shows after `@`.
    pub label: String,
}

impl Mention {
    /// A mention whose fields pass the checks ([`Mention::checked`]).
    #[must_use]
    pub fn new(kind: MentionKind, id: &str, label: &str) -> Option<Self> {
        Self { kind, id: id.to_owned(), label: label.to_owned() }.checked()
    }

    /// The mention with its id and label checked and tidied: the label trimmed, an e-mail
    /// address lowercased; `None` when a field is empty, too long or holds control characters,
    /// or an address is not one.
    #[must_use]
    pub fn checked(mut self) -> Option<Self> {
        self.label = self.label.trim().to_owned();
        if self.label.is_empty() || self.label.chars().count() > MAX_LABEL_CHARS || self.label.chars().any(char::is_control) {
            return None;
        }
        match self.kind {
            MentionKind::User => {
                let id = self.id.trim();
                if id.is_empty() || id.chars().count() > MAX_UID_CHARS || id.chars().any(char::is_control) {
                    return None;
                }
                self.id = id.to_owned();
            }
            MentionKind::Email => {
                let id = self.id.trim().to_lowercase();
                if !is_email(&id) {
                    return None;
                }
                self.id = id;
            }
        }
        Some(self)
    }

    /// A mention from its JSON shape `{kind, id, label}`, checked.
    #[must_use]
    pub fn from_json(v: &serde_json::Value) -> Option<Self> {
        let kind = MentionKind::parse(v.get("kind")?.as_str()?)?;
        Self::new(kind, v.get("id")?.as_str()?, v.get("label")?.as_str()?)
    }

    /// The JSON shape `{kind, id, label}` the host bridge and the commands use.
    #[must_use]
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({"kind": self.kind.as_str(), "id": self.id, "label": self.label})
    }

    /// The text the comment shows for this mention.
    #[must_use]
    pub fn token(&self) -> String {
        format!("@{}", self.label)
    }

    /// Who this is, whatever the label: two mentions with the same key name the same person.
    #[must_use]
    pub fn key(&self) -> (MentionKind, &str) {
        (self.kind, &self.id)
    }

    /// The stable person id written to a file: `nc:<uid>` or `mailto:<address>`.
    #[must_use]
    pub fn person_id(&self) -> String {
        match self.kind {
            MentionKind::User => format!("nc:{}", self.id),
            MentionKind::Email => format!("mailto:{}", self.id),
        }
    }

    /// The mention a file's person id names (see [`Mention::person_id`]); `None` for a person id
    /// of another kind (another office app's directory).
    #[must_use]
    pub fn from_person_id(person: &str, label: &str) -> Option<Self> {
        if let Some(uid) = person.strip_prefix("nc:") {
            Self::new(MentionKind::User, uid, label)
        } else if let Some(address) = person.strip_prefix("mailto:") {
            Self::new(MentionKind::Email, address, label)
        } else {
            None
        }
    }
}

/// Whether `s` looks like an e-mail address: one `@` with text on both sides, a dot in the
/// domain, no spaces or control characters.
#[must_use]
pub fn is_email(s: &str) -> bool {
    let Some((local, domain)) = s.split_once('@') else { return false };
    !s.is_empty()
        && s.len() <= MAX_EMAIL_BYTES
        && !local.is_empty()
        && !domain.is_empty()
        && !domain.contains('@')
        && domain.contains('.')
        && !domain.starts_with('.')
        && !domain.ends_with('.')
        && !s.chars().any(|c| c.is_whitespace() || c.is_control() || matches!(c, '<' | '>' | '"' | ',' | ';'))
}

/// The mentions of `list` whose `@label` the text still shows, each person once (the first
/// wins), at most [`MAX_MENTIONS`]. A mention whose label was edited away is no longer one.
#[must_use]
pub fn mentions_in(text: &str, list: &[Mention]) -> Vec<Mention> {
    let mut out: Vec<Mention> = Vec::new();
    for m in list {
        if out.len() >= MAX_MENTIONS {
            break;
        }
        let Some(m) = m.clone().checked() else { continue };
        if text.contains(&m.token()) && !out.iter().any(|o| o.key() == m.key()) {
            out.push(m);
        }
    }
    out
}

/// Whether `s` is a comment entry id: GUID-shaped, `{8-4-4-4-12}` hex digits in braces, as a
/// threaded comment's `id` in a file.
#[must_use]
pub fn is_entry_id(s: &str) -> bool {
    let Some(inner) = s.strip_prefix('{').and_then(|s| s.strip_suffix('}')) else { return false };
    let parts: Vec<&str> = inner.split('-').collect();
    parts.len() == 5 && parts.iter().zip([8, 4, 4, 4, 12]).all(|(p, n)| p.len() == n && p.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// A new GUID-shaped entry id ([`is_entry_id`]), unique in practice: the clock, a counter of
/// this process and the entry's author, text and place, hashed. Live editors each mint their
/// own; the clock and the text keep two windows apart.
#[must_use]
pub fn new_entry_id(author: &str, text: &str, k: usize) -> String {
    use std::hash::{Hash, Hasher};
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let now = gridcraft_core::date::unix_now_ms().unwrap_or(0.0);
    let half = |salt: u64| {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        (salt, seq, now.to_bits(), author, text, k).hash(&mut h);
        h.finish()
    };
    let (a, b) = (half(0x6d65_6e74), half(0x696f_6e73));
    format!("{{{:08X}-{:04X}-4{:03X}-8{:03X}-{:012X}}}", a >> 32, (a >> 16) & 0xFFFF, a & 0xFFF, b >> 52, b & 0xFFFF_FFFF_FFFF)
}

impl Comment {
    /// The thread and its replies: entry 0 is the thread, entry `i + 1` reply `i`.
    #[must_use]
    pub fn entry_count(&self) -> usize {
        1 + self.replies.len()
    }

    /// The text of entry `k`.
    #[must_use]
    pub fn entry_text(&self, k: usize) -> Option<&str> {
        if k == 0 { Some(&self.text) } else { self.replies.get(k - 1).map(|(_, t)| t.as_str()) }
    }

    /// The author of entry `k`.
    #[must_use]
    pub fn entry_author(&self, k: usize) -> Option<&str> {
        if k == 0 { Some(&self.author) } else { self.replies.get(k - 1).map(|(a, _)| a.as_str()) }
    }

    /// The stable id of entry `k`, when it has one.
    #[must_use]
    pub fn entry_id(&self, k: usize) -> Option<&str> {
        self.ids.get(k).map(String::as_str).filter(|s| !s.is_empty())
    }

    /// The people entry `k` mentions.
    #[must_use]
    pub fn entry_mentions(&self, k: usize) -> &[Mention] {
        self.mentions.get(k).map_or(&[], Vec::as_slice)
    }

    /// The entry with this id.
    #[must_use]
    pub fn find_entry(&self, id: &str) -> Option<usize> {
        (!id.is_empty()).then(|| self.ids.iter().position(|e| e == id)).flatten().filter(|k| *k < self.entry_count())
    }

    /// Gives entry `k` its id (unless it has one) and its mentions: those of `list` its text
    /// shows ([`mentions_in`]). Returns the entry's id.
    pub fn set_entry_mentions(&mut self, k: usize, list: &[Mention], id: impl FnOnce() -> String) -> Option<String> {
        let text = self.entry_text(k)?.to_owned();
        let kept = mentions_in(&text, list);
        if self.ids.len() <= k {
            self.ids.resize(k + 1, String::new());
        }
        if self.ids[k].is_empty() {
            self.ids[k] = id();
        }
        if self.mentions.len() <= k {
            self.mentions.resize(k + 1, Vec::new());
        }
        self.mentions[k] = kept;
        // Trailing empty entries are not kept, so a comment without mentions stays as it was.
        while self.mentions.last().is_some_and(Vec::is_empty) {
            self.mentions.pop();
        }
        Some(self.ids[k].clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user(id: &str, label: &str) -> Mention {
        Mention::new(MentionKind::User, id, label).expect("a mention")
    }

    #[test]
    fn a_label_edited_away_is_no_longer_a_mention_and_each_person_counts_once() {
        let ann = user("ann", "Ann Lee");
        let bob = user("bob", "Bob");
        let again = user("ann", "Ann");
        let kept = mentions_in("@Ann Lee and @Ann please check", &[ann.clone(), bob, again]);
        assert_eq!(kept, vec![ann], "Bob's label is not in the text, and Ann is named once");
    }

    #[test]
    fn bad_mentions_are_refused() {
        assert!(Mention::new(MentionKind::Email, "not an address", "x").is_none());
        assert!(Mention::new(MentionKind::User, "", "x").is_none());
        assert!(Mention::new(MentionKind::User, "ann", " ").is_none());
        assert!(Mention::new(MentionKind::User, "ann", "a\nb").is_none());
        let m = Mention::new(MentionKind::Email, "Ann@Example.ORG", "Ann").expect("an address");
        assert_eq!(m.id, "ann@example.org", "addresses are kept lowercase");
    }

    #[test]
    fn a_person_id_names_the_same_person_back() {
        for m in [user("ann", "Ann"), Mention::new(MentionKind::Email, "x@example.org", "x@example.org").unwrap()] {
            assert_eq!(Mention::from_person_id(&m.person_id(), &m.label), Some(m.clone()));
        }
        assert!(Mention::from_person_id("S::ann@example.org::abc", "Ann").is_none(), "another app's directory is not ours");
    }

    #[test]
    fn entry_mentions_keep_their_id_when_edited() {
        let mut c = Comment {
            author: "A".into(),
            text: "@Ann look".into(),
            replies: vec![("B".into(), "@Bob too".into())],
            threaded: true,
            resolved: false,
            visible: false,
            dates: vec![],
            note_box: None,
            ids: vec![],
            mentions: vec![],
        };
        let first = c.set_entry_mentions(1, &[user("bob", "Bob")], || "{00000000-0000-4000-8000-000000000001}".into()).unwrap();
        assert!(c.entry_id(0).is_none(), "the thread got no id it did not need");
        assert_eq!(c.find_entry(&first), Some(1));
        let again = c.set_entry_mentions(1, &[], || "{00000000-0000-4000-8000-000000000002}".into()).unwrap();
        assert_eq!(first, again, "an entry keeps its id");
        assert!(c.mentions.is_empty(), "no mentions left, nothing kept");
    }

    #[test]
    fn new_entry_ids_are_guid_shaped_and_differ() {
        let (a, b) = (new_entry_id("A", "t", 0), new_entry_id("A", "t", 0));
        assert!(is_entry_id(&a) && is_entry_id(&b));
        assert_ne!(a, b);
    }

    #[test]
    fn entry_ids_are_guid_shaped() {
        assert!(is_entry_id("{0A1B2C3D-0000-4000-8000-00000000ABCD}"));
        assert!(!is_entry_id("0A1B2C3D-0000-4000-8000-00000000ABCD"));
        assert!(!is_entry_id("{0A1B2C3D-0000-4000-8000-00000000ABCG}"));
    }
}
