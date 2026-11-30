//! Paste from the system clipboard with the source's formatting, and Paste Options.
//!
//! A table in the clipboard's HTML (Excel, Google Sheets, LibreOffice Calc, ONLYOFFICE, a web
//! page, another GridCraft window) becomes a clipboard of its own: a one-sheet workbook holding
//! the pasted cells with their styles, number formats, merged areas, exact values and, when the
//! source carries them, formulas. Paste Special then pastes it like a GridCraft copy, so keeping
//! the source formatting, values only, formatting only and transpose work the same for both. The
//! tab-separated text stays the source of truth: the HTML is used only when its cells show the
//! same text, otherwise the text is pasted as before.

use std::sync::Arc;

use gridcraft_core::{CellRef, RangeRef, Value};
use gridcraft_model::{Cell, NumFmt, Style, StyleId, StyleTable, Workbook};

use super::cell::input_to_cell;
use super::{Clipboard, Json, Result, json};
use crate::clip_css::{self, SheetsValue};
use crate::clip_html::{self, RichCell, normalized};

/// The document uid of a clipboard made from the system clipboard: no open workbook has it, so
/// its styles are always copied into the destination.
const EXTERNAL_DOC: u64 = u64::MAX;

/// How a paste is made: `keep` the source formatting (the default), `values` only, `formats`
/// only, or `transpose` rows and columns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PasteAs {
    Keep,
    Values,
    Formats,
    Transpose,
}

impl PasteAs {
    pub fn parse(p: &Json, key: &str) -> Result<PasteAs> {
        match p.get(key).and_then(Json::as_str).unwrap_or("keep") {
            "keep" | "all" => Ok(PasteAs::Keep),
            "values" => Ok(PasteAs::Values),
            "formats" => Ok(PasteAs::Formats),
            "transpose" => Ok(PasteAs::Transpose),
            other => Err(super::bad("edit.paste", format!("unknown `{key}`: {other} (keep, values, formats or transpose)"))),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            PasteAs::Keep => "keep",
            PasteAs::Values => "values",
            PasteAs::Formats => "formats",
            PasteAs::Transpose => "transpose",
        }
    }

    /// The Paste Special parameters for this choice.
    pub fn special(self) -> Json {
        match self {
            PasteAs::Keep => json!({"what": "all"}),
            PasteAs::Values => json!({"what": "values"}),
            PasteAs::Formats => json!({"what": "formats"}),
            PasteAs::Transpose => json!({"what": "all", "transpose": true}),
        }
    }
}

/// The clipboard the HTML table of an external paste stands for, or `None` when the HTML holds no
/// table that shows the same cells as `rows` (the tab-separated text). Cells land at `at`, or for
/// GridCraft's own copy at the place they were copied from, so its formulas move as a copy's do.
pub(crate) fn html_clipboard(text: &str, rows: &[Vec<String>], html: &str, dest: &Workbook, at: CellRef) -> Option<Clipboard> {
    let h = rows.len();
    let w = rows.iter().map(Vec::len).max().unwrap_or(0);
    if h == 0 || w == 0 {
        return None;
    }
    let table = clip_html::read_table(html, h, w);
    if table.rows.len() != h {
        return None;
    }
    // The table must show the text's cells: nine in ten of those that hold something, at least.
    let (mut held, mut same) = (0usize, 0usize);
    for (ri, row) in rows.iter().enumerate() {
        for (ci, field) in row.iter().enumerate() {
            let field = normalized(field);
            if field.is_empty() {
                continue;
            }
            held += 1;
            if table.rows.get(ri).and_then(|r| r.get(ci)).is_some_and(|c| normalized(&c.text) == field) {
                same += 1;
            }
        }
    }
    if held > 0 && same.saturating_mul(10) < held.saturating_mul(9) {
        return None;
    }
    let own = table.attr("data-gridcraft").is_some();
    let fits = |o: CellRef| o.offset(h as i64 - 1, w as i64 - 1).is_some();
    let origin = own.then(|| table.attr("data-gc-origin").and_then(CellRef::parse)).flatten().filter(|o| fits(*o)).unwrap_or(at);
    if !fits(origin) {
        return None;
    }
    let own_styles: Vec<Style> =
        if own { table.attr("data-gc-styles").and_then(|j| serde_json::from_str(j).ok()).unwrap_or_default() } else { Vec::new() };
    let normal = dest.styles.get(StyleId::DEFAULT).clone();
    let default_font = normal.font.name.clone();
    let mut wb = Workbook::new();
    wb.date_system = dest.date_system;
    wb.styles = StyleTable::with_default(normal);
    let page = Page { table_css: &table.css, src: clip_css::Source { sheets: table.sheets }, default_font: &default_font };
    let mut formulas = false;
    let mut cells: Vec<(CellRef, Cell)> = Vec::new();
    for (ri, row) in rows.iter().enumerate() {
        for ci in 0..w {
            let field = row.get(ci).map_or("", String::as_str);
            let Some(pos) = origin.offset(ri as i64, ci as i64) else { continue };
            let rich = table.rows.get(ri).and_then(|r| r.get(ci));
            let cell = match rich {
                Some(rc) => {
                    let style =
                        own.then(|| rc.attr("data-gc-s").and_then(|i| i.parse::<usize>().ok()).and_then(|i| own_styles.get(i))).flatten().cloned();
                    let made = rich_cell(field, rc, pos, style, &page, &mut wb);
                    formulas |= made.formula.is_some();
                    made
                }
                None => input_to_cell(field, 0, pos, &mut wb).ok().flatten().unwrap_or_else(|| Cell::value(Value::text(field))),
            };
            if cell.has_content() || cell.style != StyleId::DEFAULT {
                cells.push((pos, cell));
            }
        }
    }
    let range = RangeRef::new(origin, origin.offset(h as i64 - 1, w as i64 - 1)?);
    let sheet = wb.sheet_mut(0)?;
    for (pos, cell) in cells {
        sheet.set_cell(pos, cell);
    }
    // Spans become merged areas, cut to the pasted block.
    for (ri, row) in table.rows.iter().enumerate() {
        for (ci, rc) in row.iter().enumerate() {
            let (rs, cs) = rc.span;
            if rs <= 1 && cs <= 1 {
                continue;
            }
            let last_r = (ri + rs - 1).min(h - 1);
            let last_c = (ci + cs - 1).min(w - 1);
            if (last_r, last_c) == (ri, ci) {
                continue;
            }
            if let (Some(a), Some(b)) = (origin.offset(ri as i64, ci as i64), origin.offset(last_r as i64, last_c as i64)) {
                sheet.merges.push(RangeRef::new(a, b));
            }
        }
    }
    // Formulas from another program are active content from outside, as a pasted file's are.
    let trust = if formulas { crate::Trust::FromFile } else { crate::Trust::Local };
    Some(Clipboard {
        wb: Arc::new(wb),
        sheet: 0,
        range,
        selected: range,
        cut: false,
        doc_uid: EXTERNAL_DOC,
        text: text.to_string(),
        areas: Vec::new(),
        trust,
    })
}

