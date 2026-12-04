//! A range rewrite (a sort, Remove Duplicates, Text to Columns, a shift of cells, a move) racing
//! an edit inside its range, told to both people.
//!
//! The rewrite and the edit converge cell by cell, but the result can mix them: a value typed
//! into a row the sort moved stays where it was typed and now sits in another record. So the
//! rewriting peer writes a note in `meta` (`rw/<uid>/<client>/<n>`, one key per rewrite) with the
//! command's own range, by line ids, and how much of everyone's history it had seen (the yrs
//! state vector). Every other peer checks its own cell writes against the note: one the
//! rewriting peer had not seen that lies in the range, or (after a shift or a move) a formula
//! that names the range, was made at the same time. That peer is told, and answers with a note
//! of its own (`clash/<uid>/<client>/<n>`) so the rewriting peer is told too. Each window keeps
//! its newest [`KEEP`] notes and answers in the room and removes older ones.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};

use gridcraft_core::{CellRef, RangeRef};
use gridcraft_engine::EditReport;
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
/// How many of its own notes, and of its own answers, a window leaves in the room: older ones are
/// removed as it writes new ones, so the room does not grow with every rewrite.
const KEEP: usize = 32;
/// Past this many keys looked at, those the room no longer holds are forgotten.
const LOOKED_MAX: usize = 1024;
/// The most notes the room holds, from every window: past it, any window writing a note removes
/// the oldest (those that had seen the least), so notes of windows that left go too. Answers to
/// notes no longer held go once the room holds more than this many answers. Windows writing at
/// the same time each prune what they see, so the room may hold one more per such window.
const ROOM_MAX: usize = 128;
/// The most clients a note's state vector names: past it, those heard from longest ago are left
/// out (a reader takes a client left out as not seen, so it errs towards telling).
const SV_MAX: usize = 256;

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

/// Whether a rewrite changes which cell holds what, so a reference written at the same time can
/// name the wrong one: shifts and moves. A sort or Remove Duplicates keeps every reference.
#[must_use]
pub(crate) fn moves_cells(command: &str) -> bool {
    matches!(command, "home.insertCells" | "home.deleteCells" | "home.insertCopiedCells" | "range.move")
}

/// A range parameter: `A1:C8`, or one cell.
fn param_range(r: &EditReport, key: &str) -> Option<RangeRef> {
    let t = r.params.get(key)?.as_str()?.trim();
    RangeRef::parse(t).or_else(|| CellRef::parse(t).map(RangeRef::cell))
}

/// The box around `cells`.
fn box_of(cells: impl Iterator<Item = CellRef>) -> Option<RangeRef> {
    cells.fold(None, |acc: Option<RangeRef>, c| Some(acc.map_or_else(|| RangeRef::cell(c), |b| b.union(&RangeRef::cell(c)))))
}

