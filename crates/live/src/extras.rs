//! What an exclusive step changes outside the cells: the room's `"extras"` root (live revision 3,
//! steps design 2.10).
//!
//! A step runs one command on the whole workbook. What it changes in cells, formats, row and
//! column information and default sizes travels as the ordinary free writes; everything else is
//! one value per key here:
//!
//! - `wb/sheets`: the tabs in order, each `{id, name}`. A base sheet keeps `Id::base(i)`; a sheet
//!   a step added has an id minted in its author's space. Absent: the base file's tabs.
//! - `sheet/<id>/<part>`: one sheet's merges, freeze, filter, rules, … ([`SHEET_PARTS`]).
//! - `sheet/<id>/obj/<kind>/<n>`: one chart, picture, shape, slicer or form control, each its
//!   own value ([`OBJ_KINDS`]), and `sheet/<id>/objorder` the sheet's objects in order: a change
//!   to one object never sends the others (review I3).
//! - `wb/<part>`: a workbook setting ([`WB_PARTS`]).
//!
//! The file is the truth for a key until the key exists; after that the value wins. A value is
//! `{"at": n, "v": {...}}`: `v` holds the part's fields as the model's own serde writes them, and
//! `at` the op-log length when it was written. Positions inside `v` (a merged range, a rule's
//! range, a name's reference) are in the row and column frame of that moment; reading the value
//! moves them through the rows and columns inserted or deleted since, with the engine's own code
//! for an insert or delete ([`gridcraft_engine::live::insert_lines_into`]), so a value written
//! before a row insert lands where a live window, which saw the insert happen, has it.
//!
//! Not carried: `preserved` (unmodelled file content, never serialised), each window's own view
//! (zoom, scroll, gridlines, …) and the workbook's active sheet.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use gridcraft_engine::{DocState, Session, Trust};
use gridcraft_formula::ids::Lookup;
use gridcraft_model::{Sheet, Workbook};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::axis::{Axis, AxisKind};
use crate::ids::Id;
use crate::layout::Layout;
use crate::op::Op;

/// The tab list's key.
pub const SHEETS_KEY: &str = "wb/sheets";

/// A sheet's parts: the key's last segment and the `Sheet` fields (serde names) it holds.
pub const SHEET_PARTS: &[(&str, &[&str])] = &[
    ("merges", &["merges"]),
    ("freeze", &["freeze"]),
    ("filter", &["autofilter"]),
    ("cf", &["cond_formats"]),
    ("validation", &["validations"]),
    ("tab", &["tab_color", "visibility", "summary_below", "summary_right", "right_to_left"]),
    ("tables", &["tables"]),
    ("cellpics", &["cell_pictures"]),
    ("comments", &["comments"]),
    ("links", &["hyperlinks"]),
    ("sparklines", &["sparklines"]),
    ("pivots", &["pivots"]),
    ("print", &["print"]),
    ("protect", &["protection", "edit_ranges"]),
];

/// The workbook's parts: the key's last segment and the `Workbook` fields it holds.
pub const WB_PARTS: &[(&str, &[&str])] = &[
    ("names", &["names"]),
    ("theme", &["theme"]),
    ("date_system", &["date_system"]),
    ("calc", &["calc"]),
    ("personal", &["remove_personal_info"]),
    ("props", &["props"]),
    ("protect", &["protected_structure", "structure_password"]),
    ("custom_lists", &["custom_lists"]),
    ("cell_styles", &["cell_styles"]),
    ("phonetics", &["phonetics"]),
    ("vba", &["vba_project", "csv_delimiter"]),
    ("macros", &["macros", "macros_unread"]),
];

/// One tab of `wb/sheets`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SheetEntry {
    /// The sheet's id, base 36.
    pub id: String,
    pub name: String,
}

impl SheetEntry {
    #[must_use]
    pub fn id(&self) -> Option<Id> {
        Id::parse(&self.id)
    }
}

