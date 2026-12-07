//! Fix round 1 of lane G1 (REVIEW.md): undo guard (C1), queued steps by id (C2), the pause holds
//! input (I2), pictures and charts per object (I3), hidden tabs (I4), the deferred undo (M3).

use gridcraft_core::{CellRef, RangeRef};
use gridcraft_live::{REDO_REFUSED_TEXT, Ran, UNDO_REFUSED_TEXT, workbook_from_state};
use serde_json::json;

use crate::fingerprint::{diff, whole};
use crate::support::{Room, a1, base_bytes, base_of};

fn names(wb: &gridcraft_model::Workbook) -> Vec<String> {
    wb.sheets.iter().map(|s| s.name.clone()).collect()
}

fn saved(room: &Room) -> gridcraft_model::Workbook {
    workbook_from_state(&room.base(), &room.replica_state(0), None).unwrap()
}

fn assert_agree(room: &Room, what: &str) {
    let first = whole(room.wb(0));
    for i in 1..room.peers.len() {
        let w = whole(room.wb(i));
        assert!(w == first, "{what}: peer {i} differs:\n{}", diff(&first, &w));
    }
    let s = whole(&saved(room));
    assert!(s == first, "{what}: the saved file differs:\n{}", diff(&first, &s));
}

fn text_at(wb: &gridcraft_model::Workbook, sheet: &str, cell: &str) -> Option<String> {
    let i = wb.sheet_index(sheet)?;
    wb.sheet(i)?.cell(a1(cell)).map(|c| format!("{:?}", c.value))
}

/// C1: Alice adds a tab, Bob types into it, Alice presses Undo: refused, Bob's text stays.
#[test]
fn undo_of_an_added_tab_is_refused_once_another_typed_into_it() {
    let mut room = Room::with_steps(2);
    room.run(0, "home.insertSheet", json!({"name": "N"})).unwrap();
    room.settle();
    room.run(1, "cell.set", json!({"cell": "N!A1", "input": "bob typed"})).unwrap();
    room.settle();
    room.run(0, "edit.undo", json!({})).unwrap();
    room.settle();
    assert!(room.notices_of(0).iter().any(|n| n == UNDO_REFUSED_TEXT), "{:?}", room.notices_of(0));
    for wb in [room.wb(0).clone(), room.wb(1).clone(), saved(&room)] {
        assert!(text_at(&wb, "N", "A1").is_some_and(|t| t.contains("bob typed")), "{:?}", names(&wb));
    }
    assert_agree(&room, "refused undo");
}

/// C1: Alice deletes a tab and undoes it; Bob fills the tab again; Alice's Redo is refused.
#[test]
fn redo_of_a_delete_is_refused_once_another_filled_the_tab() {
    let mut room = Room::with_steps(2);
    room.run(0, "home.deleteSheet", json!({"sheet": 1})).unwrap();
    room.settle();
    room.run(0, "edit.undo", json!({})).unwrap();
    room.settle();
    assert_eq!(names(room.wb(1)).len(), 2, "the tab is back");
    let tab = names(room.wb(1))[1].clone();
    room.run(1, "cell.set", json!({"cell": format!("{tab}!B2"), "input": "bob again"})).unwrap();
    room.settle();
    room.run(0, "edit.redo", json!({})).unwrap();
    room.settle();
    assert!(room.notices_of(0).iter().any(|n| n == REDO_REFUSED_TEXT), "{:?}", room.notices_of(0));
    assert!(text_at(&saved(&room), &tab, "B2").is_some(), "Bob's cell is in the file");
    assert_agree(&room, "refused redo");
}

/// C1: a step that changed a sheet (a merge) is not undone once another editor typed in that
/// sheet; with nobody else in between it still is (the earlier test `undo_of_a_step_is_a_step...`).
#[test]
fn undo_of_a_merge_is_refused_once_another_typed_on_the_sheet() {
    let mut room = Room::with_steps(2);
    room.run(0, "home.mergeCells", json!({"range": "A1:B2"})).unwrap();
    room.settle();
    room.run(1, "cell.set", json!({"cell": "A1", "input": "title"})).unwrap();
    room.settle();
    room.run(0, "edit.undo", json!({})).unwrap();
    room.settle();
    assert!(room.notices_of(0).iter().any(|n| n == UNDO_REFUSED_TEXT), "{:?}", room.notices_of(0));
    assert_eq!(room.wb(1).sheet(0).unwrap().merges.len(), 1);
    assert_agree(&room, "merge undo refused");
}

/// C2 (review probe): Alice asks to delete the tab she looks at (Sheet2) while Bob's step moves
/// it to the front. Her step deletes Sheet2, not whatever sits at her old index.
#[test]
fn a_queued_step_acts_on_its_tab_by_id() {
    let mut room = Room::with_steps(2);
    room.peers[0].session.execute("sheet.activate", json!({"sheet": 1})).unwrap();
    room.run(1, "sheet.move", json!({"sheet": 1, "to": 0})).unwrap();
    room.pump(1);
    room.run(0, "home.deleteSheet", json!({})).unwrap();
    room.settle();
    assert_eq!(names(room.wb(1)), vec!["Sheet1".to_owned()], "Sheet2 went, Sheet1 stayed");
    assert_agree(&room, "delete by id");
}

