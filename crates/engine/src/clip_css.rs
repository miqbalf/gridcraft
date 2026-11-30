//! What the CSS and attributes of a pasted table cell mean for a GridCraft cell.
//!
//! The sources write the same formatting in different ways:
//!
//! - Excel: class rules in a `<style>` sheet (`.xl65 {font-weight:700; mso-number-format:"0\.00"}`),
//!   Office CSS (`mso-number-format`, `text-underline-style`, `mso-pattern`), borders in points
//!   (`.5pt solid windowtext` is thin, `1.0pt` medium, `1.5pt` thick), named colours.
//! - Google Sheets: inline CSS on every cell, the font on the `<table>`, borders in pixels (`1px`
//!   thin, `2px` medium, `3px` thick), and a `td { border: 1px solid #cccccc }` rule that draws its
//!   gridlines, which are not cell borders.
//! - LibreOffice Calc: presentational attributes (`bgcolor`, `align`, `valign`) and inline
//!   elements (`<b>`, `<i>`, `<u>`, `<font face color size>`).
//! - GridCraft's own copy: inline CSS as below, plus its exact styles in `data-gc-*`.
//!
//! [`apply`] folds a cell's declarations, in order, into a [`Style`].

use gridcraft_model::{BorderLine, BorderStyle, Color, HAlign, PatternType, Style, Underline, VAlign, VertAlign};

use crate::clip_html::Decl;

/// The declarations of a CSS block or `style` attribute, in order: lower-case property, value
/// without `!important`. Semicolons inside quotes or parentheses don't split.
pub(crate) fn declarations(css: &str) -> Vec<Decl> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut quote: Option<char> = None;
    let mut depth = 0u32;
    let mut escaped = false;
    let bytes_len = css.len();
    let mut push = |part: &str| {
        if let Some((k, v)) = part.split_once(':') {
            let k = k.trim().to_ascii_lowercase();
            let v = v.trim();
            let v = v.strip_suffix("!important").map_or(v, str::trim_end);
            if !k.is_empty() && !v.is_empty() {
                out.push((k, v.to_string()));
            }
        }
    };
    for (i, c) in css.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match (quote, c) {
            (_, '\\') => escaped = true,
            (Some(q), c) if c == q => quote = None,
            (Some(_), _) => {}
            (None, '"' | '\'') => quote = Some(c),
            (None, '(') => depth += 1,
            (None, ')') => depth = depth.saturating_sub(1),
            (None, ';') if depth == 0 => {
                push(css.get(start..i).unwrap_or_default());
                start = i + 1;
            }
            _ => {}
        }
    }
    push(css.get(start..bytes_len).unwrap_or_default());
    out
}

/// Where the declarations come from, for the few rules that differ by source.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Source {
    /// Google Sheets: its `td` rule's border is a gridline.
    pub sheets: bool,
}

