//! G0: commands that were refused while editing live and only change what the room already
//! shares (cells, formats, sizes, hidden flags, rows and columns through the lock). Each one is
//! run by one peer while another edits at the same time; the peers must agree, agree with the
//! base plus the room's state, and the workbook saved from that state must read back the same.

use craft_live::Access;
use gridcraft_core::Value;
use gridcraft_engine::{DocState, Session, Trust, io};
use gridcraft_live::{NOT_YET_TEXT, Ran, volatile_for, workbook_from_state};
use serde_json::{Value as Json, json};

use crate::support::{FILE, Room, a1, base_bytes, diff, finger};
use crate::{Rng, seeds_or};

/// The shared state, the oracle built from it and the saved file all show what the peers show.
fn assert_converged(room: &Room, what: &str) {
    room.assert_all_live(what);
    let first = room.finger(0);
    for i in 1..room.peers.len() {
        let other = room.finger(i);
        assert!(first == other, "{what}: peers 0 and {i} differ\n{}", diff(&first, &other));
    }
    let state = room.replica_state(0);
    let base = room.base();
    let source = volatile_for(&base, &state).unwrap();
    let oracle = workbook_from_state(&base, &state, Some(source)).unwrap();
    let want = finger(&oracle);
    assert!(first == want, "{what}: the peers differ from base plus state\n{}", diff(&first, &want));
    let bytes = io::save_bytes(&oracle, FILE).unwrap();
    let saved = io::open_bytes(FILE, &bytes).unwrap().0;
    let back = finger(&saved);
    assert!(first == back, "{what}: the saved file reads back differently\n{}", diff(&first, &back));
}

/// Peer 0 runs `id` while peer 1 types into a cell the command does not touch (and, when given,
/// one it does): both edits are kept or one wins, and everything converges.
fn shared(room: &mut Room, id: &str, params: Json, inside: Option<&str>) -> Json {
    let before = room.finger(0);
    room.run(1, "cell.set", json!({"cell": "J20", "input": "bob was here"})).unwrap();
    if let Some(cell) = inside {
        room.run(1, "cell.set", json!({"cell": cell, "input": "bob inside"})).unwrap();
    }
    let out = match room.run(0, id, params) {
        Ok(Ran::Done(v)) => v,
        other => panic!("{id}: expected it to run now, got {other:?}"),
    };
    room.settle();
    assert_converged(room, id);
    assert!(room.notices_of(0).iter().all(|n| n != NOT_YET_TEXT), "{id} was refused: {:?}", room.notices_of(0));
    assert_ne!(room.finger(0), before, "{id} changed the workbook");
    let bob = room.wb(0).sheet(0).unwrap().cell(a1("J20")).map(|c| c.value.clone());
    assert_eq!(bob, Some(Value::Text("bob was here".into())), "{id}: the other editor's concurrent edit is kept");
    out
}

fn value(room: &Room, i: usize, cell: &str) -> Value {
    room.wb(i).sheet(0).unwrap().cell(a1(cell)).map(|c| c.value.clone()).unwrap_or(Value::Empty)
}

/// A base made by running engine commands on the standard one.
fn base_with(setup: &[(&str, Json)]) -> Vec<u8> {
    let mut s = Session::new();
    let wb = io::open_bytes(FILE, &base_bytes(false)).unwrap().0;
    s.add_document(DocState::new(wb, None, FILE.into(), Trust::FromFile));
    for (id, p) in setup {
        s.execute(id, p.clone()).unwrap_or_else(|e| panic!("setup {id}: {e}"));
    }
    io::save_bytes(&s.active().unwrap().wb, FILE).unwrap()
}

#[test]
fn sort_is_shared() {
    let mut room = Room::new(2);
    shared(&mut room, "data.sortDescending", json!({"range": "A1:A8", "column": "A"}), None);
    assert_eq!(value(&room, 1, "A1"), Value::Number(8.0));
    shared(&mut room, "data.sortAscending", json!({"range": "A1:A8", "column": "A"}), None);
    assert_eq!(value(&room, 1, "A1"), Value::Number(1.0));
    shared(&mut room, "data.sort", json!({"range": "A1:C8", "header": false, "keys": [{"column": "C", "order": "desc"}]}), Some("E3"));
    assert_eq!(value(&room, 1, "C1"), Value::Text("xx 7".into()));
    assert_eq!(value(&room, 1, "A1"), Value::Number(8.0), "rows move whole");
}

#[test]
fn a_sort_racing_a_typed_value_in_its_range_converges() {
    let mut rng = Rng(7);
    for seed in seeds_or(8) {
        let mut room = Room::new(2);
        let cell = format!("A{}", 1 + rng.below(8));
        room.run(1, "cell.set", json!({"cell": cell, "input": format!("{seed}")})).unwrap();
        room.run(0, "data.sortDescending", json!({"range": "A1:A8", "column": "A"})).unwrap();
        if seed % 2 == 0 {
            room.pump(1);
        }
        room.settle();
        assert_converged(&room, &format!("seed {seed}"));
    }
}

#[test]
fn remove_duplicates_and_text_to_columns_are_shared() {
    let mut room = Room::new(2);
    room.run(0, "range.setValues", json!({"range": "A1:A4", "values": [[1], [1], [2], [2]]})).unwrap();
    room.settle();
    let out = shared(&mut room, "data.removeDuplicates", json!({"range": "A1:A8", "header": false}), None);
    assert_eq!(out["removed"], 2);
    room.run(1, "cell.set", json!({"cell": "E1", "input": "a,b,c"})).unwrap();
    room.settle();
    shared(&mut room, "data.textToColumns", json!({"range": "E1", "delimiters": [","]}), None);
    assert_eq!(value(&room, 1, "G1"), Value::Text("c".into()));
}

#[test]
fn table_remove_duplicates_is_shared() {
    let bytes = base_with(&[
        ("range.setValues", json!({"range": "E1:E5", "values": [["Name"], ["x"], ["x"], ["y"], ["y"]]})),
        ("insert.table", json!({"range": "E1:E5", "header": true})),
    ]);
    let mut room = Room::with(2, bytes, None);
    let tables = room.wb(0).sheet(0).unwrap().tables.clone();
    assert!(!tables.is_empty(), "the base has a table");
    let out = shared(&mut room, "table.removeDuplicates", json!({"range": "E1:E5"}), None);
    assert_eq!(out["removed"], 2, "{out}");
    assert_eq!(room.wb(1).sheet(0).unwrap().tables, tables, "the table itself is unchanged");
}

