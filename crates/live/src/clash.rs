//! A range rewrite (a sort, Remove Duplicates, Text to Columns, a shift of cells, a move) racing
//! an edit inside its range, told to both people.
//!
//! The rewrite and the edit converge cell by cell, but the result can mix them: a value typed
//! into a row the sort moved stays where it was typed and now sits in another record. So the
//! rewriting peer writes a note in `meta` (`rw/<uid>`) with the range, by line ids, and how much
//! of everyone's history it had seen (the yrs state vector). Every other peer checks its own
//! cell writes against the note: one the rewriting peer had not seen that lies in the range, or
//! a formula that names the range, was made at the same time. That peer is told, and answers
//! with a note of its own (`clash/<uid>`) so the rewriting peer is told too.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};

use gridcraft_core::{CellRef, RangeRef};
use gridcraft_formula::ast::SheetSel;
use serde_json::{Value as Json, json};

use crate::doc::{Entry, GridDoc};
use crate::ids::{Id, parse_cell_key};
use crate::layout::Layout;

/// The `meta` key prefix of a rewrite's note.
pub(crate) const RW: &str = "rw/";
/// The `meta` key prefix of the answer to one.
pub(crate) const CLASH: &str = "clash/";
/// The most cell keys of this peer's own writes remembered for the check.
const LOG_MAX: usize = 200_000;
/// A write of more cells than this is remembered as the box around them.
const LIST_MAX: usize = 256;
/// The most of this peer's own rewrites remembered for their answers.
const MINE_MAX: usize = 64;

/// What a range rewrite did, as the notices say it, for the commands that rewrite a range.
#[must_use]
pub(crate) fn verb(command: &str) -> Option<&'static str> {
    Some(match command {
        "data.sort" | "data.sortAscending" | "data.sortDescending" => "sorted",
        "data.removeDuplicates" | "table.removeDuplicates" => "removed duplicates in",
        "data.textToColumns" => "split text to columns in",
        "home.insertCells" | "home.deleteCells" | "home.insertCopiedCells" => "shifted cells in",
        "range.move" => "moved cells in",
        _ => return None,
    })
}

/// Where one of this peer's writes went: the keys, or for a large write the box around them.
#[derive(Clone, Debug)]
enum Keys {
    List(Vec<String>),
    /// Top-left and bottom-right slots (row id, column id) when it was written.
    Box((Id, Id), (Id, Id)),
}

#[derive(Clone, Debug)]
struct Written {
    /// The yrs client that wrote it and its clock after the write.
    client: String,
    clock: u32,
    sheet: Id,
    keys: Keys,
}

/// A range as written in a note: the sheet and the slots of two corners.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Area {
    pub sheet: Id,
    pub from: (Id, Id),
    pub to: (Id, Id),
}

impl Area {
    /// Where the area is now, if both corners are still shown.
    fn now(&self, layout: &Layout) -> Option<(usize, RangeRef)> {
        let i = layout.sheet_index(self.sheet)?;
        let a = layout.cell_at(i, self.from.0, self.from.1)?;
        let b = layout.cell_at(i, self.to.0, self.to.1)?;
        Some((i, RangeRef::new(a, b)))
    }

    /// The box around `cells` (positions on sheet `i`).
    pub(crate) fn around(layout: &Layout, i: usize, cells: impl Iterator<Item = CellRef>) -> Option<Area> {
        let (mut r0, mut c0, mut r1, mut c1) = (u32::MAX, u32::MAX, 0, 0);
        let mut any = false;
        for c in cells {
            any = true;
            (r0, c0, r1, c1) = (r0.min(c.row), c0.min(c.col), r1.max(c.row), c1.max(c.col));
        }
        if !any {
            return None;
        }
        let sheet = layout.sheets.get(i)?.id;
        let from = layout.slot_at(i, CellRef::new(r0, c0))?;
        let to = layout.slot_at(i, CellRef::new(r1, c1))?;
        Some(Area { sheet, from, to })
    }