/// Folds `decls` (in order: a later one wins) into `style`. `default_font` is the destination's
/// normal font: a pasted face equal to it keeps the cell on the theme's body font. Returns the
/// number format the declarations state (`mso-number-format`), unparsed by the style.
pub(crate) fn apply(style: &mut Style, decls: &[Decl], default_font: &str) -> Option<String> {
    let mut num_fmt = None;
    for (k, v) in decls {
        let v = v.as_str();
        match k.as_str() {
            "font-weight" => {
                let w = v.trim().to_ascii_lowercase();
                style.font.bold = match w.as_str() {
                    "bold" | "bolder" => true,
                    "normal" | "lighter" => false,
                    n => n.parse::<u32>().map_or(style.font.bold, |n| n >= 600),
                };
            }
            "font-style" => style.font.italic = matches!(v.trim().to_ascii_lowercase().as_str(), "italic" | "oblique"),
            "text-decoration" | "text-decoration-line" => {
                let v = v.to_ascii_lowercase();
                if v.contains("none") && !v.contains("underline") && !v.contains("line-through") {
                    style.font.underline = Underline::None;
                    style.font.strike = false;
                } else {
                    if v.contains("underline") {
                        style.font.underline = if v.contains("double") { Underline::Double } else { Underline::Single };
                    }
                    if v.contains("line-through") {
                        style.font.strike = true;
                    }
                }
            }
            "text-underline-style" => {
                style.font.underline = match v.trim().to_ascii_lowercase().as_str() {
                    "none" => Underline::None,
                    "double" => Underline::Double,
                    "single-accounting" => Underline::SingleAccounting,
                    "double-accounting" => Underline::DoubleAccounting,
                    _ => Underline::Single,
                };
            }
            "vertical-align" => match v.trim().to_ascii_lowercase().as_str() {
                "super" => style.font.vert = VertAlign::Superscript,
                "sub" => style.font.vert = VertAlign::Subscript,
                "top" => style.align.v = VAlign::Top,
                "middle" | "center" => style.align.v = VAlign::Center,
                "bottom" => style.align.v = VAlign::Bottom,
                "baseline" => style.font.vert = VertAlign::Baseline,
                _ => {}
            },
            "color" => {
                if let Some(c) = color(v) {
                    style.font.color = c.unwrap_or(Color::Auto);
                }
            }
            "font-family" => {
                let first = v.split(',').next().unwrap_or_default().trim().trim_matches(['"', '\'']).trim();
                if !first.is_empty() && !is_generic_family(first) {
                    if first.eq_ignore_ascii_case(default_font) {
                        style.font.name = default_font.to_string();
                        style.font.minor = true;
                    } else {
                        style.font.name = first.to_string();
                        style.font.minor = false;
                    }
                }
            }
            "font-size" => {
                if let Some(pt) = length_pt(v).filter(|pt| (1.0..=409.0).contains(pt)) {
                    // Excel's sizes go in half points.
                    style.font.size = ((pt * 2.0).round() / 2.0) as f32;
                }
            }
            "font" => {
                // Only the size part of the shorthand: `font: 7.0pt "Times New Roman"`.
                if let Some(pt) = v.split_whitespace().find_map(length_pt).filter(|pt| (1.0..=409.0).contains(pt)) {
                    style.font.size = ((pt * 2.0).round() / 2.0) as f32;
                }
            }
            "background" | "background-color" => {
                // `background: #FFFF00` or a shorthand with a colour in it.
                let c = color(v).or_else(|| v.split_whitespace().find_map(color));
                match c {
                    Some(Some(rgb)) => style.fill = gridcraft_model::Fill { pattern: PatternType::Solid, fg: rgb, bg: Color::Auto },
                    Some(None) => style.fill = gridcraft_model::Fill::default(),
                    None => {}
                }
            }
            "text-align" => {
                style.align.h = match v.trim().to_ascii_lowercase().as_str() {
                    "left" | "start" => HAlign::Left,
                    "right" | "end" => HAlign::Right,
                    "center" | "middle" => HAlign::Center,
                    "justify" => HAlign::Justify,
                    "center-across" | "centre-across" => HAlign::CenterAcross,
                    "fill" => HAlign::Fill,
                    "distributed" => HAlign::Distributed,
                    "general" => HAlign::General,
                    _ => style.align.h,
                };
            }
            "white-space" => match v.trim().to_ascii_lowercase().as_str() {
                "normal" | "pre-wrap" | "pre-line" | "break-spaces" => style.align.wrap = true,
                "nowrap" | "pre" => style.align.wrap = false,
                _ => {}
            },
            "mso-rotate" => {
                if let Ok(r) = v.trim().parse::<i16>() {
                    style.align.rotation = if r == 255 { 255 } else { r.clamp(-90, 90) };
                }
            }
            "mso-char-indent-count" => {
                if let Ok(n) = v.trim().parse::<f32>() {
                    style.align.indent = n.clamp(0.0, 250.0) as u8;
                }
            }
            "border" => {
                if let Some(line) = border(v) {
                    style.borders.left = line;
                    style.borders.right = line;
                    style.borders.top = line;
                    style.borders.bottom = line;
                }
            }
            "border-left" => style.borders.left = border(v).unwrap_or(style.borders.left),
            "border-right" => style.borders.right = border(v).unwrap_or(style.borders.right),
            "border-top" => style.borders.top = border(v).unwrap_or(style.borders.top),
            "border-bottom" => style.borders.bottom = border(v).unwrap_or(style.borders.bottom),
            "mso-number-format" => num_fmt = Some(office_number_format(v)),
            _ => {}
        }
    }
    num_fmt
}