#[test]
fn what_if_tools_writing_cells_are_shared() {
    let mut room = Room::new(2);
    // B1 is =SUM(A1:A8) = 36.
    shared(&mut room, "data.goalSeek", json!({"set": "B1", "to": 100, "changing": "A1"}), None);
    assert!(matches!(value(&room, 1, "A1"), Value::Number(n) if (n - 65.0).abs() < 0.01));
    room.run(0, "range.setValues", json!({"range": "D3:D5", "values": [[1], [2], [3]]})).unwrap();
    room.run(0, "cell.set", json!({"cell": "E2", "input": "=A2*10"})).unwrap();
    room.settle();
    shared(&mut room, "data.dataTable", json!({"range": "D2:E5", "columnInput": "A2"}), None);
    assert_eq!(value(&room, 1, "E5"), Value::Number(30.0));
    shared(&mut room, "data.consolidate", json!({"sources": ["Sheet1!A1:A8", "Sheet1!D3:D5"], "destination": "G1", "function": "sum"}), None);
    shared(&mut room, "data.analysisToolPak", json!({"tool": "descriptive", "range": "A1:A8", "output": "L1"}), None);
}

#[test]
fn a_scenario_is_shown_to_everyone() {
    let bytes = base_with(&[("data.scenarioAdd", json!({"name": "High", "changing": "A1:A2", "values": [100, 200]}))]);
    let mut room = Room::with(2, bytes, None);
    shared(&mut room, "data.scenarioShow", json!({"name": "High"}), None);
    assert_eq!(value(&room, 1, "A2"), Value::Number(200.0));
}

#[test]
fn analysis_to_a_new_sheet_is_still_refused_and_put_back() {
    let mut room = Room::new(2);
    let (before, seq) = (room.finger(0), room.relay.seq());
    let sheets = room.wb(0).sheets.len();
    // The command runs (it is shared when it writes cells); a new sheet is not shared yet.
    let _ = room.run(0, "data.analysisToolPak", json!({"tool": "descriptive", "range": "A1:A8", "newSheet": "Stats"}));
    room.settle();
    assert_eq!(room.wb(0).sheets.len(), sheets, "the new sheet was taken back");
    assert_eq!(room.finger(0), before);
    assert!(room.notices_of(0).iter().any(|n| n == NOT_YET_TEXT), "the user is told: {:?}", room.notices_of(0));
    assert_eq!(room.relay.seq(), seq, "nothing was sent");
}

#[test]
fn solver_model_written_to_cells_is_shared() {
    let mut room = Room::new(2);
    let model = json!({"objective": "B1", "goal": "max", "variables": "A1:A2", "constraints": ["A1 <= 10"]});
    shared(&mut room, "data.solverSaveModel", json!({"to": "H1", "model": model}), None);
    assert!(room.wb(1).sheet(0).unwrap().cell(a1("H1")).and_then(|c| c.formula.clone()).is_some());
}

#[test]
fn checkboxes_are_shared() {
    let mut room = Room::new(2);
    shared(&mut room, "insert.checkbox", json!({"range": "E1:E3"}), None);
    assert_eq!(value(&room, 1, "E2"), Value::Bool(false));
    shared(&mut room, "cell.toggleCheckbox", json!({"cell": "E2"}), None);
    assert_eq!(value(&room, 1, "E2"), Value::Bool(true));
}

#[test]
fn insert_symbol_and_names_are_shared() {
    let bytes = base_with(&[("formulas.defineName", json!({"name": "Total", "refersTo": "=Sheet1!$A$1:$A$8"}))]);
    let mut room = Room::with(2, bytes, None);
    room.select(0, "C1");
    shared(&mut room, "insert.symbol", json!({"char": "€"}), None);
    assert_eq!(value(&room, 1, "C1"), Value::Text("xx 0€".into()));
    shared(&mut room, "formulas.pasteName", json!({"list": true, "at": "E1"}), None);
    assert_eq!(value(&room, 1, "E1"), Value::Text("Total".into()));
    // These only ask the window to edit a cell: allowed, nothing is sent until the edit is entered.
    let seq = room.relay.seq();
    for (id, p) in [
        ("formulas.insertFunction", json!({"name": "SUM"})),
        ("formulas.useInFormula", json!({"name": "Total"})),
        ("formulas.pasteName", json!({"name": "Total"})),
    ] {
        assert!(matches!(room.run(0, id, p), Ok(Ran::Done(_))), "{id} runs");
    }
    room.settle();
    assert_eq!(room.relay.seq(), seq, "nothing was sent");
}

#[test]
fn drag_and_drop_is_shared() {
    let mut room = Room::new(2);
    shared(&mut room, "range.move", json!({"range": "A1:A2", "to": "F1"}), None);
    assert_eq!(value(&room, 1, "F2"), Value::Number(2.0));
    assert_eq!(value(&room, 1, "A1"), Value::Empty);
    let sum = room.wb(1).sheet(0).unwrap().cell(a1("B1")).and_then(|c| c.formula.clone()).unwrap();
    assert_eq!(value(&room, 1, "B1"), Value::Number(33.0), "=SUM(A1:A8) lost A1:A2 to F1:F2: {}", sum.text);
}

#[test]
fn inserting_and_deleting_cells_with_a_shift_is_shared() {
    let mut room = Room::new(2);
    shared(&mut room, "home.insertCells", json!({"range": "A2:A3", "shift": "down"}), None);
    assert_eq!(value(&room, 1, "A4"), Value::Number(2.0));
    assert_eq!(value(&room, 1, "C2"), Value::Text("xx 1".into()), "other columns stay");
    shared(&mut room, "home.deleteCells", json!({"range": "A2:A3", "shift": "up"}), None);
    assert_eq!(value(&room, 1, "A2"), Value::Number(2.0));
    shared(&mut room, "home.insertCells", json!({"range": "A1", "shift": "right"}), None);
    assert_eq!(value(&room, 1, "B1"), Value::Number(1.0));
    shared(&mut room, "home.deleteCells", json!({"range": "A1", "shift": "left"}), None);
    assert_eq!(value(&room, 1, "A1"), Value::Number(1.0));
    // References follow the cells they name.
    assert_eq!(value(&room, 1, "B1"), Value::Number(36.0));
}

/// Shift a whole row or column: the structure lock, like Insert Rows.
fn ordered(room: &mut Room, id: &str, params: Json) {
    room.run(1, "cell.set", json!({"cell": "J20", "input": "bob was here"})).unwrap();
    let before = room.finger(0);
    assert_eq!(room.run(0, id, params), Ok(Ran::Queued), "{id} waits for the lock");
    assert_eq!(room.finger(0), before, "{id}: nothing runs before the lock is granted");
    room.settle();
    assert_converged(room, id);
    assert!(room.notices_of(0).iter().all(|n| n != NOT_YET_TEXT), "{id} was refused: {:?}", room.notices_of(0));
    assert_ne!(room.finger(0), before, "{id} changed the workbook");
}