    fn to_json(&self) -> Json {
        json!({"s": self.sheet.text(), "r": [self.from.0.text(), self.to.0.text()], "c": [self.from.1.text(), self.to.1.text()]})
    }

    fn of_json(j: &Json) -> Option<Area> {
        let id = |v: &Json| v.as_str().and_then(Id::parse);
        let pair = |k: &str| -> Option<(Id, Id)> {
            let a = j.get(k)?.as_array()?;
            Some((id(a.first()?)?, id(a.get(1)?)?))
        };
        let (rows, cols) = (pair("r")?, pair("c")?);
        Some(Area { sheet: id(j.get("s")?)?, from: (rows.0, cols.0), to: (rows.1, cols.1) })
    }
}

/// A notice for the user: the other person's uid and the rest of the sentence after their name.
pub(crate) type Told = (String, String);

/// What this peer keeps for the check.
#[derive(Debug, Default)]
pub(crate) struct Clashes {
    log: VecDeque<Written>,
    logged: usize,
    /// Notes already looked at: key to the note's number.
    seen: HashMap<String, u64>,
    /// This peer's last rewrite and answer numbers.
    rewrites: u64,
    answers: u64,
    /// This peer's own rewrites by number: the verb and the range as the notice names it.
    mine: BTreeMap<u64, (String, String)>,
    /// Cells with a formula written at the same time as a rewrite of the cells it names: (sheet,
    /// cell key). Shown with a marker until the formula is written again.
    pub flagged: BTreeSet<(Id, String)>,
    /// Ranges told about lately, per author: the per-cell "also changed" notices inside them are
    /// left out (one notice for the range is enough).
    pub told: Vec<(String, Id, RangeRef)>,
}

impl Clashes {
    /// Notes this peer's write of `keys` on `sheet`, the replica's clock for `client` being
    /// `clock` after it.
    pub(crate) fn wrote(&mut self, client: &str, clock: u32, sheet: Id, keys: Vec<String>, layout: &Layout) {
        if keys.is_empty() {
            return;
        }
        let keys = if keys.len() > LIST_MAX {
            let slots: Vec<(Id, Id)> = keys.iter().filter_map(|k| parse_cell_key(k)).collect();
            let i = layout.sheet_index(sheet);
            let cells = slots.iter().filter_map(|(r, c)| i.and_then(|i| layout.cell_at(i, *r, *c)));
            match i.and_then(|i| Area::around(layout, i, cells)) {
                Some(a) => Keys::Box(a.from, a.to),
                None => return,
            }
        } else {
            Keys::List(keys)
        };
        self.logged += match &keys {
            Keys::List(k) => k.len(),
            Keys::Box(..) => 1,
        };
        self.log.push_back(Written { client: client.to_owned(), clock, sheet, keys });
        while self.logged > LOG_MAX {
            let Some(w) = self.log.pop_front() else { break };
            self.logged -= match &w.keys {
                Keys::List(k) => k.len(),
                Keys::Box(..) => 1,
            };
        }
        // Writing a cell again clears its marker (see `flagged`).
        if let Some(Written { keys: Keys::List(k), sheet, .. }) = self.log.back() {
            for key in k {
                self.flagged.remove(&(*sheet, key.clone()));
            }
        }
    }

    /// The note to write with a rewrite of `area` by `uid`, `seen` being the replica's state
    /// vector before it.
    pub(crate) fn note(&mut self, uid: &str, verb: &str, a1: &str, area: &Area, seen: &BTreeMap<String, u32>) -> Json {
        self.rewrites += 1;
        self.mine.insert(self.rewrites, (verb.to_owned(), a1.to_owned()));
        while self.mine.len() > MINE_MAX {
            self.mine.pop_first();
        }
        let sv: serde_json::Map<String, Json> = seen.iter().map(|(c, n)| (c.clone(), Json::from(n.to_string()))).collect();
        json!({"n": self.rewrites.to_string(), "by": uid, "verb": verb, "a1": a1, "at": area.to_json(), "sv": sv})
    }