/// The declarations of a cell in the order they apply: the table's font, `<th>`'s bold, the
/// page's rules for the cell, the cell's own `style`, then the inline elements around its text.
/// Google Sheets' `td { border: 1px solid #cccccc }` rule draws its gridlines, not cell borders,
/// so from Sheets the page rules' borders are left out (its real borders are inline).
pub(crate) fn cell_decls(table: &[Decl], cell: &crate::clip_html::RichCell, src: Source) -> Vec<Decl> {
    let inherited = table.iter().filter(|(k, _)| matches!(k.as_str(), "font-family" | "font-size" | "color" | "font-weight" | "font-style")).cloned();
    let header = cell.header.then(|| ("font-weight".to_string(), "bold".to_string()));
    let rules = cell.rules.iter().filter(|(k, _)| !(src.sheets && k.starts_with("border"))).cloned();
    inherited.chain(header).chain(rules).chain(cell.css.iter().cloned()).chain(cell.inner.iter().cloned()).collect()
}

/// CSS generic families say nothing about the face.
fn is_generic_family(f: &str) -> bool {
    matches!(f.to_ascii_lowercase().as_str(), "serif" | "sans-serif" | "monospace" | "cursive" | "fantasy" | "system-ui" | "inherit" | "initial")
}

/// A CSS length in points: `11pt`, `11.0pt`, `14px` (three quarters of a point each), `1em`
/// (as 12pt). `None` for anything else.
fn length_pt(v: &str) -> Option<f64> {
    let v = v.trim().to_ascii_lowercase();
    let (n, unit) = v
        .find(|c: char| c.is_ascii_alphabetic() || c == '%')
        .map_or((v.as_str(), ""), |i| (v.get(..i).unwrap_or_default(), v.get(i..).unwrap_or_default()));
    let n: f64 = n.trim().parse().ok().filter(|n: &f64| n.is_finite())?;
    match unit {
        "pt" => Some(n),
        "px" => Some(n * 0.75),
        "em" | "rem" => Some(n * 12.0),
        _ => None,
    }
}

/// A CSS colour: `Some(Some(colour))`, `Some(None)` for transparent or the system text colour
/// (automatic), `None` when it isn't a colour.
pub(crate) fn color(v: &str) -> Option<Option<Color>> {
    let v = v.trim().trim_matches(['"', '\'']).to_ascii_lowercase();
    if let Some(hex) = v.strip_prefix('#') {
        let hex = match hex.len() {
            3 => hex.chars().flat_map(|c| [c, c]).collect::<String>(),
            6 => hex.to_string(),
            8 => hex.get(..6)?.to_string(),
            _ => return None,
        };
        return u32::from_str_radix(&hex, 16).ok().map(|rgb| Some(Color::Rgb(rgb)));
    }
    if let Some(args) = v.strip_prefix("rgba(").or_else(|| v.strip_prefix("rgb(")).and_then(|a| a.strip_suffix(')')) {
        let parts: Vec<&str> = args.split([',', ' ', '/']).filter(|p| !p.is_empty()).collect();
        if parts.get(3).and_then(|a| a.trim().parse::<f64>().ok()) == Some(0.0) {
            return Some(None);
        }
        let mut rgb = [0u8; 3];
        for (slot, p) in rgb.iter_mut().zip(parts.iter()) {
            let p = p.trim();
            let n = match p.strip_suffix('%') {
                Some(pc) => pc.parse::<f64>().ok()? * 2.55,
                None => p.parse::<f64>().ok()?,
            };
            *slot = n.round().clamp(0.0, 255.0) as u8;
        }
        return Some(Some(Color::rgb(rgb[0], rgb[1], rgb[2])));
    }
    let rgb = match v.as_str() {
        "transparent" | "windowtext" | "auto" | "none" | "initial" | "inherit" => return Some(None),
        "black" => 0x000000,
        "white" => 0xFFFFFF,
        "red" => 0xFF0000,
        "lime" => 0x00FF00,
        "green" => 0x008000,
        "blue" => 0x0000FF,
        "yellow" => 0xFFFF00,
        "aqua" | "cyan" => 0x00FFFF,
        "fuchsia" | "magenta" => 0xFF00FF,
        "silver" => 0xC0C0C0,
        "gray" | "grey" => 0x808080,
        "maroon" => 0x800000,
        "olive" => 0x808000,
        "purple" => 0x800080,
        "teal" => 0x008080,
        "navy" => 0x000080,
        "orange" => 0xFFA500,
        _ => return None,
    };
    Some(Some(Color::Rgb(rgb)))
}