#[test]
fn whole_row_and_column_shifts_go_through_the_lock() {
    let mut room = Room::new(2);
    ordered(&mut room, "home.insertCells", json!({"range": "A3:B4", "shift": "row"}));
    assert_eq!(value(&room, 1, "A5"), Value::Number(3.0), "two whole rows went in");
    assert_eq!(value(&room, 1, "C5"), Value::Text("xx 2".into()));
    ordered(&mut room, "home.deleteCells", json!({"range": "A3:A4", "shift": "entireRow"}));
    assert_eq!(value(&room, 1, "A3"), Value::Number(3.0));
    ordered(&mut room, "home.insertCells", json!({"range": "B1", "shift": "column"}));
    assert_eq!(value(&room, 1, "D1"), Value::Text("xx 0".into()));
    ordered(&mut room, "home.deleteCells", json!({"range": "B1", "shift": "column"}));
    assert_eq!(value(&room, 1, "C1"), Value::Text("xx 0".into()));
    // Undo of a routed edit goes through the lock as well.
    room.run(0, "edit.undo", json!({})).unwrap();
    room.settle();
    assert_converged(&room, "undo");
    assert_eq!(value(&room, 1, "D1"), Value::Text("xx 0".into()));
}

#[test]
fn insert_copied_cells_is_shared() {
    let mut room = Room::new(2);
    room.run(0, "edit.copy", json!({"range": "A1:A2"})).unwrap();
    shared(&mut room, "home.insertCopiedCells", json!({"at": "C3", "shift": "down"}), None);
    assert_eq!(value(&room, 1, "C3"), Value::Number(1.0));
    assert_eq!(value(&room, 1, "C5"), Value::Text("xx 2".into()), "the column moved down");
    // Whole rows: inserted rows, through the lock.
    room.run(0, "edit.copy", json!({"range": "2:3"})).unwrap();
    ordered(&mut room, "home.insertCopiedCells", json!({"at": "A6"}));
    assert_eq!(value(&room, 1, "A6"), Value::Number(2.0));
    assert_eq!(value(&room, 1, "A8"), Value::Number(6.0), "the rows below moved down");
}

#[test]
fn a_linked_slider_is_shared_through_its_cell() {
    let bytes = base_with(&[("insert.slider", json!({"at": "E2", "link": "$E$1", "min": 0, "max": 100}))]);
    let mut room = Room::with(2, bytes, None);
    let id = room.wb(0).sheet(0).unwrap().controls[0].id;
    shared(&mut room, "control.setValue", json!({"id": id, "value": 40}), None);
    assert_eq!(value(&room, 1, "E1"), Value::Number(40.0));
    assert_eq!(room.wb(1).sheet(0).unwrap().controls[0].value, 40, "the other window's slider follows its cell");
}

#[test]
fn opening_an_internal_link_is_local() {
    let bytes = base_with(&[("insert.link", json!({"cell": "E1", "target": "Sheet1!C5", "text": "go"}))]);
    let mut room = Room::with(2, bytes, None);
    let seq = room.relay.seq();
    assert!(matches!(room.run(0, "link.open", json!({"cell": "E1"})), Ok(Ran::Done(_))));
    room.settle();
    assert_eq!(room.relay.seq(), seq, "nothing was sent");
    assert_eq!(room.peers[0].session.active().unwrap().selection.active, a1("C5"));
}

#[test]
fn a_formula_with_the_base_text_names_the_cells_it_shows() {
    // After a row went in above row 8, `=SUM(A1:A8)` no longer names the base file's A1:A8. Typed
    // (or left so by a shift of cells) it must be written, not taken for the base file's formula.
    for (id, params) in [("cell.set", json!({"cell": "B1", "input": "=SUM(A1:A8)"})), ("home.deleteCells", json!({"range": "A6", "shift": "up"}))] {
        let mut room = Room::new(2);
        room.run(1, "home.insertRows", json!({"rows": "2:2"})).unwrap();
        room.settle();
        room.run(0, id, params).unwrap();
        room.settle();
        assert_converged(&room, id);
        let f = room.wb(1).sheet(0).unwrap().cell(a1("B1")).and_then(|c| c.formula.clone()).unwrap();
        assert_eq!(f.text, "SUM(A1:A8)", "{id}");
        // Another row going in keeps the range on the same cells everywhere.
        room.run(1, "home.insertRows", json!({"rows": "2:2"})).unwrap();
        room.settle();
        assert_converged(&room, id);
    }
}

#[test]
fn a_cell_shift_racing_a_row_insert_converges() {
    for row in 1..=9 {
        for (id, params) in [
            ("home.deleteCells", json!({"range": "A6", "shift": "up"})),
            ("home.insertCells", json!({"range": "A3", "shift": "down"})),
            ("data.removeDuplicates", json!({"range": "A1:A8", "header": false})),
            ("data.sortDescending", json!({"range": "A1:C8", "column": "A"})),
            ("range.move", json!({"range": "A2", "to": "E5"})),
        ] {
            let mut room = Room::new(2);
            room.run(1, "home.insertRows", json!({"rows": "2:2"})).unwrap();
            room.settle();
            room.run(1, "home.insertRows", json!({"rows": format!("{row}:{row}")})).unwrap();
            room.run(0, id, params).unwrap();
            room.settle();
            assert_converged(&room, &format!("{id} against a row inserted at {row}"));
        }
    }
}

/// A random mix of the G0 commands with the ones that were free before, from two to four peers.
fn mix(rng: &mut Rng) -> (&'static str, Json) {
    let cell = |rng: &mut Rng| format!("{}{}", ['A', 'B', 'C', 'D', 'E'][rng.below(5)], 1 + rng.below(8));
    match rng.below(10) {
        0 => ("cell.set", json!({"cell": cell(rng), "input": format!("{}", rng.below(100))})),
        1 => ("data.sortAscending", json!({"range": "A1:C8", "column": "A"})),
        2 => ("data.sortDescending", json!({"range": "A1:C8", "column": "C"})),
        3 => ("home.insertCells", json!({"range": cell(rng), "shift": if rng.chance(50) { "down" } else { "right" }})),
        4 => ("home.deleteCells", json!({"range": cell(rng), "shift": if rng.chance(50) { "up" } else { "left" }})),
        5 => ("range.move", json!({"range": cell(rng), "to": cell(rng), "overwrite": true})),
        6 => ("data.removeDuplicates", json!({"range": "A1:A8", "header": false})),
        7 => ("home.bold", json!({"range": cell(rng)})),
        8 => ("insert.checkbox", json!({"range": cell(rng)})),
        _ => ("home.insertRows", json!({"rows": format!("{0}:{0}", 1 + rng.below(8))})),
    }
}

#[test]
fn g0_commands_mixed_converge() {
    for seed in seeds_or(12) {
        for peers in [2, 4] {
            let mut rng = Rng(seed ^ ((peers as u64) << 40));
            let mut room = Room::new(peers);
            for _ in 0..30 {
                let who = rng.below(peers);
                let (id, p) = mix(&mut rng);
                match room.run(who, id, p) {
                    Ok(_) => {}
                    Err(e) => assert_ne!(e, NOT_YET_TEXT, "seed {seed}: {id} is shared"),
                }
                for i in 0..peers {
                    if rng.chance(50) {
                        room.pump(i);
                    }
                }
            }
            room.settle();
            // Peers, base plus state and the saved file agree.
            assert_converged(&room, &format!("seed {seed}, {peers} peers"));
        }
    }
}

