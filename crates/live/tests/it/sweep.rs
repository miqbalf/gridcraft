//! The totality sweep (steps design 12, review I1): every step command, with a setup and
//! parameters where it needs them, is run once on a plain engine session (no live editing) and
//! once through a two-editor room. The other editor, the author and the file built from the room
//! must all equal the plain run, on everything the workbook serialises (each window's own view
//! left out). A command that changes nothing in any of its cases must be on [`NOTHING_TO_SHARE`]
//! with the reason.

use std::collections::BTreeMap;

use gridcraft_engine::{DocState, Session, Trust};
use gridcraft_live::{gate, workbook_from_state};
use serde_json::{Value, json};

use crate::fingerprint::{finger, whole};
use crate::support::{Room, base_bytes, base_of};

/// Everything a workbook serialises but each window's view, as text.
fn broad(wb: &gridcraft_model::Workbook) -> String {
    let mut v = serde_json::to_value(wb).unwrap();
    let o = v.as_object_mut().unwrap();
    for k in ["sheets", "styles", "active_sheet", "view"] {
        o.remove(k);
    }
    let mut out = format!("{}\n{}\nWB {}\n", finger(wb), whole(wb), v);
    for s in &wb.sheets {
        let mut sv = serde_json::to_value(&**s).unwrap();
        let so = sv.as_object_mut().unwrap();
        for k in ["cells", "rows", "cols", "zoom", "view_active", "view_top_left", "view"] {
            so.remove(k);
        }
        out.push_str(&format!("SHEET {} preserved={}\n", sv, s.preserved.is_some()));
    }
    out
}

fn first_diff(a: &str, b: &str) -> String {
    for (x, y) in a.lines().zip(b.lines()) {
        if x != y {
            let at = x.chars().zip(y.chars()).take_while(|(p, q)| p == q).count().saturating_sub(60);
            let c = |s: &str| s.chars().skip(at).take(260).collect::<String>();
            return format!("{} || {}", c(x), c(y));
        }
    }
    format!("line count {} vs {}", a.lines().count(), b.lines().count())
}

const SELECTION: &str = "A1:C8";

fn select(s: &mut Session) {
    let uid = s.active().map(|d| d.uid).unwrap();
    s.set_selection_quiet(uid, gridcraft_engine::Selection::range(gridcraft_core::RangeRef::parse(SELECTION).unwrap())).unwrap();
}

/// The plain run: `setup` then `id` on an engine session; with `id` refused, the setup alone.
fn plain(setup: &[(&str, Value)], id: &str, p: &Value) -> (gridcraft_model::Workbook, bool) {
    let mut s = Session::new();
    s.add_document(DocState::new(base_of(&base_bytes(false)), None, "x".into(), Trust::FromFile));
    select(&mut s);
    for (sid, sp) in setup {
        s.execute(sid, sp.clone()).unwrap_or_else(|e| panic!("{id}: plain setup {sid}: {e}"));
        select(&mut s);
    }
    let ran = s.execute(id, p.clone()).is_ok();
    ((*s.active().unwrap().wb).clone(), ran)
}

/// Commands no case can make change the workbook here, and why.
const NOTHING_TO_SHARE: &[(&str, &str)] = &[
    ("control.press", "runs a button's macro only after the person approves it in a workbook from a file"),
    ("data.analyzeData", "a service GridCraft does not have: changes nothing"),
    ("data.fromWeb", "needs the network: changes nothing headless"),
    ("data.geography", "a service GridCraft does not have: changes nothing"),
    ("data.refreshAll", "GridCraft's PivotTables already follow their source: nothing is left to refresh"),
    ("data.relationships", "a dialog only: changes nothing"),
    ("data.stocks", "a service GridCraft does not have: changes nothing"),
    ("insert.map", "not in GridCraft: changes nothing"),
    ("insert.object", "not in GridCraft: changes nothing"),
    ("insert.screenshot", "needs the screen: changes nothing headless"),
    ("insert.signatureLine", "not in GridCraft: changes nothing"),
    ("insert.smartArt", "not in GridCraft: changes nothing"),
    ("insert.timeline", "not in GridCraft: changes nothing"),
    ("macro.debug", "the debugger's state is the window's, not the workbook's"),
    ("pageLayout.themeEffects", "takes the name and changes nothing (no chart effects yet)"),
    ("review.allowEditRanges", "a dialog only: changes nothing"),
    ("review.showChanges", "a pane only: changes nothing"),
    ("review.smartLookup", "needs the network: changes nothing"),
    ("review.translate", "needs the network: changes nothing"),
];