    /// Looks at the notes in `doc` this peer has not looked at yet. Returns what to tell the user
    /// and the answers to write (key, JSON).
    pub(crate) fn check(
        &mut self,
        doc: &GridDoc,
        layout: &Layout,
        uid: &str,
        sheet_name: &dyn Fn(usize) -> Option<String>,
    ) -> (Vec<Told>, Vec<(String, Json)>) {
        let (mut told, mut answers) = (Vec::new(), Vec::new());
        for (key, note) in doc.meta_entries(RW) {
            let n = num(note.get("n"));
            if self.seen.get(&key).is_some_and(|s| *s >= n) {
                continue;
            }
            self.seen.insert(key.clone(), n);
            let by = note.get("by").and_then(Json::as_str).unwrap_or_default().to_owned();
            if by.is_empty() || by == uid {
                continue;
            }
            let (Some(area), Some(seen)) = (note.get("at").and_then(Area::of_json), note.get("sv").and_then(Json::as_object)) else { continue };
            let Some((i, range)) = area.now(layout) else { continue };
            let verb = note.get("verb").and_then(Json::as_str).unwrap_or("changed");
            let a1 = note.get("a1").and_then(Json::as_str).map_or_else(|| range.a1(), str::to_owned);
            let (inside, formulas) = self.hits(doc, layout, &area, i, range, seen, uid, sheet_name);
            if inside {
                told.push((by.clone(), format!("{verb} {a1} while you were editing it; check your changes.")));
                self.told.push((by.clone(), area.sheet, range));
            }
            if !formulas.is_empty() {
                told.push((
                    by.clone(),
                    format!("{verb} {a1} while you wrote a formula that refers to it ({}); check the formula.", cells_text(formulas.iter(), layout)),
                ));
            }
            if inside || !formulas.is_empty() {
                self.answers += 1;
                let f: Vec<Json> = formulas.iter().map(|(s, k)| json!([s.text(), k])).collect();
                answers.push((format!("{CLASH}{uid}"), json!({"n": self.answers.to_string(), "to": by, "rw": n.to_string(), "in": inside, "f": f})));
                self.flagged.extend(formulas);
            }
        }
        for (key, answer) in doc.meta_entries(CLASH) {
            let n = num(answer.get("n"));
            if self.seen.get(&key).is_some_and(|s| *s >= n) {
                continue;
            }
            self.seen.insert(key.clone(), n);
            let who = key.trim_start_matches(CLASH).to_owned();
            if answer.get("to").and_then(Json::as_str) != Some(uid) || who == uid {
                continue;
            }
            let Some((verb, a1)) = Some(num(answer.get("rw"))).and_then(|rw| self.mine.get(&rw)).cloned() else { continue };
            let what = verb.strip_suffix(" in").map_or_else(|| format!("{verb} it"), |v| format!("{v} in it"));
            if answer.get("in").and_then(Json::as_bool) == Some(true) {
                told.push((who.clone(), format!("was editing {a1} while you {what}; check your changes.")));
            }
            let formulas: Vec<(Id, String)> = answer
                .get("f")
                .and_then(Json::as_array)
                .into_iter()
                .flatten()
                .filter_map(|p| Some((Id::parse(p.get(0)?.as_str()?)?, p.get(1)?.as_str()?.to_owned())))
                .collect();
            if !formulas.is_empty() {
                told.push((
                    who,
                    format!("wrote a formula that refers to {a1} ({}) while you {what}; check the formula.", cells_text(formulas.iter(), layout)),
                ));
                self.flagged.extend(formulas);
            }
        }
        (told, answers)
    }