/// Whether peer `i` was told that `by` changed what it typed: the per-cell "also changed" notice
/// or the range notice.
fn told_by(room: &Room, i: usize, by: &str) -> bool {
    room.notices_of(i).iter().any(|n| n.starts_with(by) && (n.contains("also changed") || n.contains("while you were editing")))
}

/// Whether some cell of the first sheet shows `text`.
fn shows(room: &Room, i: usize, text: &str) -> bool {
    room.wb(i).sheet(0).unwrap().cells.iter().any(|(_, c)| c.value == Value::Text(text.into()))
}

/// How `rewriter` running a range rewrite and `typist` typing into `cell` are ordered.
#[derive(Clone, Copy, Debug)]
enum Order {
    /// Neither saw the other: the typist typed first.
    TypedFirst,
    /// Neither saw the other: the rewrite ran first.
    RewriteFirst,
    /// The rewriting peer saw the typed value.
    TypedSeen,
    /// The typist saw the rewrite.
    RewriteSeen,
}

const ORDERS: [Order; 4] = [Order::TypedFirst, Order::RewriteFirst, Order::TypedSeen, Order::RewriteSeen];

/// Runs a rewrite against a value typed inside its range, in every order and with each peer in
/// each role (yrs picks the winner of a concurrent write by client, so both outcomes come up).
/// The typed value survives somewhere, or its author is told who replaced it. When neither saw
/// the other, both are told of the range; when one saw the other, nobody is.
fn race_typed(base: &[u8], id: &str, params: &Json, cell: &str) {
    race_typed_from(base, id, params, None, cell);
}

/// [`race_typed`] with the rewriting peer's selection on `select` before it runs, as the UI
/// leaves it (its parameters name no `range`).
fn race_typed_from(base: &[u8], id: &str, params: &Json, select: Option<&str>, cell: &str) {
    race_typed_after(base, &[], id, params, select, cell);
}

/// [`race_typed_from`] with `before` run by the rewriting peer first (a copy for Insert Copied
/// Cells).
fn race_typed_after(base: &[u8], before: &[(&str, Json)], id: &str, params: &Json, select: Option<&str>, cell: &str) {
    for (rewriter, typist) in [(0, 1), (1, 0)] {
        for order in ORDERS {
            let mut room = Room::with(2, base.to_vec(), None);
            let what = format!("{id} by peer {rewriter}, {cell} typed by peer {typist}, {order:?}");
            let text = format!("typed by {typist}");
            let typed = json!({"cell": cell, "input": text});
            for (b, p) in before {
                room.run(rewriter, b, p.clone()).unwrap();
            }
            if let Some(at) = select {
                room.select(rewriter, at);
            }
            match order {
                Order::TypedFirst => {
                    room.run(typist, "cell.set", typed).unwrap();
                    room.run(rewriter, id, params.clone()).unwrap();
                }
                Order::RewriteFirst => {
                    room.run(rewriter, id, params.clone()).unwrap();
                    room.run(typist, "cell.set", typed).unwrap();
                }
                Order::TypedSeen => {
                    room.run(typist, "cell.set", typed).unwrap();
                    room.settle();
                    room.run(rewriter, id, params.clone()).unwrap();
                }
                Order::RewriteSeen => {
                    room.run(rewriter, id, params.clone()).unwrap();
                    room.settle();
                    room.run(typist, "cell.set", typed).unwrap();
                }
            }
            room.settle();
            assert_converged(&room, &what);
            let (who, other) = (crate::support::NAMES[rewriter], crate::support::NAMES[typist]);
            // Once the rewriting peer saw the value, replacing it is an ordinary later edit by
            // someone who had it on screen (Text to Columns writes over its output, as a paste does).
            let seen_first = matches!(order, Order::TypedSeen);
            assert!(
                seen_first || shows(&room, typist, &text) || told_by(&room, typist, who),
                "{what}: the typed value vanished untold: {:?}",
                room.notices_of(typist)
            );
            let range_told = |i: usize| room.notices_of(i).iter().any(|n| n.contains("while you were editing") || n.contains("was editing"));
            match order {
                Order::TypedFirst | Order::RewriteFirst => {
                    assert!(
                        room.notices_of(typist).iter().any(|n| n.starts_with(who) && n.contains("while you were editing it; check your changes.")),
                        "{what}: the typist is told of the range: {:?}",
                        room.notices_of(typist)
                    );
                    assert!(
                        room.notices_of(rewriter)
                            .iter()
                            .any(|n| n.starts_with(other) && n.contains("was editing") && n.contains("check your changes.")),
                        "{what}: the rewriting peer is told: {:?}",
                        room.notices_of(rewriter)
                    );
                }
                Order::TypedSeen | Order::RewriteSeen => {
                    assert!(!range_told(0) && !range_told(1), "{what}: no clash, no notice: {:?} {:?}", room.notices_of(0), room.notices_of(1));
                }
            }
        }
    }
}

#[test]
fn delete_cells_racing_a_value_typed_in_the_cleared_cell_never_loses_it_silently() {
    // A6 goes, A7:A8 move up: A8 is cleared.
    race_typed(&base_bytes(false), "home.deleteCells", &json!({"range": "A6", "shift": "up"}), "A8");
    race_typed(&base_bytes(false), "home.deleteCells", &json!({"range": "A6", "shift": "up"}), "A7");
    race_typed(&base_bytes(false), "home.deleteCells", &json!({"range": "A2", "shift": "left"}), "C2");
}

#[test]
fn insert_cells_racing_a_value_typed_in_its_range_never_loses_it_silently() {
    race_typed(&base_bytes(false), "home.insertCells", &json!({"range": "A3", "shift": "down"}), "A5");
    race_typed(&base_bytes(false), "home.insertCells", &json!({"range": "A3", "shift": "right"}), "B3");
}

#[test]
fn a_sort_racing_a_value_typed_in_its_range_never_loses_it_silently() {
    race_typed(&base_bytes(false), "data.sortDescending", &json!({"range": "A1:C8", "column": "A"}), "C5");
}

#[test]
fn remove_duplicates_racing_a_value_typed_in_its_range_never_loses_it_silently() {
    let bytes = base_with(&[("range.setValues", json!({"range": "A1:A4", "values": [[1], [1], [2], [2]]}))]);
    // Two rows go: A7:A8 are cleared.
    race_typed(&bytes, "data.removeDuplicates", &json!({"range": "A1:A8", "header": false}), "A8");
    race_typed(&bytes, "data.removeDuplicates", &json!({"range": "A1:A8", "header": false}), "A3");
}

#[test]
fn text_to_columns_racing_a_value_typed_in_its_output_never_loses_it_silently() {
    let bytes = base_with(&[("cell.set", json!({"cell": "E1", "input": "a,b,c"}))]);
    race_typed(&bytes, "data.textToColumns", &json!({"range": "E1", "delimiters": [","]}), "F1");
}

#[test]
fn a_move_racing_a_value_typed_at_its_target_never_loses_it_silently() {
    race_typed(&base_bytes(false), "range.move", &json!({"range": "A1:A2", "to": "F1", "overwrite": true}), "F2");
}