/// What every cell of the pasted table shares: the table's own CSS, where it came from, and the
/// destination's default font.
struct Page<'a> {
    table_css: &'a [clip_html::Decl],
    src: clip_css::Source,
    default_font: &'a str,
}

/// One pasted cell: the text field's input, its typed value, number format and formula from the
/// HTML where the HTML cell shows the same text, and its style (`own` for GridCraft's copy, else
/// the cell's CSS).
fn rich_cell(field: &str, rc: &RichCell, pos: CellRef, own: Option<Style>, page: &Page, wb: &mut Workbook) -> Cell {
    let from_own = own.is_some();
    let (mut style, html_fmt) = match own {
        Some(st) => (st, None),
        None => {
            let mut st = wb.styles.get(StyleId::DEFAULT).clone();
            let css = clip_css::apply(&mut st, &clip_css::cell_decls(page.table_css, rc, page.src), page.default_font);
            let fmt = css
                .or_else(|| rc.attr("sdnum").and_then(clip_css::sdnum_format))
                .or_else(|| rc.attr("data-sheets-numberformat").and_then(clip_css::sheets_number_format));
            (st, fmt)
        }
    };
    if let Some(code) = &html_fmt {
        style.num_fmt = NumFmt::new(code);
    }
    let matches = normalized(&rc.text) == normalized(field);
    let as_text = style.num_fmt.as_str() == "@" || (rc.attr("x:str").is_some() && !field.is_empty() && !from_own);
    let mut cell = if as_text {
        Cell::value(Value::text(field))
    } else {
        input_to_cell(field, 0, pos, wb).ok().flatten().unwrap_or_else(|| Cell::value(Value::text(field)))
    };
    // A format typed input found ("10%") stands when the source states none.
    let input_fmt = wb.styles.get(cell.style).num_fmt.clone();
    if !from_own && html_fmt.is_none() && style.num_fmt.as_str() == "General" && input_fmt.as_str() != "General" {
        style.num_fmt = input_fmt;
    }
    if matches {
        let typed = typed_value(rc);
        let was_text = matches!(cell.value, Value::Text(_)) && cell.formula.is_none();
        if let Some(v) = typed.filter(|_| !as_text || from_own) {
            if let (Value::Number(n), true, None) = (&v, was_text, &html_fmt)
                && style.num_fmt.as_str() == "General"
                && !from_own
                && let Some(code) = clip_html::format_for(field, *n)
            {
                style.num_fmt = NumFmt::new(&code);
            }
            cell.value = v;
            cell.formula = None;
        }
        if let Some(text) = formula_text(rc, pos)
            && let Ok(Some(parsed)) = input_to_cell(&text, 0, pos, wb)
            && parsed.formula.is_some()
        {
            cell.formula = parsed.formula;
        }
    }
    // A number format from the HTML stands only if it shows the number as the source did: a
    // locale's codes or a placeholder (`sdnum="1033;0;x"`) would otherwise show something else.
    if !from_own
        && html_fmt.is_some()
        && let Value::Number(n) = cell.value
        && cell.formula.is_none()
        && !shows_as(&style.num_fmt, n, field, wb.date_system)
    {
        style.num_fmt = clip_html::format_for(field, n).map_or_else(|| wb.styles.get(StyleId::DEFAULT).num_fmt.clone(), |c| NumFmt::new(&c));
    }
    cell.style = wb.styles.intern(style);
    cell
}