/// A CSS border shorthand (`.5pt solid windowtext`, `1px solid #000000`, `none`): its line, or
/// `None` when it doesn't read as one.
pub(crate) fn border(v: &str) -> Option<BorderLine> {
    let mut width: Option<(f64, bool)> = None; // (size, in pixels)
    let mut kind: Option<&str> = None;
    let mut col = Color::Auto;
    let lower = v.to_ascii_lowercase();
    for part in split_outside_parens(&lower) {
        match part {
            "none" | "hidden" => return Some(BorderLine::default()),
            "solid" | "dashed" | "dotted" | "double" | "hairline" | "groove" | "ridge" | "inset" | "outset" => kind = Some(part),
            "thin" => width = Some((0.5, false)),
            "medium" => width = Some((1.0, false)),
            "thick" => width = Some((1.5, false)),
            p if p.ends_with("px") => width = p.trim_end_matches("px").parse().ok().map(|n| (n, true)),
            p if p.ends_with("pt") => width = p.trim_end_matches("pt").parse().ok().map(|n| (n, false)),
            p => match color(p) {
                Some(Some(c)) => col = c,
                Some(None) if p == "transparent" => return Some(BorderLine::default()),
                _ => {}
            },
        }
    }
    let kind = kind?;
    let (w, px) = width.unwrap_or((0.5, false));
    if w <= 0.0 {
        return Some(BorderLine::default());
    }
    // Excel writes .5pt / 1.0pt / 1.5pt; browsers and Google Sheets 1px / 2px / 3px.
    let weight = if px {
        if w < 1.5 {
            1
        } else if w < 2.5 {
            2
        } else {
            3
        }
    } else if w < 0.8 {
        1
    } else if w < 1.3 {
        2
    } else {
        3
    };
    let style = match (kind, weight) {
        ("double", _) => BorderStyle::Double,
        ("hairline", _) => BorderStyle::Hair,
        ("dotted", _) => BorderStyle::Dotted,
        ("dashed", 1) => BorderStyle::Dashed,
        ("dashed", _) => BorderStyle::MediumDashed,
        (_, 1) => BorderStyle::Thin,
        (_, 2) => BorderStyle::Medium,
        _ => BorderStyle::Thick,
    };
    Some(BorderLine { style, color: col })
}

/// Splits on whitespace, keeping `rgb(0, 0, 0)` whole.
fn split_outside_parens(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut depth = 0u32;
    let mut start: Option<usize> = None;
    for (i, c) in s.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            c if c.is_whitespace() && depth == 0 => {
                if let Some(st) = start.take() {
                    out.extend(s.get(st..i));
                }
                continue;
            }
            _ => {}
        }
        if start.is_none() {
            start = Some(i);
        }
    }
    if let Some(st) = start {
        out.extend(s.get(st..));
    }
    out
}

/// An Excel `mso-number-format` value as a number format code: the CSS string unquoted and
/// unescaped (`"\#\,\#\#0\.00"` → `#,##0.00`, `\0022` → `"`), and Excel's named formats
/// ("Short Date", "Percent") as their codes.
pub(crate) fn office_number_format(v: &str) -> String {
    let v = v.trim();
    let v = v.strip_prefix('"').and_then(|x| x.strip_suffix('"')).or_else(|| v.strip_prefix('\'').and_then(|x| x.strip_suffix('\''))).unwrap_or(v);
    let code = css_unescape(v);
    match code.trim() {
        "General" | "General Number" | "" => "General".into(),
        "Standard" => "#,##0.00".into(),
        "Fixed" => "0.00".into(),
        "Percent" => "0.00%".into(),
        "Scientific" => "0.00E+00".into(),
        "Short Date" => "m/d/yyyy".into(),
        "Medium Date" => "d-mmm-yy".into(),
        "Long Date" => "dddd, mmmm d, yyyy".into(),
        "Short Time" => "h:mm".into(),
        "Medium Time" => "h:mm AM/PM".into(),
        "Long Time" => "h:mm:ss".into(),
        "General Date" => "m/d/yyyy h:mm".into(),
        "Currency" => "\"$\"#,##0.00".into(),
        _ => code,
    }
}