/// The key of a sheet's part.
#[must_use]
pub fn sheet_key(sheet: Id, part: &str) -> String {
    format!("sheet/{}/{part}", sheet.text())
}

/// The key of a workbook part.
#[must_use]
pub fn wb_key(part: &str) -> String {
    format!("wb/{part}")
}

/// What a key names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Key<'a> {
    Sheets,
    Sheet(Id, &'a str),
    Wb(&'a str),
    /// One drawing object of a sheet: its kind ([`OBJ_KINDS`]) and its id.
    Obj(Id, &'a str, u32),
    /// A sheet's objects in order: `[[kind, id], …]`.
    ObjOrder(Id),
}

/// The kinds of drawing object a sheet holds, each a value of its own.
pub const OBJ_KINDS: [&str; 5] = ["chart", "image", "shape", "slicer", "control"];

/// The key of one object.
#[must_use]
pub fn obj_key(sheet: Id, kind: &str, id: u32) -> String {
    format!("sheet/{}/obj/{kind}/{id}", sheet.text())
}

/// The key of a sheet's object order.
#[must_use]
pub fn order_key(sheet: Id) -> String {
    format!("sheet/{}/objorder", sheet.text())
}

/// A sheet's objects of `kind`, in order, as (id, model serde).
fn objs_of(sh: &Sheet, kind: &str) -> Vec<(u32, Value)> {
    fn each<T: Serialize>(v: &[T], id: impl Fn(&T) -> u32) -> Vec<(u32, Value)> {
        v.iter().map(|o| (id(o), serde_json::to_value(o).unwrap_or(Value::Null))).collect()
    }
    match kind {
        "chart" => each(&sh.charts, |o| o.id),
        "image" => each(&sh.images, |o| o.id),
        "shape" => each(&sh.shapes, |o| o.id),
        "slicer" => each(&sh.slicers, |o| o.id),
        "control" => each(&sh.controls, |o| o.id),
        _ => Vec::new(),
    }
}

/// Puts `items` as the sheet's objects of `kind`. All or nothing.
fn set_objs(sh: &mut Sheet, kind: &str, items: Vec<Value>) -> Result<(), String> {
    fn read<T: serde::de::DeserializeOwned>(items: Vec<Value>) -> Result<Vec<T>, String> {
        items.into_iter().map(|v| serde_json::from_value(v).map_err(|e| e.to_string())).collect()
    }
    match kind {
        "chart" => sh.charts = read(items)?,
        "image" => sh.images = read(items)?,
        "shape" => sh.shapes = read(items)?,
        "slicer" => sh.slicers = read(items)?,
        "control" => sh.controls = read(items)?,
        _ => return Err(format!("unknown object kind {kind}")),
    }
    Ok(())
}

/// Every drawing object of a sheet, in order, as `[kind, id, value]` (for comparing workbooks).
#[must_use]
pub fn sheet_objects(sh: &Sheet) -> Value {
    Value::Array(OBJ_KINDS.iter().flat_map(|k| objs_of(sh, k).into_iter().map(move |(id, v)| json!([k, id, v]))).collect())
}

/// A sheet's objects in order, as `[kind, id]`.
fn order_of(sh: &Sheet) -> Vec<(String, u32)> {
    OBJ_KINDS.iter().flat_map(|k| objs_of(sh, k).into_iter().map(move |(id, _)| ((*k).to_owned(), id))).collect()
}

/// Reads a key; `None` for one this build does not know (a newer build's), which is ignored.
#[must_use]
pub fn parse_key(key: &str) -> Option<Key<'_>> {
    if key == SHEETS_KEY {
        return Some(Key::Sheets);
    }
    if let Some(rest) = key.strip_prefix("sheet/") {
        let (id, part) = rest.split_once('/')?;
        if part == "objorder" {
            return Some(Key::ObjOrder(Id::parse(id)?));
        }
        if let Some(obj) = part.strip_prefix("obj/") {
            let (kind, n) = obj.split_once('/')?;
            let kind = OBJ_KINDS.iter().find(|k| **k == kind)?;
            return Some(Key::Obj(Id::parse(id)?, kind, n.parse().ok()?));
        }
        return SHEET_PARTS.iter().any(|(p, _)| *p == part).then_some(Key::Sheet(Id::parse(id)?, part));
    }
    let part = key.strip_prefix("wb/")?;
    WB_PARTS.iter().any(|(p, _)| *p == part).then_some(Key::Wb(part))
}

fn fields_of(table: &[(&'static str, &'static [&'static str])], part: &str) -> &'static [&'static str] {
    table.iter().find(|(p, _)| *p == part).map_or(&[], |(_, f)| f)
}

/// The JSON of a default sheet: the shape a part's fields are read into.
fn default_sheet_json() -> Value {
    serde_json::to_value(Sheet::new("x")).unwrap_or(Value::Null)
}

/// A sheet's part as `{field: value}` (fields serde leaves out are absent).
#[must_use]
pub fn sheet_part(sheet: &Sheet, part: &str) -> Value {
    let mut skeleton = Sheet::new("x");
    copy_sheet_part(&mut skeleton, sheet, part);
    let all = serde_json::to_value(&skeleton).unwrap_or(Value::Null);
    let mut out = Map::new();
    for f in fields_of(SHEET_PARTS, part) {
        if let Some(v) = all.get(*f) {
            out.insert((*f).to_owned(), v.clone());
        }
    }
    Value::Object(out)
}

/// Copies one part's fields from `from` into `to`.
fn copy_sheet_part(to: &mut Sheet, from: &Sheet, part: &str) {
    match part {
        "merges" => to.merges.clone_from(&from.merges),
        "freeze" => to.freeze = from.freeze,
        "filter" => to.autofilter.clone_from(&from.autofilter),
        "cf" => to.cond_formats.clone_from(&from.cond_formats),
        "validation" => to.validations.clone_from(&from.validations),
        "tab" => {
            to.tab_color = from.tab_color;
            to.visibility = from.visibility;
            to.summary_below = from.summary_below;
            to.summary_right = from.summary_right;
            to.right_to_left = from.right_to_left;
        }
        "tables" => to.tables.clone_from(&from.tables),
        "cellpics" => to.cell_pictures.clone_from(&from.cell_pictures),
        "comments" => to.comments.clone_from(&from.comments),
        "links" => to.hyperlinks.clone_from(&from.hyperlinks),
        "sparklines" => to.sparklines.clone_from(&from.sparklines),
        "pivots" => to.pivots.clone_from(&from.pivots),
        "print" => to.print.clone_from(&from.print),
        "protect" => {
            to.protection.clone_from(&from.protection);
            to.edit_ranges.clone_from(&from.edit_ranges);
        }
        _ => {}
    }
}

/// Reads a part's `{field: value}` into `sheet`. A value that does not read is refused and
/// changes nothing.
///
/// # Errors
/// The value is not the part's shape.
pub fn set_sheet_part(sheet: &mut Sheet, part: &str, v: &Value) -> Result<(), String> {
    let mut all = default_sheet_json();
    let (Some(obj), Some(from)) = (all.as_object_mut(), v.as_object()) else { return Err("not an object".into()) };
    for f in fields_of(SHEET_PARTS, part) {
        obj.remove(*f);
        if let Some(x) = from.get(*f) {
            obj.insert((*f).to_owned(), x.clone());
        }
    }
    let read: Sheet = serde_json::from_value(all).map_err(|e| e.to_string())?;
    copy_sheet_part(sheet, &read, part);
    Ok(())
}

/// A workbook part as `{field: value}`.
#[must_use]
pub fn wb_part(wb: &Workbook, part: &str) -> Value {
    let mut out = Map::new();
    let mut put = |name: &str, v: Result<Value, serde_json::Error>| {
        if let Ok(v) = v {
            out.insert(name.to_owned(), v);
        }
    };
    match part {
        "names" => put("names", serde_json::to_value(&wb.names)),
        "theme" => put("theme", serde_json::to_value(&wb.theme)),
        "date_system" => put("date_system", serde_json::to_value(wb.date_system)),
        "calc" => put("calc", serde_json::to_value(&wb.calc)),
        "personal" => put("remove_personal_info", serde_json::to_value(wb.remove_personal_info)),
        "props" => put("props", serde_json::to_value(&wb.props)),
        "protect" => {
            put("protected_structure", serde_json::to_value(wb.protected_structure));
            put("structure_password", serde_json::to_value(&wb.structure_password));
        }
        "custom_lists" => put("custom_lists", serde_json::to_value(&wb.custom_lists)),
        "cell_styles" => put("cell_styles", serde_json::to_value(&wb.cell_styles)),
        "phonetics" => put("phonetics", serde_json::to_value(&wb.phonetics)),
        "vba" => {
            put("vba_project", serde_json::to_value(&wb.vba_project));
            put("csv_delimiter", serde_json::to_value(wb.csv_delimiter));
        }
        "macros" => {
            put("macros", serde_json::to_value(&wb.macros));
            put("macros_unread", serde_json::to_value(&wb.macros_unread));
        }
        _ => {}
    }
    Value::Object(out)
}

/// Reads a workbook part into `wb`. All of it or nothing.
///
/// # Errors
/// The value is not the part's shape.
pub fn set_wb_part(wb: &mut Workbook, part: &str, v: &Value) -> Result<(), String> {
    fn get<T: serde::de::DeserializeOwned>(v: &Value, name: &str) -> Result<T, String> {
        serde_json::from_value(v.get(name).cloned().unwrap_or(Value::Null)).map_err(|e| format!("{name}: {e}"))
    }
    match part {
        "names" => wb.names = get(v, "names")?,
        "theme" => wb.theme = get(v, "theme")?,
        "date_system" => wb.date_system = get(v, "date_system")?,
        "calc" => wb.calc = get(v, "calc")?,
        "personal" => wb.remove_personal_info = get(v, "remove_personal_info")?,
        "props" => wb.props = get(v, "props")?,
        "protect" => {
            let (a, b) = (get(v, "protected_structure")?, get(v, "structure_password")?);
            wb.protected_structure = a;
            wb.structure_password = b;
        }
        "custom_lists" => wb.custom_lists = get(v, "custom_lists")?,
        "cell_styles" => wb.cell_styles = get(v, "cell_styles")?,
        "phonetics" => wb.phonetics = get(v, "phonetics")?,
        "vba" => {
            let (a, b) = (get(v, "vba_project")?, get(v, "csv_delimiter")?);
            wb.vba_project = a;
            wb.csv_delimiter = b;
        }
        "macros" => {
            let (a, b) = (get(v, "macros")?, get(v, "macros_unread")?);
            wb.macros = a;
            wb.macros_unread = b;
        }
        _ => return Err(format!("unknown workbook part {part}")),
    }
    Ok(())
}

/// A value as stored: `{"at": n, "v": v}`.
#[must_use]
pub fn envelope(at: u32, v: Value) -> String {
    json!({"at": at, "v": v}).to_string()
}

/// A stored value read back: (`at`, `v`).
#[must_use]
pub fn open_envelope(text: &str) -> Option<(u32, Value)> {
    let v: Value = serde_json::from_str(text).ok()?;
    let at = u32::try_from(v.get("at")?.as_u64()?).ok()?;
    Some((at, v.get("v")?.clone()))
}

/// The tab list a room holds, if a step wrote one.
#[must_use]
pub fn sheet_list(extras: &BTreeMap<String, String>) -> Option<Vec<SheetEntry>> {
    let (_, v) = open_envelope(extras.get(SHEETS_KEY)?)?;
    let list: Vec<SheetEntry> = serde_json::from_value(v).ok()?;
    // A list a step could not have written (no tab, an id twice, an id that does not read) is
    // ignored: the base's tabs stand.
    let mut seen = BTreeSet::new();
    let sound = !list.is_empty() && list.iter().all(|e| e.id().is_some_and(|id| seen.insert(id)));
    if !sound {
        log::warn!("gridcraft-live: the room's tab list does not read; the file's tabs are used");
        return None;
    }
    Some(list)
}

/// The base file's tab list.
#[must_use]
pub fn base_list(base: &Workbook) -> Vec<SheetEntry> {
    base.sheets.iter().enumerate().map(|(i, s)| SheetEntry { id: crate::layout::sheet_id(base, i).text(), name: s.name.clone() }).collect()
}

/// The base file with the room's tab list applied: base sheets deleted, renamed, moved and new
/// (empty) sheets added by the engine's own commands, so the base's formulas, names and links
/// follow as they did on the step's author. With no list, the base as it is.
#[must_use]
pub fn effective_base(base: &Workbook, list: Option<&[SheetEntry]>) -> Workbook {
    let Some(list) = list else { return base.clone() };
    if *list == base_list(base) {
        return base.clone();
    }
    match apply_list(base, list) {
        Ok(wb) => wb,
        Err(e) => {
            log::warn!("gridcraft-live: the room's tab list did not apply to the file ({e}); the file's tabs are used");
            base.clone()
        }
    }
}

fn apply_list(base: &Workbook, list: &[SheetEntry]) -> Result<Workbook, String> {
    let mut wb = base.clone();
    let protected = wb.protected_structure;
    wb.protected_structure = false;
    // Every tab shows while the list is applied (a workbook keeps one visible tab, so deleting
    // the only visible one of the file would be refused); each takes its own visibility back
    // after, and the room's `tab` values are laid over later (review I4).
    let hidden: Vec<(u64, gridcraft_model::Visibility)> = wb.sheets.iter().map(|s| (s.uid.get(), s.visibility)).collect();
    for sh in &mut wb.sheets {
        if sh.visibility != gridcraft_model::Visibility::Visible {
            Arc::make_mut(sh).visibility = gridcraft_model::Visibility::Visible;
        }
    }
    let mut s = Session::new();
    s.add_document(DocState::new(wb, None, "base".into(), Trust::FromFile));
    let run = |s: &mut Session, id: &str, p: Value| s.execute(id, p).map(|_| ()).map_err(|e| format!("{id}: {e}"));
    // Which id sits at each tab now.
    let mut now: Vec<Id> = (0..base.sheets.len()).map(|i| crate::layout::sheet_id(base, i)).collect();
    let wanted: Vec<Id> = list.iter().filter_map(SheetEntry::id).collect();
    let temp = |id: Id| format!("~{}~", id.text());
    // New sheets first (at the end, under a name no sheet has), so a delete never leaves none.
    for id in &wanted {
        if !now.contains(id) {
            run(&mut s, "home.insertSheet", json!({"name": temp(*id), "before": now.len()}))?;
            now.push(*id);
        }
    }
    // Base sheets the list does not hold go, last first.
    for i in (0..now.len()).rev() {
        if now.get(i).is_some_and(|id| !wanted.contains(id)) {
            run(&mut s, "home.deleteSheet", json!({"sheet": i}))?;
            now.remove(i);
        }
    }
    // Every tab under a name no other has, then under its own: no rename meets a taken name.
    for (i, id) in now.clone().iter().enumerate() {
        run(&mut s, "sheet.rename", json!({"sheet": i, "name": temp(*id)}))?;
    }
    for (i, id) in now.clone().iter().enumerate() {
        if let Some(e) = list.iter().find(|e| e.id() == Some(*id)) {
            run(&mut s, "sheet.rename", json!({"sheet": i, "name": e.name}))?;
        }
    }
    // Into the list's order.
    for (to, id) in wanted.iter().enumerate() {
        let Some(from) = now.iter().position(|x| x == id) else { continue };
        if from != to {
            run(&mut s, "sheet.move", json!({"sheet": from, "to": to}))?;
            let moved = now.remove(from);
            now.insert(to, moved);
        }
    }
    let mut out = s.active().map(|d| (*d.wb).clone()).ok_or("no workbook")?;
    out.protected_structure = protected;
    for sh in &mut out.sheets {
        if let Some((_, v)) = hidden.iter().find(|(uid, _)| *uid == sh.uid.get())
            && *v != sh.visibility
        {
            Arc::make_mut(sh).visibility = *v;
        }
    }
    for (sheet, id) in out.sheets.iter().zip(&now) {
        crate::layout::tag_sheet(sheet, *id);
    }
    Ok(out)
}

/// The axis as it was when the op log was `at` long: the lines inserted since are not there yet,
/// and the deletes and undeletes since are taken back.
#[must_use]
pub fn axis_at(now: &Axis, ops: &[Op], sheet: Id, kind: AxisKind, at: usize) -> Axis {
    let mut inserted = BTreeSet::new();
    let mut deleted = now.deleted().clone();
    for op in ops.iter().skip(at).rev() {
        match op {
            Op::Insert { sheet: s, axis, ids, .. } if *s == sheet && *axis == kind => {
                inserted.extend(ids.iter().copied());
                for id in ids {
                    deleted.remove(id);
                }
            }
            Op::Delete { sheet: s, axis, ids, .. } if *s == sheet && *axis == kind => {
                for id in ids {
                    deleted.remove(id);
                }
            }
            Op::Undelete { sheet: s, axis, ids, .. } if *s == sheet && *axis == kind => deleted.extend(ids.iter().copied()),
            _ => {}
        }
    }
    Axis::from_parts(now.explicit().iter().copied().filter(|id| !inserted.contains(id)).collect(), deleted, now.limit())
}

/// The moves from one frame to another: the inclusive areas to delete (in the old frame's
/// positions), then the `(at, count)` runs to insert, left to right (in the new frame's).
pub type Moves = (Vec<(u32, u32)>, Vec<(u32, u32)>);

/// From frame `from` to frame `to` ([`Moves`]).
#[must_use]
pub fn frame_moves(from: &Axis, to: &Axis) -> Moves {
    let reach = u32::try_from(from.explicit().len() + to.explicit().len() + 1).unwrap_or(u32::MAX);
    let mut dels: Vec<(u32, u32)> = Vec::new();
    for p in 0..reach.min(from.limit()) {
        let Some(id) = from.id_at(p) else { continue };
        if !matches!(to.pos_of(id), Lookup::At(_)) {
            match dels.last_mut() {
                Some(last) if last.1 + 1 == p => last.1 = p,
                _ => dels.push((p, p)),
            }
        }
    }
    let mut ins: Vec<(u32, u32)> = Vec::new();
    for q in 0..reach.min(to.limit()) {
        let Some(id) = to.id_at(q) else { continue };
        if !matches!(from.pos_of(id), Lookup::At(_)) {
            match ins.last_mut() {
                Some(last) if last.0 + last.1 == q => last.1 += 1,
                _ => ins.push((q, 1)),
            }
        }
    }
    (dels, ins)
}

/// Moves what `wb` holds from the frame of op `at` to the current one (`layout`), sheet by sheet,
/// with the engine's insert and delete. Lines that cannot be moved (past the grid) are logged and
/// left.
pub fn shift_frame(wb: &mut Workbook, layout: &Layout, ops: &[Op], at: usize) {
    if at >= ops.len() {
        return;
    }
    for (i, sl) in layout.sheets.iter().enumerate() {
        for kind in [AxisKind::Rows, AxisKind::Cols] {
            let now = sl.axis(kind);
            let then = axis_at(now, ops, sl.id, kind, at);
            let (dels, ins) = frame_moves(&then, now);
            if !dels.is_empty()
                && let Err(e) = gridcraft_engine::live::delete_lines_from(wb, i, kind, &dels)
            {
                log::warn!("gridcraft-live: a step's value could not follow a delete ({e})");
            }
            for (q, n) in ins {
                if let Err(e) = gridcraft_engine::live::insert_lines_into(wb, i, kind, q, n) {
                    log::warn!("gridcraft-live: a step's value could not follow an insert ({e})");
                }
            }
        }
    }
}

/// A workbook with `layout`'s tabs and nothing in them: where an old value is moved through
/// the rows and columns changed since.
fn scratch(like: &Workbook) -> Workbook {
    let mut wb = Workbook::new();
    wb.sheets = like.sheets.iter().map(|s| Arc::new(Sheet::new(s.name.clone()))).collect();
    wb
}

/// Lays the room's `extras` over `wb` (built on the effective base, structure applied): each
/// sheet part and workbook part the room holds, moved to the current frame. `ids` are the tabs'
/// ids by engine index. A value that does not read is logged and skipped (the file's stands).
pub fn overlay(wb: &mut Workbook, layout: &Layout, ops: &[Op], extras: &BTreeMap<String, String>) {
    let mut object_sheets: BTreeSet<Id> = BTreeSet::new();
    for (key, text) in extras {
        let Some(k) = parse_key(key) else { continue };
        if let Key::Obj(id, ..) | Key::ObjOrder(id) = k {
            object_sheets.insert(id);
            continue;
        }
        let Some((at, v)) = open_envelope(text) else {
            log::warn!("gridcraft-live: the room's {key} does not read; the file's stands");
            continue;
        };
        let at = usize::try_from(at).unwrap_or(usize::MAX);
        let done = match k {
            Key::Sheets => Ok(()),
            Key::Sheet(id, part) => match layout.sheet_index(id) {
                // A sheet no tab shows (a step deleted it): nothing to lay over.
                None => Ok(()),
                Some(i) => {
                    let read = if at < ops.len() {
                        let mut s = scratch(wb);
                        let r = s.sheet_mut(i).map_or(Ok(()), |sh| set_sheet_part(sh, part, &v));
                        r.map(|()| {
                            shift_frame(&mut s, layout, ops, at);
                            s.sheet(i).map(|sh| sheet_part(sh, part)).unwrap_or(v.clone())
                        })
                    } else {
                        Ok(v.clone())
                    };
                    read.and_then(|v| wb.sheet_mut(i).map_or(Ok(()), |sh| set_sheet_part(sh, part, &v)))
                }
            },
            Key::Obj(..) | Key::ObjOrder(_) => Ok(()),
            Key::Wb(part) => {
                let read = if at < ops.len() && part == "names" {
                    let mut s = scratch(wb);
                    set_wb_part(&mut s, part, &v).map(|()| {
                        shift_frame(&mut s, layout, ops, at);
                        wb_part(&s, part)
                    })
                } else {
                    Ok(v.clone())
                };
                read.and_then(|v| set_wb_part(wb, part, &v))
            }
        };
        if let Err(e) = done {
            log::warn!("gridcraft-live: the room's {key} did not apply ({e}); the file's stands");
        }
    }
    for id in object_sheets {
        if let Some(i) = layout.sheet_index(id)
            && let Err(e) = overlay_objects(wb, i, id, layout, ops, extras)
        {
            log::warn!("gridcraft-live: the room's objects of a sheet did not apply ({e}); the file's stand");
        }
    }
}

/// Lays a sheet's object values and order over sheet `i`: each object the order names, from its
/// own value (moved to the current frame) or, with none, as the sheet holds it.
fn overlay_objects(wb: &mut Workbook, i: usize, id: Id, layout: &Layout, ops: &[Op], extras: &BTreeMap<String, String>) -> Result<(), String> {
    let current = wb.sheet(i).ok_or("no sheet")?.clone();
    let order: Vec<(String, u32)> = match extras.get(&order_key(id)).and_then(|t| open_envelope(t)) {
        Some((_, v)) => serde_json::from_value(v).map_err(|e| e.to_string())?,
        None => order_of(&current),
    };
    let mut lists: BTreeMap<&str, Vec<Value>> = OBJ_KINDS.iter().map(|k| (*k, Vec::new())).collect();
    for (kind, n) in &order {
        let Some(k) = OBJ_KINDS.iter().find(|k| **k == kind.as_str()) else { continue };
        let value = match extras.get(&obj_key(id, k, *n)).and_then(|t| open_envelope(t)) {
            Some((at, v)) => Some(shift_object(wb, i, k, v, layout, ops, usize::try_from(at).unwrap_or(usize::MAX))?),
            None => objs_of(&current, k).into_iter().find(|(x, _)| x == n).map(|(_, v)| v),
        };
        if let (Some(v), Some(list)) = (value, lists.get_mut(k)) {
            list.push(v);
        }
    }
    let sh = wb.sheet_mut(i).ok_or("no sheet")?;
    let mut next = sh.clone();
    for (k, items) in lists {
        set_objs(&mut next, k, items)?;
    }
    *sh = next;
    Ok(())
}

/// One object written in the frame of op `at`, moved to the current frame.
fn shift_object(wb: &Workbook, i: usize, kind: &str, v: Value, layout: &Layout, ops: &[Op], at: usize) -> Result<Value, String> {
    if at >= ops.len() {
        return Ok(v);
    }
    let mut s = scratch(wb);
    let sh = s.sheet_mut(i).ok_or("no sheet")?;
    set_objs(sh, kind, vec![v])?;
    shift_frame(&mut s, layout, ops, at);
    s.sheet(i).and_then(|sh| objs_of(sh, kind).into_iter().next()).map(|(_, v)| v).ok_or_else(|| "the object did not move".to_owned())
}

/// Every part that differs from `before` to `after`, as `(key, stored value)`. `before_ids` and
/// `after_ids` are the tabs' ids by engine index (a sheet is matched by its uid; one `after`
/// holds that `before` does not is compared with an empty sheet). `at` is the op-log length now.
#[must_use]
pub fn diff(before: &Workbook, after: &Workbook, before_ids: &[Id], after_ids: &[Id], at: u32) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let list = |wb: &Workbook, ids: &[Id]| -> Vec<SheetEntry> {
        wb.sheets.iter().zip(ids).map(|(s, id)| SheetEntry { id: id.text(), name: s.name.clone() }).collect()
    };
    let (lb, la) = (list(before, before_ids), list(after, after_ids));
    if lb != la {
        out.push((SHEETS_KEY.to_owned(), envelope(at, serde_json::to_value(&la).unwrap_or(Value::Null))));
    }
    let empty = Sheet::new("x");
    for (sa, id) in after.sheets.iter().zip(after_ids) {
        let matched = before.sheets.iter().find(|s| s.uid.get() == sa.uid.get());
        if matched.is_some_and(|b| Arc::ptr_eq(b, sa)) {
            continue;
        }
        let sb = matched.map_or(&empty, |s| &**s);
        for (part, _) in SHEET_PARTS {
            let (vb, va) = (sheet_part(sb, part), sheet_part(sa, part));
            if vb != va {
                out.push((sheet_key(*id, part), envelope(at, va)));
            }
        }
        let (ob, oa) = (order_of(sb), order_of(sa));
        if ob != oa {
            out.push((order_key(*id), envelope(at, serde_json::to_value(&oa).unwrap_or(Value::Null))));
        }
        for k in OBJ_KINDS {
            let before = objs_of(sb, k);
            for (n, va) in objs_of(sa, k) {
                if before.iter().find(|(x, _)| *x == n).is_none_or(|(_, vb)| *vb != va) {
                    out.push((obj_key(*id, k, n), envelope(at, va)));
                }
            }
        }
    }
    for (part, _) in WB_PARTS {
        let (vb, va) = (wb_part(before, part), wb_part(after, part));
        if vb != va {
            out.push((wb_key(part), envelope(at, va)));
        }
    }
    out
}
