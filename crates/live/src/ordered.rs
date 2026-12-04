//! The queue entry of an ordered edit: the command and the lines it names, held as ids so they
//! can be found again after other editors' edits, and the hub wrapper that tells a rejoin.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use craft_collab::{ClientMsg, Hub, ServerMsg};
use gridcraft_core::{CellRef, RangeRef};
use gridcraft_engine::Session;
use gridcraft_formula::ids::Lookup;
use serde_json::{Value as Json, json};

use crate::axis::AxisKind;
use crate::ids::Id;
use crate::layout::Layout;
use crate::ops::{LINES_MAX, TOO_MANY_TEXT};

/// The relay scope every ordered edit takes.
pub const SCOPE: &str = "grid/struct";

/// Told when an ordered edit is asked for while another one of this window is still going.
pub const BUSY_TEXT: &str = "Another change to rows or columns is still going. Try again in a moment.";
/// Told when every line a delete named was deleted by someone else first.
pub const GONE_TEXT: &str = "Those rows or columns were already deleted.";
/// Told when the relay refused an ordered edit because another editor held the structure lock by
/// then (this window's lease lapsed): the edit is out of the sheet again, nothing of it was shared.
pub const LOCK_LOST_TEXT: &str = "Another editor took the lock on the sheet's rows and columns first, so your change to rows or columns was not kept. Nothing of it was shared. Do it again if you still want it.";
/// Told when the refused edit was one that was still on its way when the connection dropped: the
/// relay gives a lock back with the link, so the resent edit was refused and taken back.
pub const LOCK_LOST_LINK_TEXT: &str = "The connection dropped while your change to rows or columns was being sent, so it was not kept. Nothing of it was shared. Check the sheet, then do it again if you still want it.";
/// Told when the lock was reported lost after the run's edits were all shared: nothing was taken
/// back.
pub const LOCK_LOST_KEPT_TEXT: &str = "The room lost track of your lock on rows and columns after your change was shared. The change is kept.";
/// Told when the link broke while an ordered edit that had run was being shared: the relay never
/// answered for it, so it may not have reached the others.
pub const LOCK_LOST_BROKEN_TEXT: &str = "The link to the room broke while your change to rows or columns was being shared, so it may not have reached the others. Reopen the file and check the sheet.";
/// Told when the lock was lost before an ordered edit that waited for an open undo group ran. Free
/// edits made while it waited were under the same lock and may have been taken back.
pub const LOCK_LOST_UNRUN_TEXT: &str = "You lost the lock on the sheet's rows and columns before your change to rows or columns was made, so it was not made. Other edits you made while it waited may have been taken back too; check the sheet.";
/// As [`LOCK_LOST_UNRUN_TEXT`], when the connection dropped while the edit waited.
pub const LOCK_LOST_UNRUN_LINK_TEXT: &str = "The connection dropped before your change to rows or columns was made, so it was not made. Other edits you made while it waited may have been taken back too; check the sheet.";
/// Told when edits were taken back and no other notice says why (a lock lost while still waiting,
/// or the room's checkpoint replacing this window's replica).
pub const TAKEN_BACK_TEXT: &str = "Some of your recent changes could not be shared and were taken back.";

/// A line on one sheet's axis, by id.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Slot {
    pub sheet: Id,
    pub axis: AxisKind,
    pub line: Id,
}

/// An ordered edit waiting for the lock.
#[derive(Clone, Debug)]
pub(crate) struct Pending {
    /// The command id (`home.insertRows` and its kin, `home.insertCopiedCells`); empty for an
    /// undelete.
    pub command: String,
    /// The lines the command names: for an insert the line the new ones go before, for a delete
    /// every line to delete.
    pub anchors: Vec<Slot>,
    /// How many lines an insert adds.
    pub count: u32,
    /// An undelete: the sheet, the axis and the ids to bring back.
    pub undelete: Option<(Id, AxisKind, Vec<Id>)>,
    /// The undo or redo this edit runs, if it is one.
    pub undo: Option<crate::undo::Replay>,
    /// Insert Copied Cells: what was copied when it was asked for. It runs only on that copy.
    pub clip: Option<Clip>,
}