type Case = (Vec<(&'static str, Value)>, &'static str, Value);

/// A one-pixel PNG written to a file of its own, for the sheet background (which reads a path).
fn background_png() -> String {
    use base64::Engine;
    let png = base64::engine::general_purpose::STANDARD
        .decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==")
        .unwrap();
    let path = std::env::temp_dir().join(format!("gridcraft-live-sweep-{}.png", std::process::id()));
    std::fs::write(&path, png).unwrap();
    path.to_string_lossy().into_owned()
}

fn headers() -> Vec<(&'static str, Value)> {
    vec![
        ("cell.set", json!({"cell": "A1", "input": "Qty"})),
        ("cell.set", json!({"cell": "B1", "input": "Total"})),
        ("cell.set", json!({"cell": "C1", "input": "Name"})),
    ]
}

fn with(mut a: Vec<(&'static str, Value)>, b: Vec<(&'static str, Value)>) -> Vec<(&'static str, Value)> {
    a.extend(b);
    a
}

#[allow(clippy::too_many_lines)]
fn cases() -> Vec<Case> {
    let table = || with(headers(), vec![("insert.table", json!({"range": "A1:C8"}))]);
    let chart = || vec![("insert.chart", json!({"range": "A1:A8"}))];
    let pivot = || with(headers(), vec![("insert.pivotTable", json!({"source": "A1:C8", "destination": "E1"}))]);
    let pivot_f = || {
        with(
            pivot(),
            vec![("pivot.addField", json!({"field": "Name", "area": "rows"})), ("pivot.addField", json!({"field": "Qty", "area": "values"}))],
        )
    };
    let shape = || vec![("insert.shape", json!({"shape": "rect"}))];
    let shapes = || vec![("insert.shape", json!({"shape": "rect"})), ("insert.shape", json!({"shape": "oval", "at": "E5"}))];
    let comment = || vec![("review.newComment", json!({"cell": "A1", "text": "look"}))];
    let note = || vec![("review.newNote", json!({"cell": "A1", "text": "n"}))];
    let group = || vec![("data.group", json!({"rows": "2:4"}))];
    let script = || vec![("automate.newScript", json!({"name": "s", "commands": [{"command": "home.bold", "params": {}}]}))];
    let macro_ = || vec![("macro.save", json!({"macro": {"name": "m", "steps": [{"type": "command", "id": "home.bold", "params": {}}]}}))];
    let scenario = || vec![("data.scenarioAdd", json!({"name": "S", "changing": "A1", "values": [5]}))];
    let button = || vec![("insert.button", json!({}))];
    let slicer = || with(table(), vec![("insert.slicer", json!({"column": "Name"}))]);
    let textbox = || vec![("insert.textBox", json!({"text": "x"}))];
    let wordart = || vec![("insert.wordArt", json!({"text": "Hi"}))];
    let equation = || vec![("insert.equation", json!({"latex": "x^2"}))];
    let stroke = || vec![("draw.stroke", json!({"points": [[1, 1], [20, 20], [40, 5]]}))];
    let python = || vec![("python.set", json!({"cell": "E1", "code": "1+1"}))];
    let dated_pivot = || {
        let mut v = headers();
        v.push(("cell.set", json!({"cell": "D1", "input": "When"})));
        for r in 2..=8 {
            v.push(("cell.set", json!({"cell": format!("D{r}"), "input": format!("2024-0{}-1{r}", (r % 3) + 1)})));
        }
        v.push(("insert.pivotTable", json!({"source": "A1:D8", "destination": "F1"})));
        v.push(("pivot.addField", json!({"field": "When", "area": "rows"})));
        v.push(("pivot.addField", json!({"field": "Qty", "area": "values"})));
        v
    };
    let solver = || {
        vec![(
            "data.solver",
            json!({"objective": "B1", "goal": "max", "variables": "A1:A2", "constraints": [{"cell": "A1:A2", "op": "<=", "value": 10}]}),
        )]
    };
    vec![
        (shapes(), "arrange.align", json!({"kind": "shape", "ids": [1, 2], "align": "left"})),
        (shapes(), "arrange.bringForward", json!({"kind": "shape", "id": 1, "toFront": true})),
        (shapes(), "arrange.group", json!({"kind": "shape", "ids": [1, 2]})),
        (shape(), "arrange.rotate", json!({"kind": "shape", "id": 1})),
        (shapes(), "arrange.sendBackward", json!({"kind": "shape", "id": 2, "toBack": true})),
        (script(), "automate.deleteScript", json!({"name": "s"})),
        (vec![], "automate.newScript", json!({"name": "s", "commands": [{"command": "home.bold", "params": {}}]})),
        (script(), "automate.runScript", json!({"name": "s", "trusted": true})),
        (chart(), "chart.addElement", json!({"element": "title"})),
        (chart(), "chart.changeColors", json!({"palette": "monochrome"})),
        (chart(), "chart.changeType", json!({"type": "line"})),
        (chart(), "chart.delete", json!({})),
        (chart(), "chart.formatSelection", json!({"series": 0, "color": "FF0000"})),
        (chart(), "chart.move", json!({"at": "H2"})),
        (chart(), "chart.quickLayout", json!({"layout": 2})),
        (chart(), "chart.selectData", json!({"range": "A1:A4"})),
        (chart(), "chart.set", json!({"title": "Totals"})),
        (chart(), "chart.setValuesRange", json!({"range": "A1:A5"})),
        (chart(), "chart.shapeFill", json!({"series": 0, "color": "00FF00"})),
        (shape(), "chart.shapeOutline", json!({"kind": "shape", "id": 1, "color": "0000FF"})),
        (chart(), "chart.switchRowColumn", json!({})),
        (with(button(), macro_()), "control.assign", json!({"id": 1, "macro": "m"})),
        (button(), "control.format", json!({"id": 1, "text": "Go"})),
        (with(button(), macro_()), "control.press", json!({"id": 1, "approve": true})),
        (
            with(headers(), vec![("cell.set", json!({"cell": "H1", "input": "Qty"})), ("cell.set", json!({"cell": "H2", "input": ">3"}))]),
            "data.advancedFilter",
            json!({"range": "A1:C8", "criteria": "H1:H2"}),
        ),
        (
            with(headers(), vec![("data.filter", json!({"range": "A1:C8"})), ("data.filterBy", json!({"column": "A", "values": ["2"]}))]),
            "data.clearFilter",
            json!({}),
        ),
        (headers(), "data.filter", json!({"range": "A1:C8"})),
        (with(headers(), vec![("data.filter", json!({"range": "A1:C8"}))]), "data.filterBy", json!({"column": "A", "values": ["2"]})),
        (vec![], "data.forecastSheet", json!({})),
        (headers(), "data.fromTableRange", json!({"range": "A1:C8"})),
        (vec![], "data.fromTextCsv", json!({"text": "a,b\n1,2"})),
        (vec![], "data.getData", json!({"text": "a,b\n1,2"})),
        (vec![], "data.group", json!({"rows": "2:4"})),
        (group(), "data.hideDetail", json!({"rows": "2:4"})),
        (vec![], "data.outlineSettings", json!({"summaryBelow": false})),
        (
            with(
                headers(),
                vec![
                    ("data.filter", json!({"range": "A1:C8"})),
                    ("data.filterBy", json!({"column": "A", "values": ["2"]})),
                    ("cell.set", json!({"cell": "A3", "input": "2"})),
                ],
            ),
            "data.reapply",
            json!({}),
        ),
        (pivot_f(), "data.refreshAll", json!({})),
        (vec![], "data.scenarioAdd", json!({"name": "S", "changing": "A1", "values": [5]})),
        (scenario(), "data.scenarioDelete", json!({"name": "S"})),
        (scenario(), "data.scenarioSummary", json!({"resultCells": "B1"})),
        (with(group(), vec![("data.hideDetail", json!({"rows": "2:4"}))]), "data.showDetail", json!({"rows": "2:4"})),
        (group(), "data.showLevels", json!({"rows": 1})),
        (
            vec![],
            "data.solver",
            json!({"objective": "B1", "goal": "max", "variables": "A1:A2", "constraints": [{"cell": "A1:A2", "op": "<=", "value": 10}]}),
        ),
        (
            with(solver(), vec![("data.solverSaveModel", json!({"to": "H1"})), ("data.solverReset", json!({}))]),
            "data.solverLoadModel",
            json!({"from": "H1"}),
        ),
        (solver(), "data.solverReport", json!({"reports": ["answer"]})),
        (solver(), "data.solverReset", json!({})),
        (headers(), "data.subtotal", json!({"groupBy": 0, "function": "sum", "columns": [0]})),
        (group(), "data.ungroup", json!({"rows": "2:4"})),
        (vec![], "data.validation", json!({"range": "A1:A3", "type": "whole", "operator": "between", "formula1": "1", "formula2": "9"})),
        (stroke(), "draw.inkToShape", json!({})),
        (vec![], "draw.stroke", json!({"points": [[1, 1], [20, 20], [40, 5]]})),
        (comment(), "edit.clearComments", json!({"range": "A1:C8"})),
        (vec![("insert.link", json!({"cell": "D1", "target": "https://example.com"}))], "edit.clearHyperlinks", json!({"range": "D1"})),
        (equation(), "equation.edit", json!({"id": 1, "latex": "y^3"})),
        (vec![], "file.properties", json!({"title": "Budget"})),
        (vec![], "formulas.calculationOptions", json!({"mode": "manual"})),
        (headers(), "formulas.createFromSelection", json!({"range": "A1:C8", "top": true})),
        (vec![], "formulas.defineName", json!({"name": "Foo", "refersTo": "=Sheet1!$A$1:$A$3"})),
        (vec![("formulas.defineName", json!({"name": "Foo", "refersTo": "=Sheet1!$A$1:$A$3"}))], "formulas.deleteName", json!({"name": "Foo"})),
        (
            vec![("home.conditionalFormat", json!({"range": "A1:A8", "rule": {"type": "cellIs", "operator": "greater", "value": "3"}}))],
            "home.clearRules",
            json!({"sheet": true}),
        ),
        (
            vec![],
            "home.conditionalFormat",
            json!({"range": "A1:A8", "rule": {"type": "cellIs", "operator": "greater", "value": "3", "style": {"font": {"bold": true}}}}),
        ),
        (vec![], "home.deleteSheet", json!({"sheet": 1})),
        (vec![], "home.formatAsTable", json!({"style": "TableStyleLight1"})),
        (vec![], "home.insertSheet", json!({"name": "N"})),
        (
            vec![
                ("home.conditionalFormat", json!({"range": "A1:A8", "rule": {"type": "cellIs", "operator": "greater", "value": "3"}})),
                ("home.conditionalFormat", json!({"range": "A1:A8", "rule": {"type": "cellIs", "operator": "less", "value": "2"}})),
            ],
            "home.manageRules",
            json!({"moveUp": 1}),
        ),
        (vec![], "home.mergeAcross", json!({"range": "A1:B2"})),
        (vec![], "home.mergeCells", json!({"range": "A1:B2"})),
        (vec![], "home.mergeCenter", json!({"range": "A1:B2"})),
        (vec![], "home.newCellStyle", json!({"name": "Mine"})),
        (vec![("home.mergeCells", json!({"range": "A1:B2"}))], "home.unmergeCells", json!({"range": "A1:B2"})),
        (vec![], "insert.button", json!({})),
        (vec![], "insert.chart", json!({"range": "A1:A8"})),
        (vec![], "insert.equation", json!({"latex": "x^2"})),
        (vec![], "insert.icons", json!({})),
        (vec![], "insert.link", json!({"cell": "D1", "target": "https://example.com"})),
        (vec![], "insert.map", json!({})),
        (vec![], "insert.object", json!({})),
        (
            vec![],
            "insert.picture",
            json!({"base64": "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg=="}),
        ),
        (pivot_f(), "insert.pivotChart", json!({})),
        (headers(), "insert.pivotTable", json!({"source": "A1:C8", "destination": "E1"})),
        (vec![], "insert.recommendedCharts", json!({})),
        (headers(), "insert.recommendedPivotTables", json!({"source": "A1:C8", "apply": 0})),
        (vec![], "insert.screenshot", json!({})),
        (vec![], "insert.shape", json!({"shape": "rect"})),
        (vec![], "insert.signatureLine", json!({})),
        (table(), "insert.slicer", json!({"column": "Name"})),
        (vec![], "insert.slider", json!({})),
        (vec![], "insert.smartArt", json!({})),
        (vec![], "insert.sparkline", json!({"range": "A1:A8", "location": "E1"})),
        (vec![], "insert.spinButton", json!({})),
        (headers(), "insert.table", json!({"range": "A1:C8"})),
        (vec![], "insert.textBox", json!({"text": "x"})),
        (vec![], "insert.timeline", json!({})),
        (vec![], "insert.wordArt", json!({"text": "Hi"})),
        (macro_(), "macro.debug", json!({"action": "start", "name": "m"})),
        (macro_(), "macro.delete", json!({"name": "m"})),
        (macro_(), "macro.rename", json!({"name": "m", "to": "n"})),
        (macro_(), "macro.run", json!({"name": "m", "approve": true})),
        (vec![], "macro.save", json!({"macro": {"name": "m", "steps": [{"type": "command", "id": "home.bold", "params": {}}]}})),
        (shape(), "object.delete", json!({"kind": "shape", "id": 1})),
        (shape(), "object.move", json!({"kind": "shape", "id": 1, "at": "H5"})),
        (shape(), "object.setAnchorMode", json!({"kind": "shape", "id": 1, "mode": "absolute"})),
        (vec![], "pageLayout.background", json!({"path": background_png()})),
        (vec![("pageLayout.background", json!({"path": background_png()}))], "pageLayout.background", json!({"clear": true})),
        (vec![], "pageLayout.breaks", json!({"insert": true, "cell": "A5"})),
        (vec![], "pageLayout.headerFooter", json!({"header": "Hi"})),
        (vec![], "pageLayout.margins", json!({"preset": "wide"})),
        (vec![], "pageLayout.orientation", json!({"orientation": "landscape"})),
        (vec![], "pageLayout.pageSetup", json!({"orientation": "landscape", "paper": "A4", "scale": 80})),
        (vec![], "pageLayout.printArea", json!({"range": "A1:B4"})),
        (vec![], "pageLayout.printGridlines", json!({"on": true})),
        (vec![], "pageLayout.printHeadings", json!({"on": true})),
        (vec![], "pageLayout.printTitles", json!({"rows": "1:1"})),
        (vec![], "pageLayout.scaleToFit", json!({"scale": 80})),
        (vec![], "pageLayout.size", json!({"paper": "A4"})),
        (vec![], "pageLayout.theme", json!({"name": "Ocean"})),
        (vec![], "pageLayout.themeColors", json!({"name": "Slate"})),
        (vec![], "pageLayout.themeEffects", json!({"name": "Subtle"})),
        (vec![], "pageLayout.themeFonts", json!({"major": "Arial", "minor": "Arial"})),
        (pivot(), "pivot.addField", json!({"field": "Name", "area": "rows"})),
        (pivot_f(), "pivot.calculatedField", json!({"name": "Double", "formula": "=Qty*2"})),
        (pivot_f(), "pivot.changeSource", json!({"source": "A1:C6"})),
        (pivot_f(), "pivot.collapse", json!({"field": "Name"})),
        (pivot_f(), "pivot.delete", json!({})),
        (pivot_f(), "pivot.filter", json!({"field": "Name", "selected": ["xx 1"]})),
        (pivot_f(), "pivot.grandTotals", json!({"mode": "off"})),
        (dated_pivot(), "pivot.group", json!({"field": "When", "by": "months"})),
        (pivot_f(), "pivot.layout", json!({"layout": "tabular"})),
        (pivot_f(), "pivot.moveField", json!({"field": "Name", "from": "rows", "to": "columns"})),
        (pivot_f(), "pivot.options", json!({"enableShowDetails": false})),
        (with(pivot_f(), vec![("cell.set", json!({"cell": "A2", "input": "100"}))]), "pivot.refresh", json!({})),
        (pivot_f(), "pivot.removeField", json!({"field": "Name"})),
        (pivot_f(), "pivot.reportLayout", json!({"layout": "tabular"})),
        (pivot_f(), "pivot.showDetails", json!({"cell": "F2"})),
        (pivot_f(), "pivot.sort", json!({"field": "Name", "order": "desc"})),
        (pivot_f(), "pivot.style", json!({"style": "PivotStyleMedium9"})),
        (pivot_f(), "pivot.subtotals", json!({"mode": "none"})),
        (pivot_f(), "pivot.valueSettings", json!({"index": 0, "func": "count"})),
        (python(), "python.output", json!({"cell": "E1", "mode": "object"})),
        (vec![], "python.set", json!({"cell": "E1", "code": "1+1"})),
        (vec![], "review.allowEditRanges", json!({"title": "r", "range": "A1:B2"})),
        (note(), "review.convertToComments", json!({})),
        (comment(), "review.deleteComment", json!({"cell": "A1"})),
        (vec![], "review.newComment", json!({"cell": "A1", "text": "look"})),
        (vec![], "review.newNote", json!({"cell": "A1", "text": "n"})),
        (vec![], "review.protectSheet", json!({})),
        (vec![], "review.protectWorkbook", json!({})),
        (comment(), "review.replyComment", json!({"cell": "A1", "text": "agreed"})),
        (comment(), "review.resolveComment", json!({"cell": "A1"})),
        (vec![], "review.showChanges", json!({})),
        (note(), "review.showNote", json!({"cell": "A1"})),
        (vec![], "review.smartLookup", json!({})),
        (vec![], "review.translate", json!({})),
        (vec![("review.protectSheet", json!({}))], "review.unprotectSheet", json!({})),
        (textbox(), "shape.setText", json!({"id": 1, "text": "changed"})),
        (vec![], "sheet.hide", json!({"sheet": 1})),
        (vec![], "sheet.move", json!({"sheet": 0, "to": 1})),
        (vec![], "sheet.move", json!({"sheet": 0, "to": 1, "copy": true})),
        (vec![], "sheet.moveColumns", json!({"cols": "A:A", "before": 3})),
        (vec![], "sheet.rename", json!({"sheet": 0, "name": "Budget"})),
        (vec![], "sheet.tabColor", json!({"sheet": 0, "color": "FF0000"})),
        (vec![("sheet.hide", json!({"sheet": 1}))], "sheet.unhide", json!({"sheet": 1})),
        (slicer(), "slicer.clear", json!({})),
        (slicer(), "slicer.delete", json!({})),
        (with(slicer(), vec![("slicer.toggle", json!({"value": "xx 1"}))]), "slicer.selectAll", json!({})),
        (slicer(), "slicer.toggle", json!({"value": "xx 1"})),
        (table(), "table.bandedColumns", json!({"on": true})),
        (table(), "table.bandedRows", json!({"on": false})),
        (table(), "table.convertToRange", json!({})),
        (table(), "table.firstColumn", json!({"on": true})),
        (table(), "table.headerRow", json!({"on": false})),
        (table(), "table.insertSlicer", json!({"column": "Name"})),
        (table(), "table.lastColumn", json!({"on": true})),
        (table(), "table.rename", json!({"name": "Sales"})),
        (table(), "table.resize", json!({"range": "A1:C6"})),
        (table(), "table.style", json!({"style": "TableStyleMedium9"})),
        (table(), "table.summarizePivot", json!({"destination": "H1"})),
        (with(table(), vec![("table.totalRow", json!({"on": true}))]), "table.totalFunction", json!({"column": "Qty", "function": "average"})),
        (table(), "table.totalRow", json!({"on": true})),
        (vec![], "view.freezeFirstColumn", json!({})),
        (vec![], "view.freezePanes", json!({"cell": "B2"})),
        (vec![], "view.freezeTopRow", json!({})),
        (vec![], "view.rightToLeft", json!({})),
        (vec![("view.freezePanes", json!({"cell": "B2"}))], "view.unfreezePanes", json!({})),
        (wordart(), "wordArt.set", json!({"id": 1, "text": "Changed"})),
        (wordart(), "wordArt.set", json!({"id": 2, "text": "Changed"})),
        (vec![], "data.analyzeData", json!({})),
        (vec![], "data.fromWeb", json!({})),
        (vec![], "data.geography", json!({})),
        (vec![], "data.relationships", json!({})),
        (vec![], "data.stocks", json!({})),
    ]
}

#[test]
#[allow(clippy::too_many_lines)]
fn every_step_command_with_its_case_equals_a_plain_run() {
    let mut bad = Vec::new();
    let mut changed: BTreeMap<&str, bool> = gate::STEP.iter().map(|id| (*id, false)).collect();
    let mut all: Vec<Case> = gate::STEP.iter().map(|id| (Vec::new(), *id, json!({}))).collect();
    all.extend(cases());
    for (setup, id, p) in &all {
        let (want, ran) = plain(setup, id, p);
        let (before, _) = plain(setup, "sheet.read", &json!({}));
        if ran && broad(&want) != broad(&before) {
            changed.insert(id, true);
        }
        let mut room = Room::with_steps(2);
        room.select(0, SELECTION);
        for (sid, sp) in setup {
            room.run(0, sid, sp.clone()).unwrap_or_else(|e| panic!("{id}: room setup {sid}: {e}"));
            room.settle();
            room.select(0, SELECTION);
        }
        let _ = room.run(0, id, p.clone());
        room.settle();
        let (bw, b0, b1) = (broad(&want), broad(room.wb(0)), broad(room.wb(1)));
        let saved = workbook_from_state(&room.base(), &room.replica_state(0), None).unwrap();
        let bs = broad(&saved);
        if bw != b1 {
            bad.push(format!("{id} {p}: PLAIN vs PEER: {}  [notices {:?}]", first_diff(&bw, &b1), room.notices_of(0)));
        }
        if b0 != b1 {
            bad.push(format!("{id} {p}: AUTHOR vs PEER: {}", first_diff(&b0, &b1)));
        }
        if bs != b1 {
            bad.push(format!("{id} {p}: SAVED vs PEER: {}", first_diff(&bs, &b1)));
        }
    }
    let silent: Vec<&str> = changed.iter().filter(|(id, c)| !**c && !NOTHING_TO_SHARE.iter().any(|(x, _)| x == *id)).map(|(id, _)| *id).collect();
    eprintln!("SWEEP {} cases, {} commands changed something, silent: {silent:?}", all.len(), changed.values().filter(|c| **c).count());
    for b in &bad {
        eprintln!("SWEEP {b}");
    }
    assert!(bad.is_empty(), "{} cases differ from the plain run (see SWEEP lines)", bad.len());
    assert!(silent.is_empty(), "step commands no case changed, not listed with a reason: {silent:?}");
}
