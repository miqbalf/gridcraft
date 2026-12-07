//! Exclusive steps (steps design 2.10, 12): a command live editing cannot merge runs once on the
//! drained room and travels as one ordered op; every window and the saved file agree.

use gridcraft_core::RangeRef;
use gridcraft_live::{Ran, STEP_NO_SAVER_TEXT, STEP_OLD_PEER_TEXT, UNDO_REFUSED_TEXT, gate, workbook_from_state};
use serde_json::json;

use crate::fingerprint::{diff, whole};
use crate::support::{NAMES, Room, a1};

fn merges(room: &Room, i: usize) -> Vec<RangeRef> {
    room.wb(i).sheet(0).unwrap().merges.clone()
}

/// The workbook the document service would save from peer `i`'s replica.
fn saved(room: &Room, i: usize) -> gridcraft_model::Workbook {
    workbook_from_state(&room.base(), &room.replica_state(i), None).unwrap()
}

/// Every peer, and what the service saves, hold the same workbook.
fn assert_agree(room: &Room, what: &str) {
    let first = whole(room.wb(0));
    for i in 1..room.peers.len() {
        let w = whole(room.wb(i));
        assert!(w == first, "{what}: peer {i} differs:\n{}", diff(&first, &w));
    }
    let s = whole(&saved(room, 0));
    assert!(s == first, "{what}: the saved file differs:\n{}", diff(&first, &s));
}

#[test]
fn a_merge_runs_as_a_step_and_reaches_everyone_and_the_file() {
    let mut room = Room::with_steps(2);
    assert!(room.peers[0].live.allows("home.mergeCells"), "a step command is offered while live");
    room.select(0, "A1:B2");
    let r = room.run(0, "home.mergeCells", json!({}));
    assert_eq!(r, Ok(Ran::Queued));
    room.settle();
    assert_eq!(merges(&room, 0), vec![RangeRef::parse("A1:B2").unwrap()]);
    assert_eq!(merges(&room, 1), merges(&room, 0), "the other editor has it");
    room.assert_all_live("merge step");
    assert_agree(&room, "merge step");
    assert!(room.peers.iter().all(|p| !p.live.step_open()), "the step ended");
}

#[test]
fn a_late_joiner_builds_the_step_from_the_room() {
    let mut room = Room::with_steps(2);
    room.run(0, "home.mergeCells", json!({"range": "C3:D4"})).unwrap();
    room.settle();
    let j = room.join("Carol", craft_live::Access::Edit, None);
    room.settle();
    assert_eq!(merges(&room, j), merges(&room, 0));
    assert_agree(&room, "late joiner");
}

#[test]
fn tabs_added_renamed_moved_and_deleted_by_steps_agree() {
    let mut room = Room::with_steps(2);
    room.run(0, "home.insertSheet", json!({"name": "Extra"})).unwrap();
    room.settle();
    room.run(1, "cell.set", json!({"cell": "Extra!B2", "input": "on the new tab"})).unwrap();
    room.settle();
    assert_agree(&room, "insert sheet");
    let names = |room: &Room, i: usize| room.wb(i).sheets.iter().map(|s| s.name.clone()).collect::<Vec<_>>();
    assert!(names(&room, 1).contains(&"Extra".to_owned()), "{:?}", names(&room, 1));
    room.run(1, "sheet.rename", json!({"sheet": 0, "name": "Renamed"})).unwrap();
    room.settle();
    assert_agree(&room, "rename");
    assert_eq!(names(&room, 0)[0], "Renamed");
    room.run(0, "sheet.move", json!({"sheet": 0, "to": 2})).unwrap();
    room.settle();
    assert_agree(&room, "move");
    room.run(0, "home.deleteSheet", json!({"sheet": "Extra"})).unwrap();
    room.settle();
    assert_agree(&room, "delete");
    assert!(!names(&room, 1).contains(&"Extra".to_owned()));
    room.assert_all_live("tabs");
}

#[test]
fn a_merge_written_before_a_row_insert_moves_with_it_in_the_file_too() {
    let mut room = Room::with_steps(2);
    room.run(0, "home.mergeCells", json!({"range": "A5:B6"})).unwrap();
    room.settle();
    room.run(1, "home.insertRows", json!({"rows": "2:3"})).unwrap();
    room.settle();
    assert_eq!(merges(&room, 0), vec![RangeRef::parse("A7:B8").unwrap()], "the live window moved it");
    assert_eq!(saved(&room, 0).sheet(0).unwrap().merges, merges(&room, 0), "the file built from the room agrees");
    assert_agree(&room, "merge then insert");
    room.run(0, "home.deleteRows", json!({"rows": "1:1"})).unwrap();
    room.settle();
    assert_agree(&room, "then delete");
}

