//! A command's target by stable ids (review C2): the sheet, the selection and the positions its
//! parameters name, held as room ids from the moment it is asked for until it runs. A command
//! that waits (for the room's step lock, or while another editor's step pauses this window) then
//! runs where the person asked for it, however rows, columns and tabs moved meanwhile, or not at
//! all when its target was deleted.

use gridcraft_core::{CellRef, RangeRef};
use gridcraft_engine::Selection;
use gridcraft_formula::ids::Lookup;
use serde_json::Value as Json;

use crate::axis::AxisKind;
use crate::ids::Id;
use crate::layout::Layout;

/// A cell as a slot: (row id, column id).
type Slot = (Id, Id);

/// One parameter that names a place.
#[derive(Clone, Debug)]
enum Param {
    /// `sheet`: an index or a name.
    Sheet { id: Id, by_name: bool },
    /// `range` or `cell`: on `sheet` when it named one (with the name as written for it).
    Range { key: &'static str, sheet: Option<Id>, start: Slot, end: Option<Slot> },
    /// `rows` (`"2:4"`) or `cols` (`"B:D"`).
    Lines { key: &'static str, axis: AxisKind, first: Id, last: Id },
}

/// A command's place, by ids.
#[derive(Clone, Debug)]
pub(crate) struct Pinned {
    sheet: Id,
    active: Slot,
    anchor: Slot,
    ranges: Vec<(Slot, Slot)>,
    params: Vec<Param>,
}

/// The place came back with nothing to run on: a tab or the cells were deleted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Gone;

fn sheet_by_name(layout: &Layout, name: &str) -> Option<usize> {
    let name = name.trim().trim_matches('\'').to_lowercase();
    layout.sheets.iter().position(|s| s.name.to_lowercase() == name)
}

/// Splits `Sheet1!A1:B2` into the sheet and the rest.
fn split_sheet(text: &str) -> (Option<&str>, &str) {
    match text.rsplit_once('!') {
        Some((sheet, rest)) => (Some(sheet), rest),
        None => (None, text),
    }
}

fn quoted(name: &str) -> String {
    if name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') { name.to_owned() } else { format!("'{}'", name.replace('\'', "''")) }
}

/// 1-based line numbers (`"2:4"`, `"3"`) or column letters (`"B:D"`).
fn lines_of(text: &str, axis: AxisKind) -> Option<(u32, u32)> {
    let one = |t: &str| -> Option<u32> {
        let t = t.trim().trim_start_matches('$');
        match axis {
            AxisKind::Rows => t.parse::<u32>().ok()?.checked_sub(1),
            AxisKind::Cols => CellRef::parse(&format!("{t}1")).map(|c| c.col),
        }
    };
    match text.split_once(':') {
        Some((a, b)) => Some((one(a)?, one(b)?)),
        None => one(text).map(|n| (n, n)),
    }
}

fn line_text(n: u32, axis: AxisKind) -> String {
    match axis {
        AxisKind::Rows => (n + 1).to_string(),
        AxisKind::Cols => CellRef::new(0, n).a1().trim_end_matches(|c: char| c.is_ascii_digit()).to_owned(),
    }
}