/// The copy an Insert Copied Cells waits with, whole: what was copied is inserted from it even
/// when another editor's row or column change ended copy mode while it waited.
#[derive(Clone)]
pub(crate) struct Clip {
    copy: gridcraft_engine::Clipboard,
    /// Copied from this file: the sheet, axis and ids of the copied lines, so an insert whose
    /// source lines were deleted meanwhile does not run.
    lines: Option<(Id, AxisKind, Vec<Id>)>,
}

impl std::fmt::Debug for Clip {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Clip({} {} of {})", self.copy.sheet, self.copy.selected.a1(), self.copy.doc_uid)
    }
}

/// Which copy a clipboard holds (its snapshot, sheet, range and file), cheap to keep.
#[derive(Clone)]
pub(crate) struct CopyId(Arc<gridcraft_model::Workbook>, usize, RangeRef, u64);

impl CopyId {
    pub(crate) fn of(c: &gridcraft_engine::Clipboard) -> CopyId {
        CopyId(c.wb.clone(), c.sheet, c.selected, c.doc_uid)
    }
}

impl std::fmt::Debug for CopyId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "CopyId({} {} of {})", self.1, self.2.a1(), self.3)
    }
}

impl Clip {
    fn is(&self, c: &gridcraft_engine::Clipboard) -> bool {
        self.is_copy(&CopyId::of(c))
    }

    fn is_copy(&self, id: &CopyId) -> bool {
        Arc::ptr_eq(&self.copy.wb, &id.0) && self.copy.sheet == id.1 && self.copy.selected == id.2 && self.copy.doc_uid == id.3
    }

    /// Whether every copied line of this file is still there.
    fn source_kept(&self, layout: &Layout) -> bool {
        let Some((sheet, axis, ids)) = &self.lines else { return true };
        let Some(sl) = layout.sheet_index(*sheet).and_then(|i| layout.sheets.get(i)) else { return false };
        ids.iter().all(|id| matches!(sl.axis(*axis).pos_of(*id), Lookup::At(_)))
    }
}

/// Told when what was copied changed while an Insert Copied Cells waited for the lock.
pub const CLIPBOARD_CHANGED_TEXT: &str = "You copied something else while your Insert Copied Cells waited for its turn, so nothing was inserted. Copy what you want to insert and do it again.";
/// Told when the user ended copy mode (Esc) while an Insert Copied Cells waited for the lock.
pub const COPY_ENDED_TEXT: &str =
    "You ended copy mode while your Insert Copied Cells waited for its turn, so nothing was inserted. Copy what you want to insert and do it again.";
/// Told when another editor deleted the copied rows or columns while an Insert Copied Cells
/// waited for the lock.
pub const COPY_DELETED_TEXT: &str =
    "Another editor deleted the rows or columns you copied while your Insert Copied Cells waited for its turn, so nothing was inserted.";
/// Told for Insert Cut Cells of whole rows or columns of the same file while editing live.
pub const CUT_LINES_TEXT: &str =
    "Inserting cut rows or columns is not shared yet while editing live. Copy them and insert the copy, then delete the originals.";

/// Puts back the copy an Insert Copied Cells waited with when another editor's row or column
/// change ended copy mode on that very copy while it waited (`ended_by_others`: the copy their
/// change ended). `Err` is the text for the user when they copied something else or ended copy
/// mode themselves meanwhile, or when the copied lines were deleted.
pub(crate) fn clipboard_kept(p: &Pending, session: &mut Session, layout: &Layout, ended_by_others: Option<&CopyId>) -> Result<(), String> {
    match (&p.clip, &session.clipboard) {
        (None, _) => Ok(()),
        (Some(clip), Some(c)) if clip.is(c) => Ok(()),
        (Some(_), None) if ended_by_others.is_none() => Err(COPY_ENDED_TEXT.to_owned()),
        (Some(clip), None) if !ended_by_others.is_some_and(|id| clip.is_copy(id)) => Err(CLIPBOARD_CHANGED_TEXT.to_owned()),
        (Some(clip), None) if !clip.source_kept(layout) => Err(COPY_DELETED_TEXT.to_owned()),
        (Some(clip), None) => {
            session.clipboard = Some(clip.copy.clone());
            Ok(())
        }
        (Some(_), Some(_)) => Err(CLIPBOARD_CHANGED_TEXT.to_owned()),
    }
}