/// CSS string escapes: `\` and one to six hex digits (and one optional space) is that character;
/// `\` and anything else is that character.
fn css_unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        let mut hex = String::new();
        while hex.len() < 6 && chars.peek().is_some_and(char::is_ascii_hexdigit) {
            hex.extend(chars.next());
        }
        if hex.is_empty() {
            out.extend(chars.next());
        } else {
            if chars.peek() == Some(&' ') {
                chars.next();
            }
            out.extend(u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32));
        }
    }
    out
}

/// A LibreOffice `sdnum` attribute (`1033;0;#,##0.00`, the language, then the format code).
pub(crate) fn sdnum_format(v: &str) -> Option<String> {
    let mut parts = v.splitn(3, ';');
    let (_, _, code) = (parts.next()?, parts.next()?, parts.next()?);
    let code = code.trim();
    (!code.is_empty())
        .then(|| if code.eq_ignore_ascii_case("general") || code.eq_ignore_ascii_case("standard") { "General".into() } else { code.to_string() })
}

/// A Google Sheets value (`data-sheets-value`, JSON `{"1": type, "<type>": value}`): type 2 is
/// text, 3 a number, 4 a boolean (0 or 1).
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum SheetsValue {
    Text(String),
    Number(f64),
    Bool(bool),
}

pub(crate) fn sheets_value(json: &str) -> Option<SheetsValue> {
    let v: serde_json::Value = serde_json::from_str(json).ok()?;
    let ty = v.get("1")?.as_u64()?;
    match ty {
        2 => Some(SheetsValue::Text(v.get("2")?.as_str()?.to_string())),
        3 => v.get("3")?.as_f64().filter(|n| n.is_finite()).map(SheetsValue::Number),
        4 => Some(SheetsValue::Bool(v.get("4").and_then(|b| b.as_u64().map(|n| n != 0).or_else(|| b.as_bool()))?)),
        _ => None,
    }
}

/// A Google Sheets number format (`data-sheets-numberformat`, JSON with the code under `"2"`).
pub(crate) fn sheets_number_format(json: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(json).ok()?;
    v.get("2")?.as_str().filter(|s| !s.is_empty()).map(str::to_string)
}

/// An R1C1 formula (`=SUM(R[-2]C[0]:R[-1]C)`, Google Sheets' `data-sheets-formula`) as A1 text
/// seen from `at`. `None` when a reference falls off the sheet or a whole-row or whole-column
/// reference (`R[1]`, `C[2]`) is used, which the conversion doesn't handle.
pub(crate) fn r1c1_to_a1(formula: &str, at: gridcraft_core::CellRef) -> Option<String> {
    let chars: Vec<char> = formula.chars().collect();
    let mut out = String::with_capacity(formula.len());
    let mut i = 0;
    let mut in_str = false;
    while let Some(&c) = chars.get(i) {
        if in_str {
            out.push(c);
            if c == '"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        if c == '"' {
            in_str = true;
            out.push(c);
            i += 1;
            continue;
        }
        if c == '\'' {
            // A quoted sheet name: copy it whole.
            out.push(c);
            i += 1;
            while let Some(&q) = chars.get(i) {
                out.push(q);
                i += 1;
                if q == '\'' {
                    if chars.get(i) == Some(&'\'') {
                        out.push('\'');
                        i += 1;
                        continue;
                    }
                    break;
                }
            }
            continue;
        }
        let boundary = i == 0 || chars.get(i - 1).is_some_and(|p| !(p.is_alphanumeric() || *p == '_' || *p == '.'));
        if boundary
            && (c == 'R' || c == 'r')
            && let Some(found) = r1c1_cell(&chars[i..], at)
        {
            // A reference that would point off the sheet makes the formula unusable.
            let (cell, used) = found?;
            out.push_str(&cell);
            i += used;
            continue;
        }
        if boundary && (c == 'C' || c == 'c') && chars.get(i + 1).is_some_and(|n| *n == '[' || n.is_ascii_digit()) && ends_reference(&chars, i) {
            return None; // a whole column
        }
        out.push(c);
        i += 1;
    }
    Some(out)
}

