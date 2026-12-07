//! The generic exclusive step's mapping (steps design 2.10, 12): what a command run on the whole
//! workbook changed, as the room's writes.
//!
//! The command ran once on the drained room, so the report's `before` (B) is the room's workbook
//! and its `after` (T) the result. Every sheet and workbook part that differs from B to T becomes
//! an `"extras"` value ([`crate::extras::diff`]); then the room's workbook with those values (R1,
//! [`crate::remote::build_with`]) is compared with T cell by cell, line by line, and the
//! differences go through the ordinary planner as free writes. The diff is total by
//! construction: whatever T holds that R1 does not is written, and what the room cannot hold
//! (each window's view, `preserved` file parts) is named in [`crate::extras`].

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use craft_live::LocalError;
use gridcraft_core::CellRef;
use gridcraft_engine::EditReport;
use gridcraft_model::{LineInfo, Sheet, StyleId, Workbook};

use crate::axis::AxisKind;
use crate::cells::same_content;
use crate::doc::GridDoc;
use crate::ids::Id;
use crate::kind::GridEdit;
use crate::layout::Layout;
use crate::styles;

/// Told when a step could not be made (a lost lock, a lost link, a refused send).
pub const STEP_FAILED_TEXT: &str = "That change could not be made, try again.";

/// Told when the Undo of a step is refused because another editor changed the same part since
/// (steps design row 15).
pub const UNDO_REFUSED_TEXT: &str = "This Undo would change the sheets, which someone else has changed since. It wasn't undone.";
/// As [`UNDO_REFUSED_TEXT`], for a Redo (row 17).
pub const REDO_REFUSED_TEXT: &str = "This Redo would change the sheets, which someone else has changed since. It wasn't redone.";

/// A step's mapping, ready for the planner.
pub(crate) struct Prepared {
    /// R1 to T: the cells, lines and default sizes to write.
    pub report: EditReport,
    /// The room's base with the step's tab list.
    pub base: Arc<Workbook>,
    /// The layout over it.
    pub layout: Layout,
    /// The `"extras"` values to write.
    pub extras: Vec<(String, String)>,
    /// Sheets the step added: their maps are made before their cells are written.
    pub new_sheets: Vec<Id>,
    /// The line-and-sheet id counter after the ids this step minted.
    pub minted: u32,
    /// The tabs before and after the step, by id.
    pub tabs_before: Vec<Id>,
    pub tabs_after: Vec<Id>,
}

/// [`prepare`] while a step command runs; `None` otherwise.
///
/// # Errors
/// As [`prepare`].
pub(crate) fn prepare_if_open(m: &crate::app::Mapping, replica: &GridDoc, edits: &[GridEdit]) -> Result<Option<Prepared>, LocalError> {
    if m.step.is_some() { prepare(m, replica, edits) } else { Ok(None) }
}

/// The step's one synthetic report when there is one, else the edits as they came.
pub(crate) fn edits_of<'a>(synthetic: &'a [GridEdit], edits: &'a [GridEdit]) -> &'a [GridEdit] {
    if synthetic.is_empty() { edits } else { synthetic }
}

/// The layout and base a batch is planned against: the step's, or the window's own.
pub(crate) fn frame(m: &crate::app::Mapping, prepared: Option<&Prepared>) -> (Layout, Arc<Workbook>) {
    match prepared {
        Some(p) => (p.layout.clone(), p.base.clone()),
        None => (m.layout.clone(), m.base.clone()),
    }
}

/// A step's own writes, before its cells: the maps of the sheets it adds, then its values.
pub(crate) fn write_values(t: &mut crate::doc::GridTxn, new_sheets: &[Id], values: &[(String, String)]) {
    for id in new_sheets {
        t.add_sheet(*id);
    }
    for (k, v) in values {
        t.set_extra(k, Some(v));
    }
}

/// The sheets a step touched: every sheet it wrote a cell, line, size or part of, and every tab
/// it added or took away.
pub(crate) fn touched_sheets(writes: &[crate::undo::KeyWrite], p: &Prepared) -> Vec<Id> {
    use crate::undo::Root;
    let mut out: BTreeSet<Id> = p.new_sheets.iter().copied().collect();
    for w in writes {
        match w.root {
            Root::Extra => match crate::extras::parse_key(&w.key) {
                Some(crate::extras::Key::Sheet(id, _) | crate::extras::Key::Obj(id, _, _) | crate::extras::Key::ObjOrder(id)) => {
                    out.insert(id);
                }
                Some(crate::extras::Key::Sheets) => {
                    let (b, a): (BTreeSet<Id>, BTreeSet<Id>) = (p.tabs_before.iter().copied().collect(), p.tabs_after.iter().copied().collect());
                    out.extend(b.symmetric_difference(&a).copied());
                }
                _ => {}
            },
            _ => {
                out.insert(w.sheet);
            }
        }
    }
    out.into_iter().collect()
}

/// Whether the room changed what an exclusive step's entry wrote, or anything in the sheets it
/// touched, since the entry was made: then its Undo or Redo is refused whole.
pub(crate) fn changed_since(replica: &GridDoc, writes: &[crate::undo::KeyWrite], sheets: &[(Id, u64)], me: &str) -> bool {
    writes.iter().any(|w| crate::undo::read(replica, w.root, w.sheet, &w.key) != w.after)
        || sheets.iter().any(|(id, print)| crate::undo::sheet_print(replica, *id, me) != *print)
}

/// The reports of this document in `edits`, in order.
fn reports(doc: u64, edits: &[GridEdit]) -> Vec<&EditReport> {
    edits.iter().filter_map(|e| if let GridEdit::Command(r) = e { Some(&**r) } else { None }).filter(|r| r.doc == doc).collect()
}