/// Whether number format `code` shows `n` as `shown`.
fn shows_as(code: &NumFmt, n: f64, shown: &str, dates: gridcraft_core::date::DateSystem) -> bool {
    gridcraft_numfmt::text_function(&Value::number(n), code.as_str(), dates).is_ok_and(|t| normalized(&t) == normalized(shown))
}

/// The value the HTML records for a cell, exactly: GridCraft's `data-gc-v`, Google Sheets'
/// `data-sheets-value`, Excel's `x:num`/`x:bool`/`x:err`, LibreOffice's `sdval`.
fn typed_value(rc: &RichCell) -> Option<Value> {
    if let Some(v) = rc.attr("data-gc-v") {
        let (kind, rest) = v.split_once(':')?;
        return match kind {
            "n" => rest.parse::<f64>().ok().filter(|n| n.is_finite()).map(Value::number),
            "s" => Some(Value::text(rest)),
            "b" => Some(Value::Bool(rest == "1")),
            "e" => gridcraft_core::CellError::parse(rest).map(Value::Error),
            _ => None,
        };
    }
    if let Some(v) = rc.attr("data-sheets-value").and_then(clip_css::sheets_value) {
        return Some(match v {
            SheetsValue::Text(t) => Value::text(t.as_str()),
            SheetsValue::Number(n) => Value::number(n),
            SheetsValue::Bool(b) => Value::Bool(b),
        });
    }
    if let Some(b) = rc.attr("x:bool") {
        return Some(Value::Bool(b.trim().eq_ignore_ascii_case("true") || b.trim() == "1"));
    }
    if let Some(e) = rc.attr("x:err").and_then(|e| gridcraft_core::CellError::parse(e.trim())) {
        return Some(Value::Error(e));
    }
    rc.num.map(Value::number)
}

/// The formula the HTML records for a cell, as A1 text at `pos`: GridCraft's `data-gc-f` (A1, as
/// copied), Google Sheets' `data-sheets-formula` (R1C1, read from the cell), Excel's `x:fmla`
/// (A1 as it stood in the source; used only without relative references, since where the source
/// cell was is unknown).
fn formula_text(rc: &RichCell, pos: CellRef) -> Option<String> {
    if let Some(f) = rc.attr("data-gc-f").filter(|f| f.starts_with('=')) {
        return Some(f.to_string());
    }
    if let Some(f) = rc.attr("data-sheets-formula").filter(|f| f.starts_with('=')) {
        return clip_css::r1c1_to_a1(f, pos);
    }
    let f = rc.attr("x:fmla").filter(|f| f.starts_with('='))?;
    let e = gridcraft_formula::parse(f.trim_start_matches('=')).ok()?;
    (!gridcraft_formula::adjust::has_relative_refs(&e)).then(|| f.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(t: &str) -> Vec<Vec<String>> {
        super::super::clipboard::parse_tsv(t)
    }

    #[test]
    fn a_table_that_shows_other_text_is_not_used() {
        let html = "<table><tr><td style='font-weight:bold'>Old</td></tr></table>";
        assert!(html_clipboard("New", &rows("New"), html, &Workbook::new(), CellRef::new(0, 0)).is_none());
        assert!(html_clipboard("Old", &rows("Old"), html, &Workbook::new(), CellRef::new(0, 0)).is_some());
    }

    #[test]
    fn hostile_tables_do_not_panic() {
        for html in [
            "<table><tr><td colspan=99999999 rowspan=99999999 data-gc-s=99>a</td></tr></table>",
            "<table data-gridcraft data-gc-origin='XFD1048576' data-gc-styles='[{]'><tr><td data-gc-v='n:1e999' data-gc-f='=('>a</td></tr></table>",
            "<table><tr><td data-sheets-formula='=R[-99999999]C[99999999]' data-sheets-value='{\"1\":3}'>a</td></tr></table>",
            "<table><tr><td style='mso-number-format:\"\\\\\"' x:fmla='=A1'>a</td></tr></table>",
        ] {
            let _ = html_clipboard("a", &rows("a"), html, &Workbook::new(), CellRef::new(5, 5));
        }
    }
}