impl Pinned {
    /// The place of a command asked for now on sheet `active` (engine index) with `sel` and
    /// `params`. `None` when the selection is not on the layout (nothing to pin by).
    pub(crate) fn capture(layout: &Layout, active: usize, sel: &Selection, params: &Json) -> Option<Pinned> {
        let sheet = layout.sheets.get(active)?.id;
        let slot = |c: CellRef| layout.slot_at(active, c);
        let mut pinned = Pinned {
            sheet,
            active: slot(sel.active)?,
            anchor: slot(sel.anchor)?,
            ranges: sel.ranges.iter().filter_map(|r| Some((slot(r.start)?, slot(r.end)?))).collect(),
            params: Vec::new(),
        };
        let Some(obj) = params.as_object() else { return Some(pinned) };
        if let Some(v) = obj.get("sheet") {
            let at = v.as_u64().and_then(|n| usize::try_from(n).ok()).or_else(|| v.as_str().and_then(|n| sheet_by_name(layout, n)));
            if let Some(s) = at.and_then(|i| layout.sheets.get(i)) {
                pinned.params.push(Param::Sheet { id: s.id, by_name: v.is_string() });
            }
        }
        for key in ["range", "cell"] {
            let Some(text) = obj.get(key).and_then(Json::as_str) else { continue };
            let (name, rest) = split_sheet(text);
            let si = match name {
                Some(n) => match sheet_by_name(layout, n) {
                    Some(i) => i,
                    None => continue,
                },
                None => active,
            };
            let at = |c: CellRef| layout.slot_at(si, c);
            let parsed = if rest.contains(':') {
                RangeRef::parse(rest).and_then(|r| Some((at(r.start)?, Some(at(r.end)?))))
            } else {
                CellRef::parse(rest).and_then(|c| Some((at(c)?, None)))
            };
            if let Some((start, end)) = parsed {
                let sheet = name.and(layout.sheets.get(si).map(|s| s.id));
                pinned.params.push(Param::Range { key, sheet, start, end });
            }
        }
        for (key, axis) in [("rows", AxisKind::Rows), ("cols", AxisKind::Cols)] {
            let Some((a, b)) = obj.get(key).and_then(Json::as_str).and_then(|t| lines_of(t, axis)) else { continue };
            let ax = layout.sheets.get(active)?.axis(axis);
            if let (Some(first), Some(last)) = (ax.id_at(a), ax.id_at(b)) {
                pinned.params.push(Param::Lines { key, axis, first, last });
            }
        }
        Some(pinned)
    }

    /// Where the place is now: the sheet's engine index, the selection, and `params` with every
    /// pinned position written as it reads now. [`Gone`] when the tab or a cell went.
    pub(crate) fn resolve(&self, layout: &Layout, params: &Json) -> Result<(usize, Selection, Json), Gone> {
        let si = layout.sheet_index(self.sheet).ok_or(Gone)?;
        let at = |sheet: usize, (r, c): Slot| layout.cell_at(sheet, r, c).ok_or(Gone);
        let active = at(si, self.active)?;
        let anchor = at(si, self.anchor)?;
        let mut ranges = Vec::new();
        for (a, b) in &self.ranges {
            ranges.push(RangeRef::new(at(si, *a)?, at(si, *b)?));
        }
        let sel = Selection { active, anchor, ranges };
        let mut out = params.clone();
        let Some(obj) = out.as_object_mut() else { return Ok((si, sel, out)) };
        for p in &self.params {
            match p {
                Param::Sheet { id, by_name } => {
                    let i = layout.sheet_index(*id).ok_or(Gone)?;
                    let v = if *by_name { Json::from(layout.sheets.get(i).map(|s| s.name.clone()).unwrap_or_default()) } else { Json::from(i) };
                    obj.insert("sheet".into(), v);
                }
                Param::Range { key, sheet, start, end } => {
                    let target = match sheet {
                        Some(id) => layout.sheet_index(*id).ok_or(Gone)?,
                        None => si,
                    };
                    let a = at(target, *start)?;
                    let text = match end {
                        Some(e) => RangeRef::new(a, at(target, *e)?).a1(),
                        None => a.a1(),
                    };
                    let text = match sheet {
                        Some(_) => format!("{}!{text}", quoted(&layout.sheets.get(target).map(|s| s.name.clone()).unwrap_or_default())),
                        None => text,
                    };
                    obj.insert((*key).into(), Json::from(text));
                }
                Param::Lines { key, axis, first, last } => {
                    let ax = layout.sheets.get(si).ok_or(Gone)?.axis(*axis);
                    let pos = |id: Id| match ax.pos_of(id) {
                        Lookup::At(p) => Ok(p),
                        _ => Err(Gone),
                    };
                    let (a, b) = (pos(*first)?, pos(*last)?);
                    let text = format!("{}:{}", line_text(a, *axis), line_text(b, *axis));
                    obj.insert((*key).into(), Json::from(text));
                }
            }
        }
        Ok((si, sel, out))
    }
}