/// The mapping of the step command whose reports `edits` hold, or `None` when they hold none.
///
/// # Errors
/// [`LocalError::Failed`] when the room's workbook could not be built with the step's values.
pub(crate) fn prepare(m: &crate::app::Mapping, replica: &GridDoc, edits: &[GridEdit]) -> Result<Option<Prepared>, LocalError> {
    let rs = reports(m.doc, edits);
    let (Some(first), Some(last)) = (rs.first(), rs.last()) else { return Ok(None) };
    if m.space == 0 {
        return Err(LocalError::Refused(STEP_FAILED_TEXT.to_owned()));
    }
    let (b, t) = (first.before.clone(), last.after.clone());
    let before_ids: Vec<Id> =
        (0..b.sheets.len()).map(|i| m.layout.sheets.get(i).map_or_else(|| crate::layout::sheet_id(&m.base, i), |s| s.id)).collect();
    let mut minted = m.lines_minted;
    let after_ids: Vec<Id> = t
        .sheets
        .iter()
        .map(|s| match b.sheets.iter().position(|x| x.uid.get() == s.uid.get()) {
            Some(i) => before_ids.get(i).copied().unwrap_or_else(|| Id::base(0)),
            None => {
                minted = minted.saturating_add(1);
                Id::minted(m.space, minted)
            }
        })
        .collect();
    let extras = crate::extras::diff(&b, &t, &before_ids, &after_ids, replica.ops_len());
    let mut view: BTreeMap<String, String> = replica.extras();
    for (k, v) in &extras {
        view.insert(k.clone(), v.clone());
    }
    let r1 = crate::remote::build_with(&m.file, replica, &view, None).map_err(|e| LocalError::Failed(e.to_string()))?;
    let base = Arc::new(crate::remote::effective(&m.file, &view));
    let layout = Layout::from_doc(replica, &base);
    if r1.sheets.len() != t.sheets.len() || layout.sheets.len() != t.sheets.len() {
        log::warn!("gridcraft-live: a step's tabs did not rebuild ({} in the room, {} in the result)", r1.sheets.len(), t.sheets.len());
        return Err(LocalError::Failed("the step's tabs did not rebuild".into()));
    }
    let (mut cells, mut lines, mut props) = (Vec::new(), Vec::new(), Vec::new());
    let mut sj = StyleJson::default();
    for (i, (sr, st)) in r1.sheets.iter().zip(&t.sheets).enumerate() {
        cell_diff(i, sr, st, (&r1, &t), &mut sj, &mut cells);
        for axis in [AxisKind::Rows, AxisKind::Cols] {
            line_diff(i, axis, sr, st, (&r1, &t), &mut sj, &mut lines);
        }
        if sr.default_col_width != st.default_col_width || sr.default_row_height != st.default_row_height {
            props.push(i);
        }
    }
    let new_sheets = after_ids.iter().copied().filter(|id| !replica.has_sheet(*id)).collect();
    let report = EditReport {
        doc: m.doc,
        command: last.command.clone(),
        params: last.params.clone(),
        before: Arc::new(r1),
        after: t,
        edits: Vec::new(),
        cells,
        lines,
        fitted: Vec::new(),
        sheet_props: props,
        unshared: Vec::new(),
    };
    Ok(Some(Prepared { report, base, layout, extras, new_sheets, minted, tabs_before: before_ids, tabs_after: after_ids }))
}

/// Canonical style JSON per workbook and style id, made once.
#[derive(Default)]
struct StyleJson(HashMap<(usize, u32), String>);

impl StyleJson {
    fn of(&mut self, which: usize, wb: &Workbook, id: StyleId) -> String {
        self.0.entry((which, id.0)).or_insert_with(|| styles::canonical(&styles::to_json(wb.styles.get(id)))).clone()
    }
}

/// The cells of sheet `i` whose content or format differ from the room's (`r`) to the step's
/// result (`t`).
fn cell_diff(i: usize, r: &Sheet, t: &Sheet, wbs: (&Workbook, &Workbook), sj: &mut StyleJson, out: &mut Vec<(usize, CellRef)>) {
    let at: BTreeSet<CellRef> = r.cells.iter().map(|(c, _)| c).chain(t.cells.iter().map(|(c, _)| c)).collect();
    for c in at {
        let (a, b) = (r.cell(c), t.cell(c));
        let (sa, sb) = (sj.of(0, wbs.0, a.map_or(StyleId::DEFAULT, |x| x.style)), sj.of(1, wbs.1, b.map_or(StyleId::DEFAULT, |x| x.style)));
        if !same_content(a, b) || sa != sb {
            out.push((i, c));
        }
    }
}

/// The rows or columns of sheet `i` whose information differs.
fn line_diff(i: usize, axis: AxisKind, r: &Sheet, t: &Sheet, wbs: (&Workbook, &Workbook), sj: &mut StyleJson, out: &mut Vec<(usize, AxisKind, u32)>) {
    let (lr, lt) = if axis == AxisKind::Rows { (&r.rows, &t.rows) } else { (&r.cols, &t.cols) };
    let keys: BTreeSet<u32> = lr.keys().chain(lt.keys()).copied().collect();
    let d = LineInfo::default();
    for k in keys {
        let (a, b) = (lr.get(&k).unwrap_or(&d), lt.get(&k).unwrap_or(&d));
        let style = |which: usize, wb: &Workbook, s: Option<StyleId>, sj: &mut StyleJson| s.map(|s| sj.of(which, wb, s));
        let same = LineInfo { style: None, ..*a } == LineInfo { style: None, ..*b } && style(0, wbs.0, a.style, sj) == style(1, wbs.1, b.style, sj);
        if !same {
            out.push((i, axis, k));
        }
    }
}