/// Whether the run of reference characters starting at `i` ends where a reference ends (not in a
/// function name or a defined name).
fn ends_reference(chars: &[char], i: usize) -> bool {
    let mut j = i + 1;
    while chars.get(j).is_some_and(|c| c.is_ascii_digit() || matches!(c, '[' | ']' | '-' | '+')) {
        j += 1;
    }
    !chars.get(j).is_some_and(|c| c.is_alphanumeric() || *c == '_' || *c == '(' || *c == '.')
}

/// One R1C1 cell reference at the start of `s` (`R[-1]C[2]`, `RC`, `R2C3`, `R[1]C`), as A1 text
/// seen from `at`, and how many characters it took. `None` when `s` doesn't start with one;
/// `Some(None)` when it does but the cell would be off the sheet.
fn r1c1_cell(s: &[char], at: gridcraft_core::CellRef) -> Option<Option<(String, usize)>> {
    let mut i = 1;
    let row = part(s, &mut i, at.row)?;
    if !matches!(s.get(i), Some('C' | 'c')) {
        return None;
    }
    i += 1;
    let col = part(s, &mut i, at.col)?;
    if s.get(i).is_some_and(|c| c.is_alphanumeric() || *c == '_' || *c == '(' || *c == '.') {
        return None;
    }
    let (r, r_abs) = row;
    let (c, c_abs) = col;
    let (Ok(r), Ok(c)) = (u32::try_from(r), u32::try_from(c)) else { return Some(None) };
    if r >= gridcraft_core::MAX_ROWS || c >= gridcraft_core::MAX_COLS {
        return Some(None);
    }
    let cell = gridcraft_core::CellRef::new(r, c);
    let a1 = cell.a1();
    let letters: String = a1.chars().take_while(char::is_ascii_alphabetic).collect();
    let digits: String = a1.chars().skip_while(char::is_ascii_alphabetic).collect();
    Some(Some((format!("{}{letters}{}{digits}", if c_abs { "$" } else { "" }, if r_abs { "$" } else { "" }), i)))
}