/// C2: a queued step's tab is gone by the time it runs: refused with a notice, nothing else goes.
#[test]
fn a_queued_step_whose_tab_went_is_refused() {
    let mut room = Room::with_steps(2);
    room.peers[0].session.execute("sheet.activate", json!({"sheet": 1})).unwrap();
    room.run(1, "home.deleteSheet", json!({"sheet": 1})).unwrap();
    room.pump(1);
    room.run(0, "home.mergeCells", json!({"range": "A1:B2"})).unwrap();
    room.settle();
    assert_eq!(names(room.wb(1)), vec!["Sheet1".to_owned()]);
    assert!(room.wb(1).sheet(0).unwrap().merges.is_empty(), "nothing merged on another tab");
    assert!(room.notices_of(0).iter().any(|n| n == gridcraft_live::STEP_TARGET_GONE_TEXT), "{:?}", room.notices_of(0));
    assert_agree(&room, "target gone");
}

/// C2: rows another editor inserts before a queued step runs move its cells with them.
#[test]
fn a_queued_step_follows_its_cells_over_an_insert() {
    let mut room = Room::with_steps(3);
    room.run(1, "home.mergeCells", json!({"range": "D1:E2"})).unwrap();
    room.pump(1);
    room.select(0, "A5:B6");
    room.run(0, "home.mergeCells", json!({})).unwrap();
    room.run(2, "home.insertRows", json!({"rows": "1:2"})).unwrap();
    room.settle();
    let merges = room.wb(1).sheet(0).unwrap().merges.clone();
    assert!(merges.contains(&RangeRef::parse("A7:B8").unwrap()), "{merges:?}");
    assert_agree(&room, "cells by id");
}

/// I2: while another editor's step runs, this window keeps its edits and replays them after.
#[test]
fn a_paused_window_holds_its_input_and_replays_it() {
    let mut room = Room::with_steps(2);
    room.run(0, "home.mergeCells", json!({"range": "A1:B2"})).unwrap();
    for _ in 0..3 {
        room.pump(0);
        room.pump(1);
        if room.peers[1].live.paused_by().is_some() {
            break;
        }
    }
    assert!(room.peers[1].live.paused_by().is_some(), "Bob is paused");
    assert_eq!(room.run(1, "cell.set", json!({"cell": "F9", "input": "kept"})), Ok(Ran::Queued), "held, not run");
    assert!(room.wb(1).sheet(0).unwrap().cell(a1("F9")).is_none(), "not run while paused");
    room.settle();
    assert!(room.wb(0).sheet(0).unwrap().cell(a1("F9")).is_some(), "replayed after the step");
    assert_agree(&room, "held input");
}

/// I3: each chart and picture is its own value: changing one chart does not send the sheet's
/// pictures again.
#[test]
fn a_chart_change_does_not_resend_the_sheet_s_pictures() {
    use base64::Engine;
    let mut room = Room::with_steps(2);
    let png = {
        let mut wb = base_of(&base_bytes(false));
        let _ = &mut wb;
        // A large picture: 600 KB of data in a valid PNG wrapper is not needed; the engine keeps
        // the bytes it is given.
        let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
        bytes.extend((0..600_000u32).map(|i| (i % 251) as u8));
        base64::engine::general_purpose::STANDARD.encode(bytes)
    };
    room.run(0, "insert.picture", json!({"base64": png, "name": "big.png"})).unwrap();
    room.settle();
    room.run(0, "insert.chart", json!({"range": "A1:A8"})).unwrap();
    room.settle();
    let sizes_before = room.peers[0].sizes.borrow().len();
    room.run(0, "chart.set", json!({"title": "Totals"})).unwrap();
    room.settle();
    let sent: Vec<usize> = room.peers[0].sizes.borrow()[sizes_before..].to_vec();
    assert!(!sent.is_empty() && sent.iter().all(|n| *n < 100_000), "the chart step re-sent the picture: {sent:?}");
    let keys: Vec<String> = room.peers[1].live.replica().unwrap().extras().into_keys().collect();
    assert!(keys.iter().any(|k| k.contains("/obj/chart/")) && keys.iter().any(|k| k.contains("/obj/image/")), "{keys:?}");
    assert_agree(&room, "objects per key");
}

/// I4: a file whose second tab is hidden: unhide it, then delete the first tab.
#[test]
fn unhide_then_delete_works_when_the_file_hid_the_other_tab() {
    let mut wb = base_of(&base_bytes(false));
    std::sync::Arc::make_mut(&mut wb.sheets[1]).visibility = gridcraft_model::Visibility::Hidden;
    let bytes = gridcraft_engine::io::save_bytes(&wb, crate::support::FILE).unwrap();
    let mut room = Room::stepping(2, bytes);
    room.run(0, "sheet.unhide", json!({"sheet": 1})).unwrap();
    room.settle();
    room.run(0, "home.deleteSheet", json!({"sheet": 0})).unwrap();
    room.settle();
    assert!(room.notices_of(0).is_empty(), "{:?}", room.notices_of(0));
    assert_eq!(names(room.wb(1)).len(), 1);
    assert_agree(&room, "unhide then delete");
}

/// M3: Ctrl+Z on a step, then typing before the room grants the undo: the step is undone, the
/// typing stays.
#[test]
fn a_deferred_step_undo_undoes_that_step_not_later_typing() {
    let mut room = Room::with_steps(2);
    room.run(0, "home.mergeCells", json!({"range": "A1:B2"})).unwrap();
    room.settle();
    room.run(0, "edit.undo", json!({})).unwrap();
    room.run(0, "cell.set", json!({"cell": "F2", "input": "typed after"})).unwrap();
    room.settle();
    assert!(room.wb(1).sheet(0).unwrap().merges.is_empty(), "the merge was undone");
    assert!(room.wb(1).sheet(0).unwrap().cell(CellRef::new(1, 5)).is_some(), "the typing stayed");
    assert_agree(&room, "deferred undo");
}