#[test]
fn a_formula_typed_while_the_cells_it_names_shift_is_flagged() {
    for (rewriter, typist) in [(0, 1), (1, 0)] {
        for order in ORDERS {
            let mut room = Room::new(2);
            let what = format!("peer {rewriter} shifts, peer {typist} types a formula, {order:?}");
            let formula = json!({"cell": "E1", "input": "=A5*2"});
            let shift = json!({"range": "A3", "shift": "down"});
            match order {
                Order::TypedFirst => {
                    room.run(typist, "cell.set", formula).unwrap();
                    room.run(rewriter, "home.insertCells", shift).unwrap();
                }
                Order::RewriteFirst => {
                    room.run(rewriter, "home.insertCells", shift).unwrap();
                    room.run(typist, "cell.set", formula).unwrap();
                }
                Order::TypedSeen => {
                    room.run(typist, "cell.set", formula).unwrap();
                    room.settle();
                    room.run(rewriter, "home.insertCells", shift).unwrap();
                }
                Order::RewriteSeen => {
                    room.run(rewriter, "home.insertCells", shift).unwrap();
                    room.settle();
                    room.run(typist, "cell.set", formula).unwrap();
                }
            }
            room.settle();
            assert_converged(&room, &what);
            let (who, other) = (crate::support::NAMES[rewriter], crate::support::NAMES[typist]);
            let e1 = (0usize, a1("E1"));
            let flagged = |room: &Room, i: usize| room.peers[i].live.marked_cells().contains(&e1);
            match order {
                Order::TypedFirst | Order::RewriteFirst => {
                    assert!(
                        room.notices_of(typist)
                            .iter()
                            .any(|n| n.starts_with(who) && n.contains("shifted cells in") && n.contains("(E1); check the formula.")),
                        "{what}: {:?}",
                        room.notices_of(typist)
                    );
                    assert!(
                        room.notices_of(rewriter)
                            .iter()
                            .any(|n| n.starts_with(other) && n.contains("wrote a formula that refers to") && n.contains("(E1)")),
                        "{what}: {:?}",
                        room.notices_of(rewriter)
                    );
                    assert!(flagged(&room, typist) && flagged(&room, rewriter), "{what}: E1 is marked on both");
                    // Writing the formula again (checked) takes the mark away.
                    room.run(typist, "cell.set", json!({"cell": "E1", "input": "=A6*2"})).unwrap();
                    room.settle();
                    assert!(!flagged(&room, typist) && !flagged(&room, rewriter), "{what}: the mark goes on both once the formula is written again");
                }
                Order::TypedSeen | Order::RewriteSeen => {
                    assert!(!flagged(&room, 0) && !flagged(&room, 1), "{what}: nothing raced, nothing marked");
                    assert!(room.notices_of(0).iter().chain(room.notices_of(1)).all(|n| !n.contains("formula")), "{what}");
                }
            }
        }
    }
}

#[test]
fn a_free_run_that_inserts_rows_is_refused_and_put_back() {
    let mut room = Room::new(2);
    let (before, seq) = (room.finger(0), room.relay.seq());
    let p = &mut room.peers[0];
    // Insert Rows is ordered; run as if it were free, its own report must be refused.
    let _ = p.live.run_free_for_test(&mut p.session, "home.insertRows", json!({"rows": "2:2"}));
    room.settle();
    assert_eq!(room.finger(0), before, "the rows were taken back");
    assert!(room.notices_of(0).iter().any(|n| n == NOT_YET_TEXT), "{:?}", room.notices_of(0));
    assert_eq!(room.relay.seq(), seq, "nothing was sent");
    assert_converged(&room, "after the refusal");
    // A free command is not caught by it.
    let told = room.notices_of(0).len();
    room.run(0, "data.sortDescending", json!({"range": "A1:A8", "column": "A"})).unwrap();
    room.settle();
    assert_eq!(room.notices_of(0).len(), told, "{:?}", room.notices_of(0));
    assert_eq!(value(&room, 1, "A1"), Value::Number(8.0));
    assert_converged(&room, "a free command after it");
}

#[test]
fn insert_copied_cells_runs_only_on_the_copy_it_waited_with() {
    let mut room = Room::new(2);
    room.run(0, "edit.copy", json!({"range": "2:3"})).unwrap();
    let before = room.finger(0);
    assert_eq!(room.run(0, "home.insertCopiedCells", json!({"at": "A6"})), Ok(Ran::Queued));
    // Something else is copied before the lock is granted.
    room.run(0, "edit.copy", json!({"range": "C1:C2"})).unwrap();
    room.settle();
    assert_eq!(room.finger(0), before, "nothing was inserted");
    assert!(room.notices_of(0).iter().any(|n| n == gridcraft_live::ordered::CLIPBOARD_CHANGED_TEXT), "{:?}", room.notices_of(0));
    assert_converged(&room, "after the refusal");
}

#[test]
fn insert_copied_cells_of_too_many_or_cut_lines_is_refused_before_it_waits() {
    let mut room = Room::new(2);
    let locks = *room.peers[0].locks.borrow();
    room.run(0, "edit.copy", json!({"range": format!("1:{}", gridcraft_live::LINES_MAX + 1)})).unwrap();
    assert_eq!(room.run(0, "home.insertCopiedCells", json!({"at": "A6"})), Err(gridcraft_live::TOO_MANY_TEXT.to_owned()));
    room.run(0, "edit.cut", json!({"range": "2:3"})).unwrap();
    assert_eq!(room.run(0, "home.insertCopiedCells", json!({"at": "A6"})), Err(gridcraft_live::ordered::CUT_LINES_TEXT.to_owned()));
    room.settle();
    assert_eq!(*room.peers[0].locks.borrow(), locks, "the lock was never asked for");
    assert_converged(&room, "after the refusals");
}

#[test]
fn a_command_writing_more_cells_than_the_cap_is_refused() {
    let mut room = Room::new(2);
    let (before, seq) = (room.finger(0), room.relay.seq());
    room.peers[0].live.set_cells_max(10);
    // 24 cells change.
    let _ = room.run(0, "data.sortDescending", json!({"range": "A1:C8", "column": "A"}));
    room.settle();
    assert_eq!(room.finger(0), before, "the sort was put back");
    assert!(room.notices_of(0).iter().any(|n| n == gridcraft_live::TOO_MANY_CELLS_TEXT), "{:?}", room.notices_of(0));
    assert_eq!(room.relay.seq(), seq, "nothing was sent");
    assert!(gridcraft_live::TOO_MANY_CELLS_TEXT.contains("1,000,000") && gridcraft_live::CELLS_MAX == 1_000_000);
}

