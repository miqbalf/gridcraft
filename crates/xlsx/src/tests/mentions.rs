//! Mentions in threaded comments (MN1) survive a save and an open, and other apps show them.
//!
//! Format: the threaded comment's own `<mentions>` ([MS-XLSX] 2.6.211 `CT_ThreadedComment`,
//! 2.6.208 `CT_Mention`: `mentionpersonId`, `mentionId`, `startIndex`, `length`), each pointing
//! at a `<person>` of `xl/persons/person.xml` whose `userId` is the stable id `nc:<uid>` or
//! `mailto:<address>` (`providerId="None"`). The text keeps `@label`, so the legacy note other
//! apps read shows it too.

use std::io::Read as _;
use std::sync::Arc;

use gridcraft_core::CellRef;
use gridcraft_model::{Comment, Mention, MentionKind, Workbook};

use super::make_zip;
use crate::{read_xlsx, write_xlsx};

fn at(a: &str) -> CellRef {
    CellRef::parse(a).unwrap()
}

fn user(id: &str, label: &str) -> Mention {
    Mention::new(MentionKind::User, id, label).unwrap()
}

fn email(address: &str) -> Mention {
    Mention::new(MentionKind::Email, address, address).unwrap()
}

const THREAD_ID: &str = "{0A1B2C3D-0000-4000-8000-00000000ABCD}";
const REPLY_ID: &str = "{0A1B2C3D-0000-4000-8000-00000000ABCE}";

/// A threaded comment on B2 naming Ann (a Nextcloud user) and, in its reply, an address. The
/// thread's text has a non-ASCII word before the mention, so its place is not a byte offset.
fn book() -> Workbook {
    let mut wb = Workbook::new();
    let s = Arc::make_mut(&mut wb.sheets[0]);
    let mut c = Comment {
        author: "Ada".into(),
        text: "Größe 😀 @Ann Lee, please check".into(),
        replies: vec![("Bob".into(), "cc @guest@example.org".into())],
        threaded: true,
        resolved: false,
        visible: false,
        dates: vec![],
        note_box: None,
        ids: vec![],
        mentions: vec![],
    };
    c.set_entry_mentions(0, &[user("ann", "Ann Lee")], || THREAD_ID.into());
    c.set_entry_mentions(1, &[email("guest@example.org")], || REPLY_ID.into());
    s.comments.insert(at("B2"), c);
    wb
}

fn parts(bytes: &[u8]) -> Vec<(String, Vec<u8>)> {
    let mut z = zip::ZipArchive::new(std::io::Cursor::new(bytes)).unwrap();
    (0..z.len())
        .map(|i| {
            let mut f = z.by_index(i).unwrap();
            let mut v = Vec::new();
            f.read_to_end(&mut v).unwrap();
            (f.name().unwrap().to_string(), v)
        })
        .collect()
}

fn part(bytes: &[u8], name: &str) -> String {
    parts(bytes).into_iter().find(|(n, _)| n == name).map(|(_, v)| String::from_utf8(v).unwrap()).unwrap_or_default()
}

/// The package with `edit` applied to one part's text.
fn edited(bytes: &[u8], name: &str, edit: impl Fn(&str) -> String) -> Vec<u8> {
    let parts: Vec<(String, Vec<u8>)> =
        parts(bytes).into_iter().map(|(n, v)| if n == name { (n, edit(&String::from_utf8(v).unwrap()).into_bytes()) } else { (n, v) }).collect();
    let refs: Vec<(&str, &[u8])> = parts.iter().map(|(n, v)| (n.as_str(), v.as_slice())).collect();
    make_zip(&refs)
}

#[test]
fn mentions_and_their_entry_ids_survive_a_save_and_an_open() {
    let wb = book();
    let (back, _) = read_xlsx(&write_xlsx(&wb).unwrap()).unwrap();
    let before = &wb.sheets[0].comments[&at("B2")];
    let after = &back.sheets[0].comments[&at("B2")];
    assert_eq!(after.text, before.text, "the text keeps @label");
    assert_eq!(after.entry_mentions(0), before.entry_mentions(0));
    assert_eq!(after.entry_mentions(1), before.entry_mentions(1));
    assert_eq!(after.find_entry(THREAD_ID), Some(0), "the thread keeps its id: the mention's comment id");
    assert_eq!(after.find_entry(REPLY_ID), Some(1));
    // Twice: what was read writes the same way again.
    let (again, _) = read_xlsx(&write_xlsx(&back).unwrap()).unwrap();
    assert_eq!(again.sheets[0].comments[&at("B2")], *after);
}