/// One R1C1 part after its letter: `[n]` relative, a 1-based number absolute, nothing the same
/// row or column. The 0-based index (negative when off the sheet) and whether it is absolute.
fn part(s: &[char], i: &mut usize, base: u32) -> Option<(i64, bool)> {
    match s.get(*i) {
        Some('[') => {
            let start = *i + 1;
            let end = start + s.get(start..)?.iter().position(|c| *c == ']')?;
            let n: i64 = s.get(start..end)?.iter().collect::<String>().trim().parse().ok()?;
            *i = end + 1;
            Some((i64::from(base).saturating_add(n), false))
        }
        Some(d) if d.is_ascii_digit() => {
            let start = *i;
            while s.get(*i).is_some_and(char::is_ascii_digit) {
                *i += 1;
            }
            let n: i64 = s.get(start..*i)?.iter().collect::<String>().parse().ok()?;
            Some((n - 1, true))
        }
        _ => Some((i64::from(base), false)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gridcraft_core::CellRef;

    #[test]
    fn declarations_keep_quoted_semicolons_and_order() {
        let d = declarations(r#"mso-number-format:"0\.00\;\[Red\]0\.00"; color : #FF0000 !important;font-weight:700"#);
        assert_eq!(d.len(), 3);
        assert_eq!(d[1], ("color".to_string(), "#FF0000".to_string()));
        assert_eq!(office_number_format(&d[0].1), "0.00;[Red]0.00");
    }

    #[test]
    fn office_number_formats_unescape_and_name() {
        assert_eq!(office_number_format(r#""\#\,\#\#0\.00""#), "#,##0.00");
        assert_eq!(office_number_format(r#""\0022Rp\0022\#\,\#\#0""#), "\"Rp\"#,##0");
        assert_eq!(office_number_format("\"Short Date\""), "m/d/yyyy");
        assert_eq!(office_number_format("\"\\@\""), "@");
        assert_eq!(sdnum_format("1033;0;#,##0.00").as_deref(), Some("#,##0.00"));
        assert_eq!(sdnum_format("1033;1033;0.00;[RED]-0.00").as_deref(), Some("0.00;[RED]-0.00"));
    }

    #[test]
    fn borders_read_points_and_pixels_alike() {
        let thin = border(".5pt solid windowtext").unwrap();
        assert_eq!((thin.style, thin.color), (BorderStyle::Thin, Color::Auto));
        assert_eq!(border("1.0pt solid #FF0000").unwrap(), BorderLine { style: BorderStyle::Medium, color: Color::Rgb(0xFF0000) });
        assert_eq!(border("1px solid #000000").unwrap().style, BorderStyle::Thin);
        assert_eq!(border("2px solid rgb(0, 0, 255)").unwrap(), BorderLine { style: BorderStyle::Medium, color: Color::Rgb(0x0000FF) });
        assert_eq!(border("solid 3px #000").unwrap().style, BorderStyle::Thick);
        assert_eq!(border("2.0pt double black").unwrap().style, BorderStyle::Double);
        assert!(border("none").unwrap().is_none());
        assert!(border("1px solid transparent").unwrap().is_none());
        assert_eq!(border("inherit"), None);
    }

    #[test]
    fn colours_read_hex_rgb_and_names() {
        assert_eq!(color("#f00"), Some(Some(Color::Rgb(0xFF0000))));
        assert_eq!(color("rgb(255, 199, 206)"), Some(Some(Color::Rgb(0xFFC7CE))));
        assert_eq!(color("windowtext"), Some(None));
        assert_eq!(color("red"), Some(Some(Color::Rgb(0xFF0000))));
        assert_eq!(color("nonsense"), None);
    }

    #[test]
    fn r1c1_formulas_read_from_their_cell() {
        let at = CellRef::parse("C3").unwrap();
        assert_eq!(r1c1_to_a1("=2*R[0]C[-1]", at).as_deref(), Some("=2*B3"));
        assert_eq!(r1c1_to_a1("=SUM(R[-2]C:R[-1]C)", at).as_deref(), Some("=SUM(C1:C2)"));
        assert_eq!(r1c1_to_a1("=R1C1+RC[1]", at).as_deref(), Some("=$A$1+D3"));
        assert_eq!(r1c1_to_a1("=ROUND(R[0]C[-1],2)&\"RC\"", at).as_deref(), Some("=ROUND(B3,2)&\"RC\""));
        assert_eq!(r1c1_to_a1("='R1C1 data'!R[0]C[0]", at).as_deref(), Some("='R1C1 data'!C3"));
        assert_eq!(r1c1_to_a1("=R[-5]C", at), None, "off the sheet");
    }

    #[test]
    fn sheets_values_and_formats() {
        assert_eq!(sheets_value(r#"{"1":3,"3":1234.5}"#), Some(SheetsValue::Number(1234.5)));
        assert_eq!(sheets_value(r#"{"1":2,"2":"00123"}"#), Some(SheetsValue::Text("00123".into())));
        assert_eq!(sheets_value(r#"{"1":4,"4":0}"#), Some(SheetsValue::Bool(false)));
        assert_eq!(sheets_value("not json"), None);
        assert_eq!(sheets_number_format(r##"{"1":2,"2":"#,##0.00","3":1}"##).as_deref(), Some("#,##0.00"));
    }

    #[test]
    fn styles_fold_in_order() {
        let mut s = Style::default();
        let d = declarations(
            "font-weight:700;font-style:italic;text-decoration:underline;color:#9C0006;background:#FFC7CE;mso-pattern:black none;font-family:\"Courier New\", monospace;font-size:14.0pt;text-align:center;vertical-align:middle;white-space:normal;border-bottom:1.5pt solid black",
        );
        let nf = apply(&mut s, &d, "Calibri");
        assert_eq!(nf, None);
        assert!(s.font.bold && s.font.italic);
        assert_eq!(s.font.underline, Underline::Single);
        assert_eq!(s.font.color, Color::Rgb(0x9C0006));
        assert_eq!(s.fill.fg, Color::Rgb(0xFFC7CE));
        assert_eq!((s.font.name.as_str(), s.font.size, s.font.minor), ("Courier New", 14.0, false));
        assert_eq!((s.align.h, s.align.v, s.align.wrap), (HAlign::Center, VAlign::Center, true));
        assert_eq!(s.borders.bottom.style, BorderStyle::Thick);
        assert!(s.borders.top.is_none());
        // A later declaration wins, and the destination's own face stays the body font.
        apply(&mut s, &declarations("font-weight:400;font-family:Calibri"), "Calibri");
        assert!(!s.font.bold);
        assert!(s.font.minor);
    }
}