#[test]
fn freeze_filter_and_rules_travel() {
    let mut room = Room::with_steps(2);
    room.select(0, "B3");
    room.run(0, "view.freezePanes", json!({})).unwrap();
    room.settle();
    room.select(1, "A1:C8");
    room.run(1, "data.filter", json!({})).unwrap();
    room.settle();
    assert_agree(&room, "freeze and filter");
    assert!(room.wb(1).sheet(0).unwrap().freeze.is_some());
    assert!(room.wb(0).sheet(0).unwrap().autofilter.is_some());
}

#[test]
fn group_rows_shares_the_outline() {
    let mut room = Room::with_steps(2);
    room.select(0, "A2:A4");
    room.run(0, "data.group", json!({"rows": "2:4"})).unwrap();
    room.settle();
    assert_agree(&room, "group");
}

#[test]
fn undo_of_a_step_is_a_step_and_redo_too() {
    let mut room = Room::with_steps(2);
    room.run(0, "home.mergeCells", json!({"range": "A1:B2"})).unwrap();
    room.settle();
    room.run(0, "edit.undo", json!({})).unwrap();
    room.settle();
    assert!(merges(&room, 1).is_empty(), "undone for everyone");
    assert_agree(&room, "undo");
    room.run(0, "edit.redo", json!({})).unwrap();
    room.settle();
    assert_eq!(merges(&room, 1).len(), 1, "redone");
    assert_agree(&room, "redo");
}

#[test]
fn undo_is_refused_when_another_editor_changed_the_same_part_since() {
    let mut room = Room::with_steps(2);
    room.run(0, "home.mergeCells", json!({"range": "A1:B2"})).unwrap();
    room.settle();
    room.run(1, "home.mergeCells", json!({"range": "D1:E2"})).unwrap();
    room.settle();
    room.run(0, "edit.undo", json!({})).unwrap();
    room.settle();
    assert_eq!(merges(&room, 0).len(), 2, "nothing was undone");
    assert!(room.notices_of(0).iter().any(|n| n == UNDO_REFUSED_TEXT), "{:?}", room.notices_of(0));
    assert_agree(&room, "refused undo");
}

#[test]
fn steps_wait_for_a_saver_and_for_old_editors_to_leave() {
    let mut room = Room::with(2, crate::support::base_bytes(false), None);
    // A room with old-style editors (no `steps` capability) and no saver: today's text.
    assert!(!room.peers[0].live.allows("home.mergeCells"));
    assert_eq!(room.run(0, "home.mergeCells", json!({"range": "A1:B2"})), Err(gridcraft_live::NOT_YET_TEXT.to_owned()));
    let mut room = Room::with_steps(1);
    room.caps.clear();
    room.join(NAMES[1], craft_live::Access::Edit, None);
    room.settle();
    assert_eq!(room.run(0, "home.mergeCells", json!({"range": "A1:B2"})), Err(STEP_OLD_PEER_TEXT.to_owned()));
    let mut room = Room::with_steps(1);
    let saver = room.saver.take().unwrap();
    room.relay.drop_link(&saver);
    room.settle();
    assert_eq!(room.run(0, "home.mergeCells", json!({"range": "A1:B2"})), Err(STEP_NO_SAVER_TEXT.to_owned()));
}

#[test]
fn two_editors_asking_at_once_both_land_in_one_order() {
    let mut room = Room::with_steps(3);
    room.run(0, "home.mergeCells", json!({"range": "A1:B2"})).unwrap();
    room.run(1, "home.mergeCells", json!({"range": "D1:E2"})).unwrap();
    room.settle();
    assert_eq!(merges(&room, 2).len(), 2, "{:?}", merges(&room, 2));
    assert_agree(&room, "two at once");
}

#[test]
fn typing_during_a_step_is_kept() {
    let mut room = Room::with_steps(2);
    room.run(0, "home.mergeCells", json!({"range": "A1:B2"})).unwrap();
    room.pump(0);
    room.pump(1);
    room.run(1, "cell.set", json!({"cell": "F9", "input": "typed meanwhile"})).unwrap();
    room.settle();
    assert!(room.wb(0).sheet(0).unwrap().cell(a1("F9")).is_some());
    assert_agree(&room, "typing during a step");
}