    /// Whether one of this peer's writes the note's author had not seen lies in the range, and
    /// the formula cells among them that name it.
    #[allow(clippy::too_many_arguments)]
    fn hits(
        &self,
        doc: &GridDoc,
        layout: &Layout,
        area: &Area,
        i: usize,
        range: RangeRef,
        seen: &serde_json::Map<String, Json>,
        uid: &str,
        sheet_name: &dyn Fn(usize) -> Option<String>,
    ) -> (bool, BTreeSet<(Id, String)>) {
        let (mut inside, mut formulas) = (false, BTreeSet::new());
        let name = sheet_name(i);
        for w in &self.log {
            let had = num(seen.get(&w.client));
            if u64::from(w.clock) <= had {
                continue;
            }
            let Some(wi) = layout.sheet_index(w.sheet) else { continue };
            match &w.keys {
                Keys::Box(a, b) => {
                    let corners = (layout.cell_at(wi, a.0, a.1), layout.cell_at(wi, b.0, b.1));
                    if let (true, (Some(a), Some(b))) = (w.sheet == area.sheet, corners) {
                        inside |= RangeRef::new(a, b).intersects(&range);
                    }
                }
                Keys::List(keys) => {
                    for key in keys {
                        let Some(at) = parse_cell_key(key).and_then(|(r, c)| layout.cell_at(wi, r, c)) else { continue };
                        if w.sheet == area.sheet && range.contains(at) {
                            inside = true;
                        }
                        let Entry::Set(c) = doc.cell(w.sheet, key) else { continue };
                        let Some(f) = c.f.as_deref().filter(|_| c.u.as_deref() == Some(uid)) else { continue };
                        let Ok(e) = gridcraft_formula::ids::parse_ids(f, w.sheet.0, layout) else { continue };
                        let names = e.references().iter().any(|r| {
                            let same = match &r.sheet {
                                SheetSel::Current => wi == i,
                                SheetSel::Named(n) => name.as_deref().is_some_and(|m| m.eq_ignore_ascii_case(n)),
                                SheetSel::Span(..) => true,
                            };
                            same && r.range().intersects(&range)
                        });
                        if names {
                            formulas.insert((w.sheet, key.clone()));
                        }
                    }
                }
            }
        }
        (inside, formulas)
    }

    /// Whether a per-cell notice by `uid` at `at` on `sheet` is covered by a range notice.
    pub(crate) fn covers(&self, uid: &str, sheet: Id, at: CellRef) -> bool {
        self.told.iter().any(|(u, s, r)| u == uid && *s == sheet && r.contains(at))
    }

    /// Forgets the ranges told about (once their notices are out).
    pub(crate) fn trim_told(&mut self) {
        let n = self.told.len();
        if n > 16 {
            self.told.drain(..n - 16);
        }
    }

    /// The marked cells as positions: (sheet index, cell).
    pub(crate) fn marked(&self, layout: &Layout) -> Vec<(usize, CellRef)> {
        self.flagged
            .iter()
            .filter_map(|(s, k)| {
                let i = layout.sheet_index(*s)?;
                let (r, c) = parse_cell_key(k)?;
                Some((i, layout.cell_at(i, r, c)?))
            })
            .collect()
    }
}

/// A number a note holds as text (yrs may hand a large integer back as a float).
fn num(v: Option<&Json>) -> u64 {
    v.and_then(Json::as_str).and_then(|s| s.parse().ok()).unwrap_or(0)
}

/// Up to three cells in A1 form, then how many more.
fn cells_text<'a>(cells: impl Iterator<Item = &'a (Id, String)>, layout: &Layout) -> String {
    let named: Vec<String> = cells
        .filter_map(|(s, k)| {
            let i = layout.sheet_index(*s)?;
            let (r, c) = parse_cell_key(k)?;
            Some(layout.cell_at(i, r, c)?.a1())
        })
        .collect();
    let mut text = named.iter().take(3).cloned().collect::<Vec<_>>().join(", ");
    if named.len() > 3 {
        text.push_str(&format!(" and {} more", named.len() - 3));
    }
    text
}