/// A sort of 50,000 rows (by two columns: 100,000 cells) is shared and saves.
#[test]
fn a_sort_of_fifty_thousand_rows_is_shared() {
    const ROWS: u32 = 50_000;
    let mut wb = gridcraft_model::Workbook::new();
    if let Some(s) = wb.sheet_mut(0) {
        for r in 0..ROWS {
            s.set_cell(gridcraft_core::CellRef::new(r, 0), gridcraft_model::Cell::value(Value::Number(f64::from(r))));
            s.set_cell(gridcraft_core::CellRef::new(r, 1), gridcraft_model::Cell::value(Value::Text(format!("row {r}").into())));
        }
    }
    let bytes = io::save_bytes(&wb, FILE).unwrap();
    let mut room = Room::with(2, bytes, None);
    room.run(0, "data.sortDescending", json!({"range": format!("A1:B{ROWS}"), "column": "A"})).unwrap();
    room.settle();
    assert!(room.notices_of(0).iter().all(|n| n != gridcraft_live::TOO_MANY_CELLS_TEXT && n != NOT_YET_TEXT), "{:?}", room.notices_of(0));
    assert_eq!(value(&room, 1, "A1"), Value::Number(f64::from(ROWS - 1)));
    assert_eq!(value(&room, 1, "B1"), Value::Text(format!("row {}", ROWS - 1).into()));
    assert_converged(&room, "a 50,000-row sort");
}

/// Peer `i`'s notices that start with `who` and contain `what`.
fn count(room: &Room, i: usize, who: &str, what: &str) -> usize {
    room.notices_of(i).iter().filter(|n| n.starts_with(who) && n.contains(what)).count()
}

/// A plain clear (not a range rewrite) racing a value typed into the same cell: whichever wins,
/// the other person gets the per-cell "also changed" notice. This is the cleared-content path
/// alone: no range note is written for a clear.
#[test]
fn a_clear_racing_a_typed_value_tells_whoever_lost() {
    for (clearer, typist) in [(0, 1), (1, 0)] {
        for clear_first in [true, false] {
            let mut room = Room::new(2);
            let what = format!("peer {clearer} clears B2, peer {typist} types there, clear first {clear_first}");
            let typed = json!({"cell": "B2", "input": "typed"});
            let clear = json!({"range": "B2"});
            if clear_first {
                room.run(clearer, "edit.clearContents", clear).unwrap();
                room.run(typist, "cell.set", typed).unwrap();
            } else {
                room.run(typist, "cell.set", typed).unwrap();
                room.run(clearer, "edit.clearContents", clear).unwrap();
            }
            room.settle();
            assert_converged(&room, &what);
            let (c, t) = (crate::support::NAMES[clearer], crate::support::NAMES[typist]);
            let kept = value(&room, 0, "B2") == Value::Text("typed".into());
            if kept {
                assert_eq!(count(&room, clearer, t, "also changed B2"), 1, "{what}: the clearer is told: {:?}", room.notices_of(clearer));
                assert_eq!(count(&room, typist, c, "also changed"), 0, "{what}: {:?}", room.notices_of(typist));
            } else {
                assert_eq!(value(&room, 0, "B2"), Value::Empty, "{what}");
                assert_eq!(count(&room, typist, c, "also changed B2"), 1, "{what}: the typist is told: {:?}", room.notices_of(typist));
                assert_eq!(count(&room, clearer, t, "also changed"), 0, "{what}: {:?}", room.notices_of(clearer));
            }
            assert!(room.notices_of(0).iter().chain(room.notices_of(1)).all(|n| !n.contains("while you")), "{what}: no range notice");
        }
    }
}

#[test]
fn two_rewrites_before_the_other_peer_catches_up_are_both_checked() {
    let bytes = base_with(&[("cell.set", json!({"cell": "E1", "input": "a,b"}))]);
    let mut room = Room::with(2, bytes, None);
    room.run(1, "cell.set", json!({"cell": "C5", "input": "bob"})).unwrap();
    room.run(0, "data.sortDescending", json!({"range": "A1:C8", "column": "A"})).unwrap();
    room.run(0, "data.textToColumns", json!({"range": "E1", "delimiters": [","]})).unwrap();
    room.settle();
    assert_converged(&room, "two rewrites");
    assert_eq!(count(&room, 1, "Alice", "sorted A1:C8 while you were editing it"), 1, "{:?}", room.notices_of(1));
    assert_eq!(count(&room, 0, "Bob", "was editing A1:C8 while you sorted it"), 1, "{:?}", room.notices_of(0));
    assert_eq!(count(&room, 1, "Alice", "split text"), 0, "{:?}", room.notices_of(1));
}

#[test]
fn one_flush_with_two_rewrites_leaves_two_notes() {
    let bytes = base_with(&[("cell.set", json!({"cell": "E1", "input": "a,b"}))]);
    let mut room = Room::with(2, bytes, None);
    room.run(1, "cell.set", json!({"cell": "C5", "input": "bob"})).unwrap();
    room.run(1, "cell.set", json!({"cell": "F1", "input": "bob too"})).unwrap();
    // Run on the engine directly: both reports go out in one flush at the next pump.
    let p = &mut room.peers[0];
    p.session.execute("data.sortDescending", json!({"range": "A1:C8", "column": "A"})).unwrap();
    p.session.execute("data.textToColumns", json!({"range": "E1", "delimiters": [","]})).unwrap();
    room.settle();
    assert_converged(&room, "one flush");
    assert_eq!(count(&room, 1, "Alice", "sorted A1:C8 while you were editing it"), 1, "{:?}", room.notices_of(1));
    assert_eq!(count(&room, 1, "Alice", "split text to columns in E1:F1 while you were editing it"), 1, "{:?}", room.notices_of(1));
    assert_eq!(count(&room, 0, "Bob", "was editing"), 2, "{:?}", room.notices_of(0));
}

#[test]
fn three_peers_each_answer_and_each_rewriter_is_told() {
    // Two typists in one sort's range.
    let mut room = Room::new(3);
    room.run(1, "cell.set", json!({"cell": "C5", "input": "bob"})).unwrap();
    room.run(2, "cell.set", json!({"cell": "C6", "input": "carol"})).unwrap();
    room.run(0, "data.sortDescending", json!({"range": "A1:C8", "column": "A"})).unwrap();
    room.settle();
    assert_converged(&room, "two typists");
    assert_eq!(count(&room, 0, "Bob", "was editing A1:C8"), 1, "{:?}", room.notices_of(0));
    assert_eq!(count(&room, 0, "Carol", "was editing A1:C8"), 1, "{:?}", room.notices_of(0));
    // One typist in two rewriters' ranges: one check, two answers.
    let bytes = base_with(&[("cell.set", json!({"cell": "E1", "input": "a,b"}))]);
    let mut room = Room::with(3, bytes, None);
    room.run(1, "cell.set", json!({"cell": "C5", "input": "bob"})).unwrap();
    room.run(1, "cell.set", json!({"cell": "F1", "input": "bob too"})).unwrap();
    room.run(0, "data.sortDescending", json!({"range": "A1:C8", "column": "A"})).unwrap();
    room.run(2, "data.textToColumns", json!({"range": "E1", "delimiters": [","]})).unwrap();
    room.settle();
    assert_converged(&room, "two rewriters");
    assert_eq!(count(&room, 0, "Bob", "was editing A1:C8"), 1, "{:?}", room.notices_of(0));
    assert_eq!(count(&room, 2, "Bob", "was editing E1:F1"), 1, "{:?}", room.notices_of(2));
}