/// The sweep (steps design 12): every step command, run with no parameters on a selection of the
/// fixture, lands on a second editor and in the saved file exactly as on its author. Commands
/// that need parameters (or a dialog) refuse with nothing changed; the sweep counts them.
#[test]
fn every_step_command_converges() {
    let (mut ran, mut refused) = (Vec::new(), Vec::new());
    for id in gate::STEP {
        let mut room = Room::with_steps(2);
        room.select(0, "A1:C8");
        let before = whole(room.wb(0));
        match room.run(0, id, json!({})) {
            Ok(_) => {}
            Err(e) => panic!("{id}: refused at the gate: {e}"),
        }
        room.settle();
        let notices = room.notices_of(0).to_vec();
        room.assert_all_live(id);
        let first = whole(room.wb(0));
        let second = whole(room.wb(1));
        assert!(first == second, "{id}: the other editor differs:\n{}", diff(&first, &second));
        let file = whole(&saved(&room, 0));
        assert!(file == first, "{id}: the saved file differs:\n{}", diff(&first, &file));
        if first == before { refused.push((*id, notices)) } else { ran.push(*id) }
    }
    eprintln!("step sweep: {} changed the workbook, {} changed nothing", ran.len(), refused.len());
    assert!(ran.len() >= 30, "too few step commands changed anything: {ran:?}");
}