#[test]
fn the_file_names_each_person_by_a_stable_id_and_marks_where_the_name_is() {
    let bytes = write_xlsx(&book()).unwrap();
    let persons = part(&bytes, "xl/persons/person.xml");
    assert!(persons.contains(r#"displayName="Ann Lee""#) && persons.contains(r#"userId="nc:ann""#), "{persons}");
    assert!(persons.contains(r#"userId="mailto:guest@example.org""#), "{persons}");
    let threaded = part(&bytes, "xl/threadedComments/threadedComment1.xml");
    assert!(threaded.contains(&format!(r#"id="{THREAD_ID}""#)), "{threaded}");
    // The mention's place counts UTF-16 units, as the format's text indexes do.
    let text = "Größe 😀 @Ann Lee, please check";
    let start = text[..text.find('@').unwrap()].encode_utf16().count();
    let mention = format!(r#"startIndex="{start}" length="{}""#, "@Ann Lee".encode_utf16().count());
    assert!(threaded.contains("<mentions><mention mentionpersonId=") && threaded.contains(&mention), "{threaded}");
    // Apps that read only the legacy note show the name as text.
    let legacy = part(&bytes, "xl/comments1.xml");
    assert!(legacy.contains("@Ann Lee") && legacy.contains("@guest@example.org"), "{legacy}");
}

#[test]
fn a_person_from_another_directory_reads_as_plain_text() {
    let bytes = edited(&write_xlsx(&book()).unwrap(), "xl/persons/person.xml", |x| x.replace("nc:ann", "S::ann@corp.example::4f2a"));
    let (back, _) = read_xlsx(&bytes).unwrap();
    let c = &back.sheets[0].comments[&at("B2")];
    assert!(c.text.contains("@Ann Lee"), "the name stays in the text");
    assert!(c.entry_mentions(0).is_empty(), "but it is no mention of ours");
    assert_eq!(c.entry_mentions(1).len(), 1, "the address in the reply still is");
}

#[test]
fn hostile_mentions_do_not_break_the_open() {
    let bytes = write_xlsx(&book()).unwrap();
    for bad in [
        r#"<mention mentionpersonId="{nope}" mentionId="{x}" startIndex="0" length="4"/>"#,
        r#"<mention mentionpersonId="{00000000-0000-4000-8002-000000000001}" startIndex="99999" length="99999"/>"#,
        r#"<mention/>"#,
    ] {
        let file = edited(&bytes, "xl/threadedComments/threadedComment1.xml", |x| {
            let start = x.find("<mentions>").unwrap() + "<mentions>".len();
            format!("{}{bad}{}", &x[..start], &x[start..])
        });
        let (back, _) = read_xlsx(&file).unwrap();
        let c = &back.sheets[0].comments[&at("B2")];
        assert!(c.text.contains("@Ann Lee"));
        assert!(c.entry_mentions(0).len() <= 2, "{bad}");
    }
}

#[test]
fn personal_information_removed_on_save_drops_who_was_mentioned() {
    let mut wb = book();
    wb.remove_personal_info = true;
    let bytes = write_xlsx(&wb).unwrap();
    assert!(!part(&bytes, "xl/persons/person.xml").contains("nc:ann"));
    let (back, _) = read_xlsx(&bytes).unwrap();
    let c = &back.sheets[0].comments[&at("B2")];
    assert!(c.text.contains("@Ann Lee") && c.mentions.is_empty());
}

#[test]
fn an_entry_keeps_its_id_after_its_mention_is_edited_away() {
    // A mail went out with c:<id>; the @label was then edited away. The link must still resolve.
    let mut wb = book();
    let c = Arc::make_mut(&mut wb.sheets[0]).comments.get_mut(&at("B2")).unwrap();
    c.text = "please check".into();
    c.set_entry_mentions(0, &[], String::new);
    assert!(c.entry_mentions(0).is_empty() && c.entry_id(0) == Some(THREAD_ID));
    let (back, _) = read_xlsx(&write_xlsx(&wb).unwrap()).unwrap();
    let (again, _) = read_xlsx(&write_xlsx(&back).unwrap()).unwrap();
    assert_eq!(again.sheets[0].comments[&at("B2")].find_entry(THREAD_ID), Some(0), "the id survives saves without a mention");
}

#[test]
fn a_book_whose_comments_never_had_ids_reads_back_as_it_was() {
    // The file's own deterministic ids are not ours to keep: a model without ids stays without.
    let mut wb = Workbook::new();
    let s = Arc::make_mut(&mut wb.sheets[0]);
    let c = Comment {
        author: "A".into(),
        text: "t".into(),
        replies: vec![("B".into(), "r".into())],
        threaded: true,
        resolved: false,
        visible: false,
        dates: vec![],
        note_box: None,
        ids: vec![],
        mentions: vec![],
    };
    s.comments.insert(at("A1"), c.clone());
    let (back, _) = read_xlsx(&write_xlsx(&wb).unwrap()).unwrap();
    assert_eq!(back.sheets[0].comments[&at("A1")], c);
}