fn axis_of(command: &str) -> Option<(AxisKind, bool)> {
    match command {
        "home.insertRows" => Some((AxisKind::Rows, true)),
        "home.insertColumns" => Some((AxisKind::Cols, true)),
        "home.deleteRows" => Some((AxisKind::Rows, false)),
        "home.deleteColumns" => Some((AxisKind::Cols, false)),
        _ => None,
    }
}

/// Insert Copied Cells: ordered when what was copied is whole rows or columns.
const INSERT_COPIED: &str = "home.insertCopiedCells";

/// The ordered command that carries `command` when, with these parameters, it changes whole rows
/// or columns: Insert or Delete Cells with a whole-row or whole-column shift is Insert or Delete
/// Rows (Columns), and Insert Copied Cells of copied rows or columns inserts lines. `None` when
/// it is a free edit (cells shifted within their rows or columns).
pub(crate) fn routed(session: &Session, command: &str, params: &Json) -> Option<&'static str> {
    let shift = params.get("shift").and_then(Json::as_str);
    match (command, shift) {
        ("home.insertCells", Some("row" | "entireRow")) => Some("home.insertRows"),
        ("home.insertCells", Some("column" | "entireColumn")) => Some("home.insertColumns"),
        ("home.deleteCells", Some("row" | "entireRow")) => Some("home.deleteRows"),
        ("home.deleteCells", Some("column" | "entireColumn")) => Some("home.deleteColumns"),
        (INSERT_COPIED, _) => {
            let copied = session.clipboard.as_ref()?.selected;
            (copied.is_full_rows() || copied.is_full_cols()).then_some(INSERT_COPIED)
        }
        _ => None,
    }
}

/// Insert Copied Cells of whole rows or columns: the line the copy goes before, by id.
fn request_copied(session: &Session, layout: &Layout, params: &Json) -> Result<Pending, String> {
    let doc = session.active().ok_or_else(|| "no workbook".to_owned())?;
    let clipboard = session.clipboard.as_ref().ok_or_else(|| "Nothing to paste.".to_owned())?;
    // A cut moves the lines within the file: inserted and deleted in one step, not yet ordered.
    if clipboard.cut && clipboard.doc_uid == doc.uid {
        return Err(CUT_LINES_TEXT.to_owned());
    }
    let copied = clipboard.selected;
    let axis = if copied.is_full_rows() { AxisKind::Rows } else { AxisKind::Cols };
    let lines = if axis == AxisKind::Rows { copied.height() } else { copied.width() };
    if lines as usize > LINES_MAX {
        return Err(TOO_MANY_TEXT.to_owned());
    }
    let sheet = match params.get("sheet") {
        Some(v) if v.is_u64() => v.as_u64().and_then(|i| usize::try_from(i).ok()).filter(|i| *i < doc.wb.sheets.len()),
        Some(v) => v.as_str().and_then(|n| doc.wb.sheet_index(n)),
        None => Some(doc.wb.active_sheet()),
    }
    .ok_or_else(|| "no such sheet".to_owned())?;
    let sl = layout.sheets.get(sheet).ok_or_else(|| "no such sheet".to_owned())?;
    let at = match params.get("at").and_then(Json::as_str) {
        Some(t) => CellRef::parse(t.trim()).ok_or_else(|| format!("not a cell: {t}"))?,
        None => doc.selection.current().start,
    };
    let pos = if axis == AxisKind::Rows { at.row } else { at.col };
    let line = sl.axis(axis).id_at(pos).ok_or_else(|| "the change lies outside the worksheet".to_owned())?;
    // The copied lines by id, when copied from this file.
    let source = layout.sheets.get(clipboard.sheet).filter(|_| clipboard.doc_uid == doc.uid).map(|src| {
        let (a, b) = span_of(copied, axis);
        (src.id, axis, (a..=b).filter_map(|p| src.axis(axis).id_at(p)).collect())
    });
    Ok(Pending {
        command: INSERT_COPIED.to_owned(),
        anchors: vec![Slot { sheet: sl.id, axis, line }],
        count: lines,
        undelete: None,
        undo: None,
        clip: Some(Clip { copy: clipboard.clone(), lines: source }),
    })
}

