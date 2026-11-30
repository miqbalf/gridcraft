//! Copy and paste with formatting between GridCraft and other spreadsheets.
//!
//! Fixture provenance (all in `rich_paste/`):
//! - `excel.html`/`.txt`, `sheets.html`/`.txt`, `libreoffice.html`/`.txt`, `onlyoffice-sheet.html`/`.txt`:
//!   written by hand for these tests, with our own cell contents, in the shape each program's
//!   clipboard HTML is publicly documented to have. No program was run to make them.
//!   - Excel: the `urn:schemas-microsoft-com:office:excel` namespace with `x:num`, `x:str`, `x:bool`
//!     ("Office XP: Using HTML and XML with Excel", learn.microsoft.com/en-us/previous-versions/
//!     office/developer/office-xp/aa140062(v=office.10); docs.oracle.com/cd/E36352_01/epm.1112/
//!     ir_user/ch02s02s04.html) and class rules with `mso-number-format` (dev.to/anrodriguez/
//!     styling-excel-cells-with-mso-number-format-css-attribute-updated-j6i). The CF_HTML header
//!     lines are the Windows clipboard format's (learn.microsoft.com/en-us/windows/win32/dataxchg/
//!     html-clipboard-format).
//!   - Google Sheets: `google-sheets-html-origin`, the `td {border: 1px solid #cccccc}` grid rule,
//!     `data-sheets-value` and the R1C1 `data-sheets-formula` as shown in iter.ca/post/docs-html/
//!     (CC BY-SA 4.0; only the attribute shapes are used). `data-sheets-numberformat` follows the
//!     same JSON shape; its exact keys are our assumption.
//!   - LibreOffice Calc: HTML 4 table with `bgcolor`, `align`, `sdval`, `sdnum` and `<b>`/`<font>`,
//!     as LibreOffice's own HTML export (File > Export, HTML) writes it.
//!   - ONLYOFFICE: a plain inline-styled table.
//! - `onlyoffice-docs-copy.html`/`.txt`: a real ONLYOFFICE Docs 10.0 copy of our own sample
//!   document, captured for CP-W0 (storytold/craft-libs branch `fixtures/clipboard-samples`,
//!   `crates/html/tests/fixtures/clipboard/onlyoffice/oo10.0-copy.*`).

use gridcraft_core::{CellRef, RangeRef, Value};
use gridcraft_model::{BorderStyle, Color, PatternType, Style, Underline};
use serde_json::{Value as Json, json};

use super::{s, v};
use crate::Session;

const EXCEL: (&str, &str) = (include_str!("rich_paste/excel.txt"), include_str!("rich_paste/excel.html"));
const SHEETS: (&str, &str) = (include_str!("rich_paste/sheets.txt"), include_str!("rich_paste/sheets.html"));
const CALC: (&str, &str) = (include_str!("rich_paste/libreoffice.txt"), include_str!("rich_paste/libreoffice.html"));
const ONLYOFFICE: (&str, &str) = (include_str!("rich_paste/onlyoffice-sheet.txt"), include_str!("rich_paste/onlyoffice-sheet.html"));
const DOCS: (&str, &str) = (include_str!("rich_paste/onlyoffice-docs-copy.txt"), include_str!("rich_paste/onlyoffice-docs-copy.html"));

fn paste(s: &mut Session, at: &str, (text, html): (&str, &str), how: &str) -> Json {
    s.execute("edit.paste", json!({"at": at, "text": text, "html": html, "as": how})).unwrap()
}

fn style(s: &Session, a: &str) -> Style {
    let d = s.doc().unwrap();
    d.wb.styles.get(d.wb.active().unwrap().style_id(CellRef::parse(a).unwrap())).clone()
}

fn shown(s: &Session, a: &str) -> String {
    let d = s.doc().unwrap();
    crate::display::cell_text(&d.wb, d.wb.active().unwrap(), CellRef::parse(a).unwrap())
}

fn formula(s: &Session, a: &str) -> Option<String> {
    let d = s.doc().unwrap();
    d.wb.active().unwrap().cell(CellRef::parse(a).unwrap()).and_then(|c| c.formula.as_ref().map(|f| f.text.to_string()))
}

fn merges(s: &Session) -> Vec<RangeRef> {
    s.doc().unwrap().wb.active().unwrap().merges.clone()
}

fn range(a: &str) -> RangeRef {
    RangeRef::parse(a).unwrap()
}

