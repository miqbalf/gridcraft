//! A paste with the source's formatting while editing live: every peer ends with the same values
//! and formatting, and what live editing doesn't share yet (merged areas) is left out and named.

use gridcraft_core::{CellRef, Value};
use gridcraft_live::Ran;
use gridcraft_model::{Color, Style};
use serde_json::json;

use crate::support::{Room, a1, diff};

/// A table as Google Sheets puts it on the clipboard (shape from iter.ca/post/docs-html/, our own
/// contents): a bold filled header with a bottom border, a number with a format, an R1C1 formula
/// and a merged cell.
const TEXT: &str = "Plot\tTrees\tDouble\nNorth\t1,234.50\t2469\nMerged note\t\tFALSE";
const HTML: &str = r##"<meta charset='utf-8'><google-sheets-html-origin><style type="text/css"><!--td {border: 1px solid #cccccc;}--></style><table style="font-size:10pt;font-family:Arial;border-collapse:collapse" data-sheets-root="1"><tbody><tr><td style="background-color:#d9ead3;font-weight:bold;border-bottom:1px solid #000000;">Plot</td><td style="background-color:#d9ead3;font-weight:bold;border-bottom:1px solid #000000;">Trees</td><td style="background-color:#d9ead3;font-weight:bold;border-bottom:1px solid #000000;">Double</td></tr><tr><td>North</td><td style="text-align:right;" data-sheets-value="{&quot;1&quot;:3,&quot;3&quot;:1234.5}" data-sheets-numberformat="{&quot;1&quot;:2,&quot;2&quot;:&quot;#,##0.00&quot;,&quot;3&quot;:1}">1,234.50</td><td style="color:#ff0000;" data-sheets-value="{&quot;1&quot;:3,&quot;3&quot;:2469}" data-sheets-formula="=2*R[0]C[-1]">2469</td></tr><tr><td style="font-style:italic;" colspan="2">Merged note</td><td data-sheets-value="{&quot;1&quot;:4,&quot;4&quot;:0}">FALSE</td></tr></tbody></table>"##;

fn style(room: &Room, i: usize, cell: &str) -> Style {
    let wb = room.wb(i);
    wb.styles.get(wb.sheet(0).unwrap().style_id(a1(cell))).clone()
}

fn value(room: &Room, i: usize, cell: &str) -> Value {
    room.wb(i).sheet(0).unwrap().value(a1(cell))
}

fn same_everywhere(room: &Room) {
    let f0 = room.finger(0);
    for i in 1..room.peers.len() {
        assert_eq!(f0, room.finger(i), "peers 0 and {i} differ:\n{}", diff(&f0, &room.finger(i)));
    }
}

#[test]
fn a_formatted_paste_reaches_every_peer() {
    let mut room = Room::new(2);
    let Ok(Ran::Done(r)) = room.run(0, "edit.paste", json!({"at": "H20", "text": TEXT, "html": HTML})) else { panic!("the paste runs") };
    room.settle();
    assert!(r["dropped"].as_array().is_some_and(|d| d.iter().any(|x| x == "merged cells")), "{r}");
    same_everywhere(&room);
    for i in 0..2 {
        assert!(style(&room, i, "H20").font.bold, "peer {i}");
        assert_eq!(style(&room, i, "H20").fill.fg, Color::Rgb(0xD9EAD3), "peer {i}");
        assert!(!style(&room, i, "H20").borders.bottom.is_none(), "peer {i}");
        assert_eq!(style(&room, i, "J21").font.color, Color::Rgb(0xFF0000), "peer {i}");
        assert_eq!(value(&room, i, "J21"), Value::Number(2469.0), "peer {i}");
        assert!(room.wb(i).sheet(0).unwrap().merges.iter().all(|m| !m.contains(CellRef::parse("H22").unwrap())), "peer {i}");
    }

    // Paste Options: the other choice and its undo converge too.
    let Ok(Ran::Done(_)) = room.run(0, "edit.pasteOptions", json!({"as": "values"})) else { panic!("values only") };
    room.settle();
    same_everywhere(&room);
    for i in 0..2 {
        assert!(!style(&room, i, "H20").font.bold, "peer {i}");
        assert_eq!(value(&room, i, "I21"), Value::Number(1234.5), "peer {i}");
    }
    room.run(0, "edit.undo", json!({})).unwrap();
    room.settle();
    same_everywhere(&room);
    for i in 0..2 {
        assert!(style(&room, i, "H20").font.bold, "peer {i}: back to the formatted paste");
    }
}