fn parse_span(text: &str) -> Option<RangeRef> {
    let t = text.trim();
    RangeRef::parse(t).or_else(|| if t.contains(':') { None } else { RangeRef::parse(&format!("{t}:{t}")) })
}

fn span_of(r: RangeRef, axis: AxisKind) -> (u32, u32) {
    let (a, b) = if axis == AxisKind::Rows { (r.start.row, r.end.row) } else { (r.start.col, r.end.col) };
    (a.min(b), a.max(b))
}

/// Reads what the command names (its parameters, else the selection) into a [`Pending`].
pub(crate) fn request(session: &Session, layout: &Layout, command: &str, params: &Json) -> Result<Pending, String> {
    if command == INSERT_COPIED {
        return request_copied(session, layout, params);
    }
    let (axis, insert) = axis_of(command).ok_or_else(|| "not an ordered command".to_owned())?;
    let doc = session.active().ok_or_else(|| "no workbook".to_owned())?;
    let sheet = match params.get("sheet") {
        Some(v) if v.is_u64() => v.as_u64().and_then(|i| usize::try_from(i).ok()).filter(|i| *i < doc.wb.sheets.len()),
        Some(v) => v.as_str().and_then(|n| doc.wb.sheet_index(n)),
        None => Some(doc.wb.active_sheet()),
    }
    .ok_or_else(|| "no such sheet".to_owned())?;
    let sl = layout.sheets.get(sheet).ok_or_else(|| "no such sheet".to_owned())?;
    let key = if axis == AxisKind::Rows { "rows" } else { "cols" };
    let text = params.get(key).or_else(|| params.get("range")).and_then(Json::as_str);
    let count_param = params.get("count").and_then(Json::as_u64).and_then(|c| u32::try_from(c).ok());
    let spans: Vec<(u32, u32)> = match text {
        Some(t) if !insert => {
            t.split(',').map(|p| parse_span(p).map(|r| span_of(r, axis)).ok_or_else(|| format!("not a range: {p}"))).collect::<Result<_, _>>()?
        }
        Some(t) => vec![parse_span(t).map(|r| span_of(r, axis)).ok_or_else(|| format!("not a range: {t}"))?],
        None if insert => vec![span_of(doc.selection.current(), axis)],
        None => doc.selection.ranges.iter().map(|r| span_of(*r, axis)).collect(),
    };
    let make = |line: Id| Slot { sheet: sl.id, axis, line };
    if insert {
        let (a, b) = spans.first().copied().ok_or_else(|| "no rows or columns named".to_owned())?;
        let count = count_param.unwrap_or(b - a + 1).max(1);
        if count as usize > LINES_MAX {
            return Err(TOO_MANY_TEXT.to_owned());
        }
        let line = sl.axis(axis).id_at(a).ok_or_else(|| "the change lies outside the worksheet".to_owned())?;
        return Ok(Pending { command: command.to_owned(), anchors: vec![make(line)], count, undelete: None, undo: None, clip: None });
    }
    let spans: Vec<(u32, u32)> = match (count_param, spans.first()) {
        (Some(c), Some((a, _))) => vec![(*a, a.saturating_add(c.max(1) - 1))],
        _ => spans,
    };
    let mut anchors = Vec::new();
    for (a, b) in spans {
        if anchors.len().saturating_add((b - a) as usize) >= LINES_MAX {
            return Err(TOO_MANY_TEXT.to_owned());
        }
        anchors.extend((a..=b).filter_map(|p| sl.axis(axis).id_at(p)).map(make));
    }
    Ok(Pending { command: command.to_owned(), anchors, count: 0, undelete: None, undo: None, clip: None })
}

fn name_of(axis: AxisKind, a: u32, b: u32) -> String {
    if axis == AxisKind::Rows { format!("{}:{}", a + 1, b + 1) } else { RangeRef::cols(a, b).a1() }
}