/// The sweep with parameters and a setup: the step commands that need something to act on (a
/// table, a chart, a comment, a group) or a value, each on a room of its own. The setup runs as
/// steps too. Every case must converge; most must change the workbook.
#[test]
fn step_commands_with_parameters_converge() {
    type Case = (&'static [(&'static str, &'static str)], &'static str, &'static str);
    let table: &[(&str, &str)] = &[("insert.table", r#"{"range":"A1:C8"}"#)];
    let chart: &[(&str, &str)] = &[("insert.chart", r#"{"range":"A1:A8"}"#)];
    let comment: &[(&str, &str)] = &[("review.newComment", r#"{"cell":"A1","text":"look"}"#)];
    let group: &[(&str, &str)] = &[("data.group", r#"{"rows":"2:4"}"#)];
    let pivot: &[(&str, &str)] = &[("insert.pivotTable", "{}")];
    let cases: &[Case] = &[
        (table, "table.bandedColumns", "{}"),
        (table, "table.bandedRows", "{}"),
        (table, "table.convertToRange", "{}"),
        (table, "table.firstColumn", "{}"),
        (table, "table.headerRow", "{}"),
        (table, "table.lastColumn", "{}"),
        (table, "table.rename", r#"{"name":"Sales"}"#),
        (table, "table.resize", r#"{"range":"A1:C6"}"#),
        (table, "table.style", r#"{"style":"TableStyleMedium2"}"#),
        (table, "table.totalRow", r#"{"on":true}"#),
        (table, "table.insertSlicer", "{}"),
        (table, "table.summarizePivot", "{}"),
        (chart, "chart.addElement", r#"{"element":"title"}"#),
        (chart, "chart.changeColors", r#"{"palette":"monochrome"}"#),
        (chart, "chart.changeType", r#"{"type":"line"}"#),
        (chart, "chart.delete", "{}"),
        (chart, "chart.quickLayout", r#"{"layout":2}"#),
        (chart, "chart.switchRowColumn", "{}"),
        (chart, "chart.set", r#"{"title":"Totals"}"#),
        (comment, "review.deleteComment", r#"{"cell":"A1"}"#),
        (comment, "review.replyComment", r#"{"cell":"A1","text":"agreed"}"#),
        (comment, "review.resolveComment", r#"{"cell":"A1"}"#),
        (comment, "edit.clearComments", r#"{"range":"A1:C8"}"#),
        (group, "data.ungroup", r#"{"rows":"2:4"}"#),
        (group, "data.hideDetail", r#"{"rows":"2:4"}"#),
        (group, "data.showLevels", r#"{"rows":1}"#),
        (pivot, "pivot.delete", "{}"),
        (pivot, "pivot.grandTotals", r#"{"mode":"off"}"#),
        (pivot, "pivot.reportLayout", r#"{"layout":"tabular"}"#),
        (pivot, "pivot.refresh", "{}"),
        (&[("home.mergeCells", r#"{"range":"A1:B2"}"#)], "home.unmergeCells", r#"{"range":"A1:B2"}"#),
        (&[("view.freezePanes", r#"{"cell":"B2"}"#)], "view.unfreezePanes", "{}"),
        (&[("data.filter", "{}")], "data.clearFilter", "{}"),
        (
            &[("home.conditionalFormat", r#"{"range":"A1:A8","rule":{"type":"cellIs","operator":"greater","value":"3"}}"#)],
            "home.clearRules",
            r#"{"sheet":true}"#,
        ),
        (&[("formulas.defineName", r#"{"name":"Foo","refersTo":"=Sheet1!$A$1:$A$3"}"#)], "formulas.deleteName", r#"{"name":"Foo"}"#),
        (&[("insert.link", r#"{"cell":"D1","target":"https://example.com"}"#)], "edit.clearHyperlinks", r#"{"range":"D1"}"#),
        (&[("review.protectSheet", "{}")], "review.unprotectSheet", "{}"),
        (&[("home.insertSheet", r#"{"name":"Hidden"}"#), ("sheet.hide", r#"{"sheet":"Hidden"}"#)], "sheet.unhide", r#"{"sheet":"Hidden"}"#),
        (
            &[],
            "home.conditionalFormat",
            r#"{"range":"A1:A8","rule":{"type":"cellIs","operator":"greater","value":"3","style":{"font":{"bold":true}}}}"#,
        ),
        (&[], "data.validation", r#"{"range":"A1:A3","type":"whole","operator":"between","formula1":"1","formula2":"9"}"#),
        (&[], "formulas.defineName", r#"{"name":"Foo","refersTo":"=Sheet1!$A$1:$A$3"}"#),
        (&[], "formulas.calculationOptions", r#"{"mode":"manual"}"#),
        (&[], "file.properties", r#"{"title":"Budget"}"#),
        (&[], "home.newCellStyle", r#"{"name":"Mine"}"#),
        (&[], "insert.link", r#"{"cell":"D1","target":"https://example.com"}"#),
        (&[], "insert.equation", r#"{"latex":"x^2"}"#),
        (&[], "pageLayout.margins", r#"{"preset":"wide"}"#),
        (&[], "pageLayout.orientation", r#"{"orientation":"landscape"}"#),
        (&[], "pageLayout.size", r#"{"paper":"A4"}"#),
        (&[], "pageLayout.scaleToFit", r#"{"scale":80}"#),
        (&[], "pageLayout.theme", r#"{"name":"Ocean"}"#),
        (&[], "pageLayout.themeFonts", r#"{"major":"Arial","minor":"Arial"}"#),
        (&[], "pageLayout.breaks", r#"{"insert":true,"cell":"A5"}"#),
        (&[], "sheet.rename", r#"{"name":"Budget"}"#),
        (&[], "sheet.tabColor", r#"{"color":"FF0000"}"#),
        (&[], "sheet.move", r#"{"sheet":0,"to":1}"#),
        (&[], "sheet.move", r#"{"sheet":0,"to":1,"copy":true}"#),
        (&[], "data.outlineSettings", r#"{"summaryBelow":false}"#),
        (&[], "view.freezePanes", r#"{"cell":"B2"}"#),
        (&[], "python.set", r#"{"cell":"E1","code":"1+1"}"#),
        (&[], "data.getData", r#"{"text":"a,b\n1,2"}"#),
        (&[], "draw.stroke", r#"{"points":[[1,1],[20,20]]}"#),
        (&[], "automate.newScript", r#"{"name":"s","commands":[{"command":"home.bold","params":{}}]}"#),
        (&[], "review.protectWorkbook", "{}"),
    ];
    let mut changed = 0;
    let mut unchanged = Vec::new();
    for (setup, id, params) in cases {
        let mut room = Room::with_steps(2);
        room.select(0, "A1:C8");
        for (sid, sp) in *setup {
            let p: serde_json::Value = serde_json::from_str(sp).unwrap();
            assert!(room.run(0, sid, p).is_ok(), "{id}: setup {sid} refused");
            room.settle();
            assert!(room.notices_of(0).is_empty(), "{id}: setup {sid} told {:?}", room.notices_of(0));
            room.select(0, "A1:C8");
        }
        let before = whole(room.wb(0));
        let p: serde_json::Value = serde_json::from_str(params).unwrap();
        assert!(room.run(0, id, p).is_ok(), "{id}: refused at the gate");
        room.settle();
        room.assert_all_live(id);
        let first = whole(room.wb(0));
        let second = whole(room.wb(1));
        assert!(first == second, "{id}: the other editor differs:\n{}", diff(&first, &second));
        let file = whole(&saved(&room, 0));
        assert!(file == first, "{id}: the saved file differs:\n{}", diff(&first, &file));
        if first == before {
            unchanged.push((*id, room.notices_of(0).to_vec()));
        } else {
            changed += 1;
        }
    }
    eprintln!("parameter sweep: {changed} changed, unchanged: {unchanged:?}");
    assert!(changed * 10 >= cases.len() * 8, "too many cases changed nothing: {unchanged:?}");
}