#[test]
fn excel_paste_keeps_formatting_number_types_and_merges() {
    let mut s = s();
    let r = paste(&mut s, "B2", EXCEL, "keep");
    assert_eq!(r["formatted"], true, "the HTML table was used");

    let head = style(&s, "B2");
    assert!(head.font.bold);
    assert_eq!(head.fill.pattern, PatternType::Solid);
    assert_eq!(head.fill.fg, Color::Rgb(0xFFC000));
    assert_eq!(head.borders.bottom.style, BorderStyle::Thin, ".5pt is a thin line");
    assert_eq!(head.font.name, style(&s, "B3").font.name, "the sheet's td rule sets one font for all");

    assert_eq!(v(&s, "C3"), Value::number(1234.5));
    assert_eq!(shown(&s, "C3"), "1,234.50");
    assert_eq!(v(&s, "D3"), Value::number(45292.0), "a date stays a date serial");
    assert!(shown(&s, "D3").contains("2024"));
    assert_eq!(v(&s, "E3"), Value::text("00123"), "a text cell keeps its leading zeros");
    assert_eq!(v(&s, "D4"), Value::number(0.25));
    assert_eq!(shown(&s, "D4"), "25%");
    assert_eq!(v(&s, "E4"), Value::Bool(true));

    assert!(merges(&s).contains(&range("B4:C4")));
    let note = style(&s, "B4");
    assert!(note.font.italic && note.font.underline != Underline::None);
    assert_eq!(note.font.color, Color::Rgb(0xC00000));
    assert!(note.borders.top.style.width() > head.borders.bottom.style.width(), "1pt is heavier than .5pt");
    assert!(style(&s, "B3").borders.bottom.is_none(), "cells without borders get none");

    // One undo step takes the whole paste back.
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(v(&s, "B2"), Value::Empty);
    assert!(!style(&s, "B2").font.bold);
    assert!(merges(&s).is_empty());
}

#[test]
fn google_sheets_paste_keeps_formulas_and_ignores_its_gridlines() {
    let mut s = s();
    paste(&mut s, "C5", SHEETS, "keep");
    assert!(style(&s, "C5").font.bold);
    assert_eq!(style(&s, "C5").fill.fg, Color::Rgb(0xD9EAD3));
    assert_eq!(style(&s, "C5").borders.bottom.style, BorderStyle::Thin);
    assert!(style(&s, "C6").borders.bottom.is_none() && style(&s, "C6").borders.left.is_none(), "Sheets' gridline rule is not a border");
    assert_eq!(style(&s, "C6").font.name, "Arial", "the table's font applies to its cells");

    assert_eq!(v(&s, "D6"), Value::number(1234.5));
    assert_eq!(shown(&s, "D6"), "1,234.50");
    // =2*R[0]C[-1] in the third column refers to the cell on its left wherever it lands.
    assert_eq!(formula(&s, "E6").as_deref(), Some("2*D6"));
    assert_eq!(v(&s, "E6"), Value::number(2469.0));
    s.execute("cell.set", json!({"cell": "D6", "input": "10"})).unwrap();
    assert_eq!(v(&s, "E6"), Value::number(20.0), "the pasted formula calculates");

    assert!(merges(&s).contains(&range("C7:D7")));
    assert_eq!(v(&s, "E7"), Value::Bool(false));
}

#[test]
fn libreoffice_and_onlyoffice_tables_keep_their_formatting() {
    let mut s = s();
    paste(&mut s, "A1", CALC, "keep");
    let head = style(&s, "A1");
    assert!(head.font.bold);
    assert_eq!(head.font.color, Color::Rgb(0xC9211E));
    assert_eq!(head.fill.fg, Color::Rgb(0xFFFF00));
    assert_eq!(head.borders.bottom.style, BorderStyle::Thin);
    assert!(style(&s, "A2").font.italic);
    assert_eq!(v(&s, "B2"), Value::number(12.5));
    assert_eq!(shown(&s, "B2"), "12.50");

    paste(&mut s, "D1", ONLYOFFICE, "keep");
    let head = style(&s, "D1");
    assert!(head.font.bold);
    assert_eq!(head.font.color, Color::Rgb(0xFFFFFF));
    assert_eq!(head.fill.fg, Color::Rgb(0x4472C4));
    assert!(head.borders.bottom.style.width() > head.borders.top.style.width(), "2px is heavier than 1px");
    assert_eq!(v(&s, "E2"), Value::number(3.75));
}

#[test]
fn a_document_copy_pastes_as_text() {
    // A word processor's copy holds one small table among paragraphs: the text decides.
    let mut s = s();
    let r = paste(&mut s, "A1", DOCS, "keep");
    assert!(r.get("formatted").is_none());
    assert_eq!(v(&s, "A1"), Value::text("Clipboard Sample Heading"));
    assert_eq!(v(&s, "B10"), Value::text("B1 bold"));
    assert!(!style(&s, "B10").font.bold);
    assert!(s.execute("edit.paste", json!({"at": "A20", "text": DOCS.0, "html": DOCS.1, "as": "formats"})).is_err(), "no formatting to paste");
}