/// What a rewrite changed as its user sees it, on sheet `i`: the command's own range (the sort
/// or Remove Duplicates range; the shifted block down to its last moved cell; a move's source
/// and target; Text to Columns' source and output), never the formulas elsewhere it rewrote
/// because they named moved cells. Also the text the notices show. `None` when it wrote nothing
/// there.
///
/// `acted` is the range the command acted on when its parameters named none (the UI sends the
/// selection, not a `range`): the engine resolved it from the selection or the current region
/// before the command ran.
pub(crate) fn areas_of(layout: &Layout, r: &EditReport, i: usize, acted: Option<RangeRef>) -> Option<(Vec<Area>, String)> {
    let cells: Vec<CellRef> = r.cells.iter().filter(|(s, _)| *s == i).map(|(_, c)| *c).collect();
    let formula = |wb: &gridcraft_model::Workbook, c: CellRef| wb.sheet(i).and_then(|s| s.cell(c)).is_some_and(|c| c.formula.is_some());
    // Cells whose content moved, not formulas only rewritten to follow it.
    let moved = || cells.iter().copied().filter(|c| !(formula(&r.before, *c) && formula(&r.after, *c)));
    let range = param_range(r, "range").or(acted);
    let ranges: Vec<RangeRef> = match r.command.as_str() {
        "data.sort" | "data.sortAscending" | "data.sortDescending" | "data.removeDuplicates" | "table.removeDuplicates" => {
            range.or_else(|| box_of(moved())).into_iter().collect()
        }
        "data.textToColumns" => match range {
            Some(src) => {
                // The output starts at `destination` (by default the source's first cell) and
                // runs right over as many rows as the source has.
                let to = r.params.get("destination").and_then(Json::as_str).and_then(|t| CellRef::parse(t.rsplit('!').next().unwrap_or(t).trim()));
                let to = to.unwrap_or(src.start);
                let last = to.row.saturating_add(src.height() - 1);
                let out = box_of(cells.iter().copied().filter(|c| c.row >= to.row && c.row <= last && c.col >= to.col));
                match out {
                    Some(o) if o.intersects(&src) || to == src.start => vec![o.union(&src)],
                    Some(o) => vec![src, o],
                    None => vec![src],
                }
            }
            None => box_of(moved()).into_iter().collect(),
        },
        "home.insertCells" | "home.deleteCells" | "home.insertCopiedCells" => match range {
            Some(at) => {
                let across = matches!(r.params.get("shift").and_then(Json::as_str), Some("right" | "left"));
                let tail = box_of(cells.iter().copied().filter(|c| {
                    if across {
                        c.row >= at.start.row && c.row <= at.end.row && c.col >= at.start.col
                    } else {
                        c.col >= at.start.col && c.col <= at.end.col && c.row >= at.start.row
                    }
                }));
                vec![tail.map_or(at, |t| t.union(&at))]
            }
            None => box_of(moved()).into_iter().collect(),
        },
        "range.move" => {
            let to = r.params.get("to").and_then(Json::as_str).and_then(|t| CellRef::parse(t.trim()));
            match (range, to) {
                (Some(src), Some(to)) => {
                    let end = CellRef::new(to.row.saturating_add(src.height() - 1), to.col.saturating_add(src.width() - 1));
                    vec![src, RangeRef::new(to, end)]
                }
                _ => box_of(moved()).into_iter().collect(),
            }
        }
        _ => box_of(moved()).into_iter().collect(),
    };
    let areas: Vec<Area> = ranges.iter().filter_map(|g| Area::around(layout, i, [g.start, g.end].into_iter())).collect();
    if areas.is_empty() {
        return None;
    }
    let text = ranges.iter().map(RangeRef::a1).collect::<Vec<_>>().join(" and ");
    Some((areas, text))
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

/// What a rewrite leaves for the others: the `meta` key and the note.
pub(crate) type Note = (String, Json);

/// What this peer keeps for the check.
#[derive(Debug, Default)]
pub(crate) struct Clashes {
    log: VecDeque<Written>,
    logged: usize,
    /// Note and answer keys already looked at. Every key names one note or answer (author, yrs
    /// client, number), so a key looked at never needs looking at again.
    looked: HashSet<String>,
    /// This peer's last rewrite and answer numbers (per client: see [`next`](Self::next)).
    rewrites: u64,
    answers: u64,
    /// This peer's own rewrites by note key: the verb and the range as the notice names it.
    mine: BTreeMap<String, (String, String)>,
    /// Cells with a formula written at the same time as a rewrite of the cells it names: (sheet,
    /// cell key). Shown with a marker until anyone writes the cell again.
    pub flagged: BTreeSet<(Id, String)>,
    /// Ranges told about lately, per author: the per-cell "also changed" notices inside them are
    /// left out (one notice for the range is enough).
    pub told: Vec<(String, Id, RangeRef)>,
    /// Per yrs client: its clock when the engine last held everything the replica did, and when
    /// (a count of those moments) that clock last moved.
    heard: HashMap<String, (u32, u64)>,
    caught: u64,
}

/// The key of note or answer `n` by `uid` from yrs client `client`.
fn key_of(prefix: &str, uid: &str, client: &str, n: u64) -> String {
    format!("{prefix}{uid}/{client}/{n}")
}

/// The number at the end of a key.
fn n_of(key: &str) -> u64 {
    key.rsplit('/').next().and_then(|n| n.parse().ok()).unwrap_or(0)
}

impl Clashes {
    /// Notes this peer's write of `keys` on `sheet`, the replica's clock for `client` being
    /// `clock` after it.
    pub(crate) fn wrote(&mut self, client: &str, clock: u32, sheet: Id, keys: Vec<String>, layout: &Layout) {
        if keys.is_empty() {
            return;
        }
        // Writing a cell again clears its marker (see `flagged`).
        for key in &keys {
            self.flagged.remove(&(sheet, key.clone()));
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
    }

    /// Another peer wrote these cells: a mark on them is out of date.
    pub(crate) fn written_by_others(&mut self, sheet: Id, keys: &[String]) {
        for key in keys {
            self.flagged.remove(&(sheet, key.clone()));
        }
    }

    /// The next number for a note or answer by (`uid`, `client`): one past this window's last and
    /// past any the room already holds under that pair (a window reopened on the same client
    /// starts its count again).
    fn next(doc: &GridDoc, prefix: &str, uid: &str, client: &str, last: u64) -> u64 {
        let mine = format!("{prefix}{uid}/{client}/");
        let held = doc.meta_entries(&mine).iter().map(|(k, _)| n_of(k)).max().unwrap_or(0);
        last.max(held) + 1
    }

    /// The note to write with a rewrite of `areas` by `uid`, `seen` being the replica's state
    /// vector before it; `formulas`: whether a formula naming the areas is to be checked (a
    /// shift or a move changes what cells hold, so a reference written at the same time may
    /// name the wrong one). Also the keys of this peer's old notes to remove.
    ///
    /// `busy`: remote changes are in the replica that the engine has not applied (an undo group
    /// is open), so the command did not see them: the note names, for every other client, the
    /// clock at which the engine last held all the replica held.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn note(&mut self, doc: &GridDoc, uid: &str, verb: &str, areas: &[Area], formulas: bool, a1: &str, busy: bool) -> (Note, Vec<String>) {
        let client = doc.client_text();
        self.rewrites = Self::next(doc, RW, uid, &client, self.rewrites);
        let key = key_of(RW, uid, &client, self.rewrites);
        self.mine.insert(key.clone(), (verb.to_owned(), a1.to_owned()));
        while self.mine.len() > MINE_MAX {
            self.mine.pop_first();
        }
        let (sv, cut) = self.seen(doc, &client, busy);
        let at: Vec<Json> = areas.iter().map(Area::to_json).collect();
        let mut note = json!({"by": uid, "client": client, "verb": verb, "a1": a1, "at": at, "f": formulas, "sv": sv});
        if cut {
            note["cut"] = Json::Bool(true);
        }
        let mut stale = Self::stale_after(doc, RW, uid, &client, 1);
        for k in Self::room_stale(doc, &stale) {
            if !stale.contains(&k) {
                stale.push(k);
            }
        }
        ((key, note), stale)
    }

    /// The engine holds everything the replica holds: remembers each client's clock, for a note
    /// written while it does not (see [`note`](Self::note)), and which clients were heard from
    /// lately (see [`SV_MAX`]).
    pub(crate) fn caught_up(&mut self, doc: &GridDoc) {
        self.caught += 1;
        for (c, n) in doc.clocks() {
            let e = self.heard.entry(c).or_insert((n, self.caught));
            if e.0 != n {
                *e = (n, self.caught);
            }
        }
    }

    /// The state vector a note carries: how much of each client's history the command saw. At
    /// most [`SV_MAX`] clients (this one, then those heard from latest); `true` when some were
    /// left out.
    fn seen(&self, doc: &GridDoc, own: &str, busy: bool) -> (serde_json::Map<String, Json>, bool) {
        let mut clocks: Vec<(String, u32)> = doc
            .clocks()
            .into_iter()
            .map(|(c, n)| {
                let n = if busy && c != own { self.heard.get(&c).map_or(0, |h| h.0.min(n)) } else { n };
                (c, n)
            })
            .collect();
        let cut = clocks.len() > SV_MAX;
        if cut {
            let when = |c: &str| if c == own { u64::MAX } else { self.heard.get(c).map_or(0, |h| h.1) };
            clocks.sort_by(|a, b| when(&b.0).cmp(&when(&a.0)).then(b.1.cmp(&a.1)));
            clocks.truncate(SV_MAX);
        }
        (clocks.into_iter().map(|(c, n)| (c, Json::from(n.to_string()))).collect(), cut)
    }

    /// Notes and answers of any window to remove once one more note is written, `going` being
    /// keys already to be removed: past [`ROOM_MAX`] notes, the oldest (whose state vector adds
    /// up to least: a later note saw at least what an earlier one did); past [`ROOM_MAX`]
    /// answers, those to notes no longer held.
    fn room_stale(doc: &GridDoc, going: &[String]) -> Vec<String> {
        let notes: Vec<(String, Json)> = doc.meta_entries(RW).into_iter().filter(|(k, _)| !going.contains(k)).collect();
        let mut out = Vec::new();
        let over = (notes.len() + 1).saturating_sub(ROOM_MAX);
        let mut held: HashSet<String> = notes.iter().map(|(k, _)| k.clone()).collect();
        if over > 0 {
            let mut aged: Vec<(u64, String)> = notes
                .iter()
                .map(|(k, n)| (n.get("sv").and_then(Json::as_object).map_or(0, |sv| sv.values().map(|v| num(Some(v))).sum()), k.clone()))
                .collect();
            aged.sort_unstable();
            for (_, k) in aged.into_iter().take(over) {
                held.remove(&k);
                out.push(k);
            }
        }
        let answers = doc.meta_entries(CLASH);
        if answers.len() > ROOM_MAX {
            for (k, a) in answers {
                if a.get("rw").and_then(Json::as_str).is_none_or(|rw| !held.contains(rw)) && !going.contains(&k) {
                    out.push(k);
                }
            }
        }
        out
    }

    /// Looks at the notes and answers in `doc` this peer has not looked at yet. Returns what to
    /// tell the user, the answers to write (key, JSON) and old answers of this peer to remove.
    pub(crate) fn check(
        &mut self,
        doc: &GridDoc,
        layout: &Layout,
        uid: &str,
        sheet_name: &dyn Fn(usize) -> Option<String>,
    ) -> (Vec<Told>, Vec<Note>, Vec<String>) {
        let (mut told, mut answers) = (Vec::new(), Vec::new());
        let client = doc.client_text();
        let notes = doc.meta_entries(RW);
        for (key, note) in &notes {
            if !self.looked.insert(key.clone()) {
                continue;
            }
            let by = note.get("by").and_then(Json::as_str).unwrap_or_default().to_owned();
            // This window's own notes; another window of the same person is someone else.
            if by.is_empty() || (by == uid && note.get("client").and_then(Json::as_str) == Some(client.as_str())) {
                continue;
            }
            let Some(seen) = note.get("sv").and_then(Json::as_object) else { continue };
            let areas: Vec<(Area, usize, RangeRef)> = note
                .get("at")
                .and_then(Json::as_array)
                .into_iter()
                .flatten()
                .filter_map(Area::of_json)
                .filter_map(|a| a.now(layout).map(|(i, r)| (a, i, r)))
                .collect();
            if areas.is_empty() {
                continue;
            }
            let verb = note.get("verb").and_then(Json::as_str).unwrap_or("changed");
            let a1 = note.get("a1").and_then(Json::as_str).map_or_else(|| areas[0].2.a1(), str::to_owned);
            let check_formulas = note.get("f").and_then(Json::as_bool) == Some(true);
            let (inside, formulas) = self.hits(doc, layout, &areas, seen, check_formulas, uid, sheet_name);
            if inside {
                told.push((by.clone(), format!("{verb} {a1} while you were editing it; check your changes.")));
                self.told.extend(areas.iter().map(|(a, _, r)| (by.clone(), a.sheet, *r)));
            }
            if !formulas.is_empty() {
                told.push((
                    by.clone(),
                    format!("{verb} {a1} while you wrote a formula that refers to it ({}); check the formula.", cells_text(formulas.iter(), layout)),
                ));
            }
            if inside || !formulas.is_empty() {
                self.answers = Self::next(doc, CLASH, uid, &client, self.answers);
                let f: Vec<Json> = formulas.iter().map(|(s, k)| json!([s.text(), k])).collect();
                let answer = key_of(CLASH, uid, &client, self.answers);
                self.looked.insert(answer.clone());
                answers.push((answer, json!({"by": uid, "to": by, "rw": key, "in": inside, "f": f})));
                self.flagged.extend(formulas);
            }
        }
        let answered = doc.meta_entries(CLASH);
        for (key, answer) in &answered {
            if !self.looked.insert(key.clone()) {
                continue;
            }
            let who = answer.get("by").and_then(Json::as_str).unwrap_or_default().to_owned();
            if answer.get("to").and_then(Json::as_str) != Some(uid) || who.is_empty() {
                continue;
            }
            let Some((verb, a1)) = answer.get("rw").and_then(Json::as_str).and_then(|rw| self.mine.get(rw)).cloned() else { continue };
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
        // Keys the room no longer holds (pruned) need not be remembered.
        if self.looked.len() > LOOKED_MAX {
            let held: HashSet<&String> = notes.iter().chain(answered.iter()).map(|(k, _)| k).collect();
            self.looked.retain(|k| held.contains(k));
        }
        let stale = if answers.is_empty() { Vec::new() } else { Self::stale_after(doc, CLASH, uid, &client, answers.len()) };
        (told, answers, stale)
    }

    /// This pair's notes or answers to remove once `adding` more are written, keeping the newest
    /// [`KEEP`].
    fn stale_after(doc: &GridDoc, prefix: &str, uid: &str, client: &str, adding: usize) -> Vec<String> {
        let mut keys: Vec<(u64, String)> = doc.meta_entries(&format!("{prefix}{uid}/{client}/")).into_iter().map(|(k, _)| (n_of(&k), k)).collect();
        keys.sort_unstable();
        let n = (keys.len() + adding).saturating_sub(KEEP);
        keys.into_iter().take(n).map(|(_, k)| k).collect()
    }

    /// Whether one of this peer's writes the note's author had not seen lies in one of the
    /// areas, and (when `check_formulas`) the formula cells among them that name one.
    #[allow(clippy::too_many_arguments)]
    fn hits(
        &self,
        doc: &GridDoc,
        layout: &Layout,
        areas: &[(Area, usize, RangeRef)],
        seen: &serde_json::Map<String, Json>,
        check_formulas: bool,
        uid: &str,
        sheet_name: &dyn Fn(usize) -> Option<String>,
    ) -> (bool, BTreeSet<(Id, String)>) {
        let (mut inside, mut formulas) = (false, BTreeSet::new());
        let names: Vec<Option<String>> = areas.iter().map(|(_, i, _)| sheet_name(*i)).collect();
        for w in &self.log {
            let had = num(seen.get(&w.client));
            if u64::from(w.clock) <= had {
                continue;
            }
            let Some(wi) = layout.sheet_index(w.sheet) else { continue };
            match &w.keys {
                Keys::Box(a, b) => {
                    if let (Some(a), Some(b)) = (layout.cell_at(wi, a.0, a.1), layout.cell_at(wi, b.0, b.1)) {
                        let wrote = RangeRef::new(a, b);
                        inside |= areas.iter().any(|(area, _, r)| area.sheet == w.sheet && wrote.intersects(r));
                    }
                }
                Keys::List(keys) => {
                    for key in keys {
                        let Some(at) = parse_cell_key(key).and_then(|(r, c)| layout.cell_at(wi, r, c)) else { continue };
                        inside |= areas.iter().any(|(area, _, r)| area.sheet == w.sheet && r.contains(at));
                        if !check_formulas {
                            continue;
                        }
                        let Entry::Set(c) = doc.cell(w.sheet, key) else { continue };
                        let Some(f) = c.f.as_deref().filter(|_| c.u.as_deref() == Some(uid)) else { continue };
                        let Ok(e) = gridcraft_formula::ids::parse_ids(f, w.sheet.0, layout) else { continue };
                        let named = e.references().iter().any(|r| {
                            areas.iter().zip(&names).any(|((_, i, range), name)| {
                                let same = match &r.sheet {
                                    SheetSel::Current => wi == *i,
                                    SheetSel::Named(n) => name.as_deref().is_some_and(|m| m.eq_ignore_ascii_case(n)),
                                    SheetSel::Span(..) => true,
                                };
                                same && r.range().intersects(range)
                            })
                        });
                        if named {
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