#[test]
fn a_rewriter_who_reopens_the_file_is_still_checked() {
    let mut room = Room::new(2);
    room.run(1, "cell.set", json!({"cell": "C5", "input": "bob"})).unwrap();
    room.run(0, "data.sortDescending", json!({"range": "A1:C8", "column": "A"})).unwrap();
    room.settle();
    assert_eq!(count(&room, 1, "Alice", "sorted A1:C8"), 1, "{:?}", room.notices_of(1));
    // Alice opens the file again: a new window, the same user.
    let alice = room.join("Alice", Access::Edit, None);
    room.settle();
    room.run(1, "cell.set", json!({"cell": "C4", "input": "bob again"})).unwrap();
    room.run(alice, "data.sortAscending", json!({"range": "A1:C8", "column": "A"})).unwrap();
    room.settle();
    assert_converged(&room, "after the rejoin");
    assert_eq!(count(&room, 1, "Alice", "sorted A1:C8"), 2, "the second note is not taken as seen: {:?}", room.notices_of(1));
    assert_eq!(count(&room, alice, "Bob", "was editing A1:C8"), 1, "{:?}", room.notices_of(alice));
}

#[test]
fn an_edit_outside_the_shifted_cells_is_not_a_clash() {
    for (rewriter, typist) in [(0, 1), (1, 0)] {
        let mut room = Room::new(2);
        // B1 is =SUM(A1:A8): the shift rewrites it, but B5 and D1 are not in what moved (A3:A9).
        room.run(typist, "cell.set", json!({"cell": "B5", "input": "elsewhere"})).unwrap();
        room.run(typist, "cell.set", json!({"cell": "D1", "input": "=B5"})).unwrap();
        room.run(rewriter, "home.insertCells", json!({"range": "A3", "shift": "down"})).unwrap();
        room.settle();
        assert_converged(&room, "shift");
        for i in 0..2 {
            assert!(room.notices_of(i).iter().all(|n| !n.contains("while you")), "peer {i}: {:?}", room.notices_of(i));
            assert!(room.peers[i].live.marked_cells().is_empty(), "peer {i}");
        }
    }
}

#[test]
fn a_sort_does_not_flag_formulas_that_name_its_range() {
    let mut room = Room::new(2);
    room.run(1, "cell.set", json!({"cell": "E1", "input": "=A5*2"})).unwrap();
    room.run(0, "data.sortDescending", json!({"range": "A1:C8", "column": "A"})).unwrap();
    room.settle();
    assert_converged(&room, "sort");
    for i in 0..2 {
        assert!(room.notices_of(i).iter().all(|n| !n.contains("formula")), "peer {i}: {:?}", room.notices_of(i));
        assert!(room.peers[i].live.marked_cells().is_empty(), "peer {i}");
    }
}

#[test]
fn whole_row_insert_copied_cells_runs_from_its_copy_after_waiting_for_the_lock() {
    let mut room = Room::new(2);
    // Bob takes the lock first; his row insert ends Alice's copy mode while she waits.
    assert_eq!(room.run(1, "home.insertRows", json!({"rows": "10:10"})), Ok(Ran::Queued));
    room.run(0, "edit.copy", json!({"range": "2:3"})).unwrap();
    assert_eq!(room.run(0, "home.insertCopiedCells", json!({"at": "A6"})), Ok(Ran::Queued));
    room.settle();
    assert_converged(&room, "insert copied rows after a wait");
    assert!(room.notices_of(0).iter().all(|n| n != gridcraft_live::ordered::CLIPBOARD_CHANGED_TEXT), "{:?}", room.notices_of(0));
    assert_eq!(value(&room, 1, "A6"), Value::Number(2.0));
    assert_eq!(value(&room, 1, "A7"), Value::Number(3.0));
    assert_eq!(value(&room, 1, "A8"), Value::Number(6.0), "the rows below moved down");
}

/// The base with a column of formulas next to the data (D1:D8 `=A1*10`...), so the current
/// region is A1:D8 and a sort or shift moves formula cells.
fn base_with_formula_column() -> Vec<u8> {
    let setup: Vec<(&str, Json)> = (1..=8).map(|r| ("cell.set", json!({"cell": format!("D{r}"), "input": format!("=A{r}*10")}))).collect();
    base_with(&setup)
}

#[test]
fn a_sort_from_the_ribbon_names_the_current_region_with_its_formula_column() {
    // The ribbon sends `{}`, the column menu `{"column": …}`: the engine sorts the current
    // region around the active cell. D5 holds a formula the sort moves.
    let base = base_with_formula_column();
    race_typed_from(&base, "data.sortDescending", &json!({}), Some("A1"), "D5");
    race_typed_from(&base, "data.sortDescending", &json!({"column": "C"}), Some("B3"), "D5");
}

#[test]
fn remove_duplicates_from_the_ribbon_names_the_current_region() {
    // Rows 2 and 3 are the same (A, B, C and the formula in D): Remove Duplicates drops row 3 and
    // moves the rows below up, D6 among them.
    let mut setup = vec![
        ("cell.set", json!({"cell": "A3", "input": "2"})),
        ("cell.set", json!({"cell": "B3", "input": "42"})),
        ("cell.set", json!({"cell": "C3", "input": "xx 1"})),
    ];
    setup.extend((1..=8).map(|r| ("cell.set", json!({"cell": format!("D{r}"), "input": format!("=A{r}*10")}))));
    race_typed_from(&base_with(&setup), "data.removeDuplicates", &json!({}), Some("A2"), "D6");
}

#[test]
fn insert_and_delete_cells_from_the_dialog_name_the_selection() {
    // The dialogs send only `shift`: the selection is the range.
    let base = base_with_formula_column();
    race_typed_from(&base, "home.insertCells", &json!({"shift": "down"}), Some("D3"), "D6");
    race_typed_from(&base, "home.deleteCells", &json!({"shift": "up"}), Some("D2:D3"), "D7");
    race_typed_from(&base_bytes(false), "home.deleteCells", &json!({"shift": "left"}), Some("A2"), "C2");
}

#[test]
fn text_to_columns_from_the_dialog_names_the_source_and_the_destination() {
    // As the dialog sends it: the selection is the source, the output goes to `destination`.
    let params = json!({"tab": false, "semicolon": false, "comma": false, "space": true, "treatConsecutive": false, "other": "", "destination": "E1", "delimiters": [" "]});
    race_typed_from(&base_bytes(false), "data.textToColumns", &params, Some("C1:C8"), "C5");
    race_typed_from(&base_bytes(false), "data.textToColumns", &params, Some("C1:C8"), "F4");
}