#[test]
fn gridcraft_copy_carries_formats_exact_values_and_formulas_to_another_window() {
    let mut a = s();
    a.execute("cell.set", json!({"cell": "A1", "input": "=1/3"})).unwrap();
    a.execute("range.setValues", json!({"range": "A1", "values": [[0.3333333333333333]]})).unwrap();
    a.execute("home.formatCells", json!({"range": "A1", "style": {"num_fmt": "0.00"}})).unwrap();
    a.execute("cell.set", json!({"cell": "B1", "input": "=A1*3"})).unwrap();
    a.execute("home.bold", json!({"range": "B1"})).unwrap();
    a.execute("cell.set", json!({"cell": "C1", "input": "joined"})).unwrap();
    a.execute("home.mergeCenter", json!({"range": "C1:D1"})).unwrap();
    let copied = a.execute("edit.copy", json!({"range": "A1:D1", "html": true})).unwrap();
    let (text, html) = (copied["text"].as_str().unwrap(), copied["html"].as_str().unwrap());
    assert!(html.contains("font-weight:bold") && html.contains("mso-number-format"), "other programs see the formatting");
    assert!(html.contains("x:num"), "other spreadsheets see the number, not only the shown text");
    assert!(!html.contains("#d4d4d4"), "gridlines are not copied as borders");

    let mut b = s();
    b.execute("edit.paste", json!({"at": "B3", "text": text, "html": html})).unwrap();
    assert_eq!(v(&b, "B3"), Value::number(1.0 / 3.0), "the exact value, not the shown 0.33");
    assert_eq!(shown(&b, "B3"), "0.33");
    assert_eq!(formula(&b, "C3").as_deref(), Some("B3*3"), "the formula moves as a copy's does");
    assert!(style(&b, "C3").font.bold);
    assert!(merges(&b).contains(&range("D3:E3")));
}

#[test]
fn paste_as_values_formats_or_transposed() {
    let mut s = s();
    paste(&mut s, "B2", EXCEL, "values");
    assert_eq!(v(&s, "B2"), Value::text("Item"));
    assert_eq!(v(&s, "C3"), Value::number(1234.5), "values keep their type");
    assert!(!style(&s, "B2").font.bold);
    assert!(merges(&s).is_empty());

    paste(&mut s, "H2", EXCEL, "formats");
    assert_eq!(v(&s, "H2"), Value::Empty);
    assert!(style(&s, "H2").font.bold);

    paste(&mut s, "A10", SHEETS, "transpose");
    assert_eq!(v(&s, "A11"), Value::text("Trees"), "the first row became the first column");
    assert_eq!(v(&s, "B10"), Value::text("North"));
    assert!(style(&s, "A11").font.bold);

    // Plain text can still be transposed and pasted as values, but has no formatting to paste.
    s.execute("edit.paste", json!({"at": "M1", "text": "a\tb", "as": "transpose"})).unwrap();
    assert_eq!(v(&s, "M2"), Value::text("b"));
    assert!(s.execute("edit.paste", json!({"at": "M1", "text": "a\tb", "as": "formats"})).is_err());
}

#[test]
fn paste_options_change_the_last_paste_as_one_undo_step() {
    let mut s = s();
    paste(&mut s, "B2", EXCEL, "keep");
    let options = s.paste_options().expect("the paste offers options");
    assert!(options.choices.contains(&"formats"));
    assert_eq!(options.current, "keep");

    s.execute("edit.pasteOptions", json!({"as": "values"})).unwrap();
    assert_eq!(v(&s, "B2"), Value::text("Item"));
    assert!(!style(&s, "B2").font.bold);
    assert!(merges(&s).is_empty());
    assert_eq!(s.paste_options().map(|o| o.current), Some("values"));

    s.execute("edit.pasteOptions", json!({"as": "transpose"})).unwrap();
    assert_eq!(v(&s, "B3"), Value::text("Amount"));
    assert!(style(&s, "B3").font.bold);

    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(v(&s, "B3"), Value::text("Seeds"), "undo goes back to the paste before this choice");
    s.execute("edit.undo", json!({})).unwrap();
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(v(&s, "B2"), Value::Empty, "and then to before the paste");

    paste(&mut s, "B2", EXCEL, "keep");
    s.execute("cell.set", json!({"cell": "Z1", "input": "later"})).unwrap();
    assert!(s.paste_options().is_none(), "another edit ends the options");
    assert!(s.execute("edit.pasteOptions", json!({"as": "values"})).is_err());
    assert_eq!(v(&s, "B2"), Value::text("Item"));
}

struct Quiet;
impl crate::EditObserver for Quiet {
    fn edited(&mut self, _: crate::EditReport) {}
}

#[test]
fn live_paste_leaves_out_merges_and_says_so() {
    let mut s = s();
    s.set_observer(Some(Box::new(Quiet)));
    let r = paste(&mut s, "B2", EXCEL, "keep");
    let dropped: Vec<&str> = r["dropped"].as_array().map(|a| a.iter().filter_map(Json::as_str).collect()).unwrap_or_default();
    assert!(dropped.contains(&"merged cells"));
    assert!(merges(&s).is_empty());
    assert!(style(&s, "B4").font.italic, "the rest of the formatting is pasted");
    assert_eq!(v(&s, "C3"), Value::number(1234.5));
}