/// The command's parameters for the lines where its anchors are now. `Err` is the text for the
/// user (nothing is left to do).
pub(crate) fn resolve(p: &Pending, layout: &Layout) -> Result<Json, String> {
    let first = p.anchors.first().ok_or_else(|| GONE_TEXT.to_owned())?;
    let i = layout.sheet_index(first.sheet).ok_or_else(|| GONE_TEXT.to_owned())?;
    let sl = layout.sheets.get(i).ok_or_else(|| GONE_TEXT.to_owned())?;
    let axis = first.axis;
    let key = if axis == AxisKind::Rows { "rows" } else { "cols" };
    if p.command.ends_with("insertRows") || p.command.ends_with("insertColumns") || p.command == INSERT_COPIED {
        let at = match sl.axis(axis).pos_of(first.line) {
            Lookup::At(x) => x,
            Lookup::Deleted { after: Some(x), .. } => x,
            Lookup::Deleted { after: None, before: Some(x) } => x + 1,
            _ => return Err(GONE_TEXT.to_owned()),
        };
        if p.command == INSERT_COPIED {
            let cell = if axis == AxisKind::Rows { CellRef::new(at, 0) } else { CellRef::new(0, at) };
            return Ok(json!({ "at": cell.a1(), "sheet": i }));
        }
        let last = at.saturating_add(p.count.max(1) - 1);
        return Ok(json!({ key: name_of(axis, at, last), "sheet": i }));
    }
    let mut positions: Vec<u32> = p
        .anchors
        .iter()
        .filter_map(|s| match sl.axis(axis).pos_of(s.line) {
            Lookup::At(x) => Some(x),
            _ => None,
        })
        .collect();
    positions.sort_unstable();
    positions.dedup();
    if positions.is_empty() {
        return Err(GONE_TEXT.to_owned());
    }
    let mut runs: Vec<(u32, u32)> = Vec::new();
    for x in positions {
        match runs.last_mut() {
            Some(r) if r.1 + 1 == x => r.1 = x,
            _ => runs.push((x, x)),
        }
    }
    let text = runs.iter().map(|(a, b)| name_of(axis, *a, *b)).collect::<Vec<_>>().join(",");
    Ok(json!({ key: text, "sheet": i }))
}

/// A hub that counts the relay's join answers, so a rejoin (which releases this peer's locks)
/// is told. Everything else passes through.
pub struct Tracked<H> {
    inner: H,
    joins: Arc<AtomicU64>,
}

impl<H> Tracked<H> {
    pub(crate) fn new(inner: H) -> (Self, Arc<AtomicU64>) {
        let joins = Arc::new(AtomicU64::new(0));
        (Tracked { inner, joins: joins.clone() }, joins)
    }

    /// The host's hub.
    pub fn inner(&self) -> &H {
        &self.inner
    }

    /// The host's hub, to steer its transport.
    pub fn inner_mut(&mut self) -> &mut H {
        &mut self.inner
    }
}

impl<H: Hub> Hub for Tracked<H> {
    fn send(&mut self, msg: ClientMsg) -> craft_collab::Result<()> {
        self.inner.send(msg)
    }

    fn poll(&mut self) -> Vec<ServerMsg> {
        let msgs = self.inner.poll();
        let n = msgs.iter().filter(|m| matches!(m, ServerMsg::Joined { .. })).count();
        if n > 0 {
            self.joins.fetch_add(n as u64, Ordering::Relaxed);
        }
        msgs
    }

    fn connected(&self) -> bool {
        self.inner.connected()
    }

    fn set_token(&mut self, token: String) {
        self.inner.set_token(token);
    }

    fn set_space(&mut self, space: u32) {
        self.inner.set_space(space);
    }

    fn close(&mut self) {
        self.inner.close();
    }
}

/// Sends what the lock's queue asks for, best effort: a failed send is the same as a lost
/// message, which the queue's wait and the relay's lease already cover. The one place the
/// lock's messages leave this crate (the fencing token rides in `core.unlock` itself).
pub(crate) fn send_actions<H: Hub>(core: &mut craft_live::LiveEditing<Tracked<H>, crate::kind::Grid>, actions: &[craft_live::ordered::Action]) {
    use craft_live::ordered::Action;
    for a in actions {
        let sent = match a {
            Action::SendLock => core.lock(SCOPE),
            Action::SendUnlock => core.unlock(SCOPE),
        };
        if let Err(e) = sent {
            log::debug!("gridcraft-live: the structure lock message was not sent: {e}");
        }
    }
}