#[test]
fn a_shift_of_a_formula_column_from_the_dialog_checks_formulas_naming_it() {
    // Bob writes a formula naming D5 while Alice shifts D3:D8 down from the dialog.
    let base = base_with_formula_column();
    let mut room = Room::with(2, base, None);
    room.select(0, "D3");
    room.run(1, "cell.set", json!({"cell": "F1", "input": "=D5+1"})).unwrap();
    room.run(0, "home.insertCells", json!({"shift": "down"})).unwrap();
    room.settle();
    assert_converged(&room, "shift of a formula column");
    assert!(room.notices_of(1).iter().any(|n| n.contains("while you wrote a formula that refers to it (F1)")), "{:?}", room.notices_of(1));
    assert!(room.notices_of(0).iter().any(|n| n.contains("wrote a formula that refers to")), "{:?}", room.notices_of(0));
}

#[test]
fn a_value_typed_in_an_undo_group_over_an_unapplied_change_tells_its_author() {
    // Bob's C5 reaches Alice while her undo group is open, so her engine has not applied it; her
    // value for C5, typed in the group, had not seen his.
    let mut room = Room::new(2);
    let token = room.peers[0].session.group_begin("macro").unwrap();
    room.run(1, "cell.set", json!({"cell": "C5", "input": "from bob"})).unwrap();
    room.settle();
    room.run(0, "cell.set", json!({"cell": "C5", "input": "from alice"})).unwrap();
    room.peers[0].session.group_end(token).unwrap();
    room.settle();
    assert_converged(&room, "typed in an undo group");
    assert_eq!(value(&room, 1, "C5"), Value::Text("from alice".into()), "written after Bob's, so it wins");
    assert!(room.notices_of(1).iter().any(|n| n.starts_with("Alice") && n.contains("also changed C5")), "{:?}", room.notices_of(1));
}

#[test]
fn a_sort_in_an_undo_group_over_an_unapplied_change_tells_both() {
    // The sort ran on what Alice's engine showed, without Bob's C5: its note must not count C5
    // as seen.
    let mut room = Room::new(2);
    let token = room.peers[0].session.group_begin("macro").unwrap();
    room.run(1, "cell.set", json!({"cell": "C5", "input": "from bob"})).unwrap();
    room.settle();
    room.select(0, "A1");
    room.run(0, "data.sortDescending", json!({})).unwrap();
    room.peers[0].session.group_end(token).unwrap();
    room.settle();
    assert_converged(&room, "sort in an undo group");
    assert!(room.notices_of(1).iter().any(|n| n.starts_with("Alice") && n.contains("while you were editing it")), "{:?}", room.notices_of(1));
    assert!(room.notices_of(0).iter().any(|n| n.starts_with("Bob") && n.contains("was editing")), "{:?}", room.notices_of(0));
}

#[test]
fn notes_of_every_window_are_pruned_past_the_room_limit() {
    let mut room = Room::new(5);
    for round in 0..28 {
        for i in 0..5 {
            // A new largest value at the top: the sort moves it down, so every sort writes.
            room.run(i, "cell.set", json!({"cell": "A1", "input": (100 + round * 5 + i).to_string()})).unwrap();
            room.run(i, "data.sortAscending", json!({"range": "A1:C8", "column": "A"})).unwrap();
        }
        room.settle();
    }
    assert_converged(&room, "many sorts");
    for (i, peer) in room.peers.iter().enumerate() {
        let (notes, answers) = peer.live.notes_held();
        // Windows writing at the same time each prune what they see: the room can hold one more
        // per other writer, and no more.
        assert!(notes <= 128 + 4, "peer {i}: {notes} notes");
        assert!(notes >= 100, "peer {i}: the newest are kept: {notes}");
        assert!(answers <= 128 + 5 * 32, "peer {i}: {answers} answers");
    }
}

#[test]
fn insert_copied_cells_is_dropped_when_the_user_ended_copy_mode_while_it_waited() {
    let mut room = Room::new(2);
    assert_eq!(room.run(1, "home.insertRows", json!({"rows": "10:10"})), Ok(Ran::Queued));
    room.run(0, "edit.copy", json!({"range": "2:3"})).unwrap();
    assert_eq!(room.run(0, "home.insertCopiedCells", json!({"at": "A6"})), Ok(Ran::Queued));
    // Esc.
    room.peers[0].session.clipboard = None;
    room.settle();
    assert_converged(&room, "insert copied rows after Esc");
    assert!(room.notices_of(0).iter().any(|n| n == gridcraft_live::ordered::COPY_ENDED_TEXT), "{:?}", room.notices_of(0));
    assert_eq!(value(&room, 1, "A6"), Value::Number(6.0), "nothing was inserted");
}

#[test]
fn insert_copied_cells_is_dropped_when_its_source_rows_were_deleted_while_it_waited() {
    let mut room = Room::new(2);
    assert_eq!(room.run(1, "home.deleteRows", json!({"rows": "2:2"})), Ok(Ran::Queued));
    room.run(0, "edit.copy", json!({"range": "2:3"})).unwrap();
    assert_eq!(room.run(0, "home.insertCopiedCells", json!({"at": "A6"})), Ok(Ran::Queued));
    room.settle();
    assert_converged(&room, "insert copied rows after their source went");
    assert!(room.notices_of(0).iter().any(|n| n == gridcraft_live::ordered::COPY_DELETED_TEXT), "{:?}", room.notices_of(0));
    assert_eq!(value(&room, 1, "A5"), Value::Number(6.0), "row 2 went and nothing was inserted");
}

#[test]
fn insert_paste_of_a_copied_block_names_the_cells_it_shifts() {
    // The Insert Paste dialog sends only `shift`: D1:D2 (formulas) go in at the selection, D4,
    // and the formulas below move down past D7.
    let base = base_with_formula_column();
    let copy = [("edit.copy", json!({"range": "D1:D2"}))];
    race_typed_after(&base, &copy, "home.insertCopiedCells", &json!({"shift": "down"}), Some("D4"), "D7");
    race_typed_after(
        &base_bytes(false),
        &[("edit.copy", json!({"range": "A1:A2"}))],
        "home.insertCopiedCells",
        &json!({"shift": "right"}),
        Some("A4"),
        "C4",
    );
}

#[test]
fn insert_copied_cells_is_dropped_when_the_user_copied_again_and_that_copy_was_ended() {
    let mut room = Room::new(2);
    // Bob takes the lock first; his row insert ends Alice's copy mode while she waits. By then
    // she copied something else, so it is that copy that ends, not the one she waits with.
    assert_eq!(room.run(1, "home.insertRows", json!({"rows": "10:10"})), Ok(Ran::Queued));
    room.run(0, "edit.copy", json!({"range": "2:3"})).unwrap();
    assert_eq!(room.run(0, "home.insertCopiedCells", json!({"at": "A6"})), Ok(Ran::Queued));
    room.run(0, "edit.copy", json!({"range": "5:5"})).unwrap();
    room.settle();
    assert_converged(&room, "insert copied rows after copying again");
    assert!(room.notices_of(0).iter().any(|n| n == gridcraft_live::ordered::CLIPBOARD_CHANGED_TEXT), "{:?}", room.notices_of(0));
    assert_eq!(value(&room, 1, "A6"), Value::Number(6.0), "nothing was inserted");
}
