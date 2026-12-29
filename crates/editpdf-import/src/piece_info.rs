//! ISO 32000 `/PieceInfo` reader for EditPDF structured round-trip metadata.
//!
//! When an EditPDF-saved PDF is reopened, `/PieceInfo /EditPDF /Private` on a
//! page dictionary stores authoritative [`TableNode`] and [`TextBlockNode`]
//! structures so logical tables, styles, and paragraphs survive save/reload
//! losslessly.

use editpdf_model::{
    BorderStyle, CellBorders, CellPadding, Color, NodeId, Paragraph, ReflowMode, SceneNode,
    TableCell, TableNode, TextBlockNode, TextRun, TextStyle,
};
use kurbo::{Affine, Rect};
use lopdf::{Dictionary, Document as LopdfDocument, Object};

const SUPPORTED_VERSION: i64 = 1;
const MAX_REF_DEPTH: usize = 8;

/// Reads EditPDF `/PieceInfo` metadata from the zero-based `page_index` of
/// `source_bytes`, reconstructing structured [`SceneNode`]s if present.
///
/// Returns `None` if the PDF cannot be parsed, the page has no `/PieceInfo`
/// entry for `EditPDF`, the schema version is unsupported, or no valid nodes
/// are present.
#[must_use]
pub fn read_page_piece_info(
    source_bytes: &[u8],
    password: Option<&str>,
    page_index: usize,
) -> Option<Vec<SceneNode>> {
    let doc = match password {
        Some(pw) => LopdfDocument::load_mem_with_options(
            source_bytes,
            lopdf::LoadOptions::with_password(pw),
        )
        .ok()?,
        None => LopdfDocument::load_mem(source_bytes).ok()?,
    };

    let page_num = u32::try_from(page_index + 1).ok()?;
    let pages = doc.get_pages();
    let &page_id = pages.get(&page_num)?;
    let page_dict = doc.get_dictionary(page_id).ok()?;

    let piece_info = dict_get_dict(&doc, page_dict, b"PieceInfo")?;
    let editpdf = dict_get_dict(&doc, piece_info, b"EditPDF")?;
    let private = dict_get_dict(&doc, editpdf, b"Private")?;

    let version = dict_get_i64(&doc, private, b"Version")?;
    if version != SUPPORTED_VERSION {
        tracing::debug!(
            version,
            expected = SUPPORTED_VERSION,
            "ignoring unsupported EditPDF PieceInfo version"
        );
        return None;
    }

    let raw_nodes = dict_get_array(&doc, private, b"Nodes")?;
    let mut next_id = 1_u64;
    let mut nodes = Vec::with_capacity(raw_nodes.len());

    for raw_node in raw_nodes {
        let Some(node_dict) = object_as_dict(&doc, raw_node) else {
            continue;
        };
        let Some(kind) = dict_get_name(&doc, node_dict, b"Kind") else {
            continue;
        };

        match kind {
            b"Table" => {
                if let Some(table) = parse_table_node(&doc, node_dict, &mut next_id) {
                    nodes.push(SceneNode::Table(table));
                }
            }
            b"TextBlock" => {
                if let Some(tb) = parse_text_block_node(&doc, node_dict, &mut next_id) {
                    nodes.push(SceneNode::TextBlock(tb));
                }
            }
            _ => {}
        }
    }

    if nodes.is_empty() { None } else { Some(nodes) }
}

fn alloc_id(next_id: &mut u64) -> NodeId {
    let id = NodeId(*next_id);
    *next_id += 1;
    id
}

fn parse_table_node(
    doc: &LopdfDocument,
    dict: &Dictionary,
    next_id: &mut u64,
) -> Option<TableNode> {
    let bounds = parse_bounds(doc, dict)?;
    let col_widths = dict_get_f64_array(doc, dict, b"ColWidths")?;
    let row_heights = dict_get_f64_array(doc, dict, b"RowHeights")?;
    let raw_rows = dict_get_array(doc, dict, b"Cells")?;

    let table_id = alloc_id(next_id);
    let mut cells = Vec::with_capacity(raw_rows.len());

    for (r, raw_row) in raw_rows.iter().enumerate() {
        let row_arr = object_as_array(doc, raw_row)?;
        let row_y0 = bounds.y0 + row_heights.iter().take(r).sum::<f64>();
        let row_h = row_heights.get(r).copied().unwrap_or(20.0);

        let mut row_cells = Vec::with_capacity(row_arr.len());
        for (c, raw_cell) in row_arr.iter().enumerate() {
            let cell_dict = object_as_dict(doc, raw_cell)?;
            let col_x0 = bounds.x0 + col_widths.iter().take(c).sum::<f64>();
            let col_w = col_widths.get(c).copied().unwrap_or(50.0);

            let text = dict_get_string(doc, cell_dict, b"Text").unwrap_or_default();
            let rowspan = dict_get_i64(doc, cell_dict, b"Rowspan")
                .and_then(|v| usize::try_from(v).ok())
                .filter(|&v| v >= 1)
                .unwrap_or(1);
            let colspan = dict_get_i64(doc, cell_dict, b"Colspan")
                .and_then(|v| usize::try_from(v).ok())
                .filter(|&v| v >= 1)
                .unwrap_or(1);
            let fill = dict_get_color(doc, cell_dict, b"Fill");
            let border_width = dict_get_f64(doc, cell_dict, b"BorderWidth").unwrap_or(1.0);

            let borders = if border_width > 0.0 {
                CellBorders::all(BorderStyle {
                    width: border_width,
                    color: Color::BLACK,
                })
            } else {
                CellBorders::default()
            };

            let cell_bounds = Rect::new(col_x0, row_y0, col_x0 + col_w, row_y0 + row_h);
            let paragraphs = text_to_paragraphs(&text, TextStyle::default());

            row_cells.push(TableCell {
                content: TextBlockNode {
                    id: alloc_id(next_id),
                    origin: None,
                    extra_origins: Vec::new(),
                    dirty: false,
                    bounds: cell_bounds,
                    transform: Affine::IDENTITY,
                    paragraphs,
                    reflow_mode: ReflowMode::AutoWrap,
                },
                rowspan,
                colspan,
                borders,
                fill,
                padding: CellPadding::default(),
            });
        }
        cells.push(row_cells);
    }

    Some(TableNode {
        id: table_id,
        origins: Vec::new(),
        dirty: false,
        bounds,
        col_widths,
        row_heights,
        cells,
    })
}

fn parse_text_block_node(
    doc: &LopdfDocument,
    dict: &Dictionary,
    next_id: &mut u64,
) -> Option<TextBlockNode> {
    let bounds = parse_bounds(doc, dict)?;
    let text = dict_get_string(doc, dict, b"Text").unwrap_or_default();
    let font_family = dict_get_string(doc, dict, b"FontFamily")
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| String::from("Helvetica"));
    let font_size = dict_get_f64(doc, dict, b"FontSize").unwrap_or(12.0) as f32;
    let bold = dict_get_bool(doc, dict, b"Bold").unwrap_or(false);
    let italic = dict_get_bool(doc, dict, b"Italic").unwrap_or(false);
    let underline = dict_get_bool(doc, dict, b"Underline").unwrap_or(false);
    let strikethrough = dict_get_bool(doc, dict, b"Strikethrough").unwrap_or(false);
    let letter_spacing = dict_get_f64(doc, dict, b"LetterSpacing").unwrap_or(0.0) as f32;
    let line_height = dict_get_f64(doc, dict, b"LineHeight").unwrap_or(1.2) as f32;
    let alignment = match dict_get_string(doc, dict, b"Alignment").as_deref() {
        Some("Center") => editpdf_model::TextAlign::Center,
        Some("Right") => editpdf_model::TextAlign::Right,
        Some("Justify") => editpdf_model::TextAlign::Justify,
        _ => editpdf_model::TextAlign::Left,
    };
    let color = dict_get_color(doc, dict, b"Color").unwrap_or(Color::BLACK);

    let style = TextStyle {
        font_family,
        font_size,
        bold,
        italic,
        underline,
        strikethrough,
        color,
        letter_spacing,
        ..TextStyle::default()
    };

    let mut paragraphs = text_to_paragraphs(&text, style);
    for p in &mut paragraphs {
        p.alignment = alignment;
        p.line_height = line_height.max(0.8);
    }

    Some(TextBlockNode {
        id: alloc_id(next_id),
        origin: None,
        extra_origins: Vec::new(),
        dirty: false,
        bounds,
        transform: Affine::IDENTITY,
        paragraphs,
        reflow_mode: ReflowMode::AutoWrap,
    })
}

fn text_to_paragraphs(text: &str, style: TextStyle) -> Vec<Paragraph> {
    text.split('\n')
        .map(|line| {
            let runs = if line.is_empty() {
                Vec::new()
            } else {
                vec![TextRun {
                    text: line.to_owned(),
                    style: style.clone(),
                }]
            };
            Paragraph {
                runs,
                ..Paragraph::default()
            }
        })
        .collect()
}

fn parse_bounds(doc: &LopdfDocument, dict: &Dictionary) -> Option<Rect> {
    let arr = dict_get_f64_array(doc, dict, b"Bounds")?;
    if arr.len() < 4 {
        return None;
    }
    Some(Rect::new(arr[0], arr[1], arr[2], arr[3]))
}

fn resolve<'a>(doc: &'a LopdfDocument, mut obj: &'a Object) -> Option<&'a Object> {
    for _ in 0..MAX_REF_DEPTH {
        match obj {
            Object::Reference(id) => {
                obj = doc.get_object(*id).ok()?;
            }
            other => return Some(other),
        }
    }
    None
}

fn object_as_dict<'a>(doc: &'a LopdfDocument, obj: &'a Object) -> Option<&'a Dictionary> {
    match resolve(doc, obj)? {
        Object::Dictionary(d) => Some(d),
        _ => None,
    }
}

fn object_as_array<'a>(doc: &'a LopdfDocument, obj: &'a Object) -> Option<&'a [Object]> {
    match resolve(doc, obj)? {
        Object::Array(a) => Some(a.as_slice()),
        _ => None,
    }
}

fn object_as_f64(doc: &LopdfDocument, obj: &Object) -> Option<f64> {
    match resolve(doc, obj)? {
        Object::Real(v) => Some(f64::from(*v)),
        Object::Integer(v) => Some(*v as f64),
        _ => None,
    }
}

fn object_as_i64(doc: &LopdfDocument, obj: &Object) -> Option<i64> {
    match resolve(doc, obj)? {
        Object::Integer(v) => Some(*v),
        _ => None,
    }
}

fn object_as_bool(doc: &LopdfDocument, obj: &Object) -> Option<bool> {
    match resolve(doc, obj)? {
        Object::Boolean(b) => Some(*b),
        _ => None,
    }
}

fn object_as_name<'a>(doc: &'a LopdfDocument, obj: &'a Object) -> Option<&'a [u8]> {
    match resolve(doc, obj)? {
        Object::Name(n) => Some(n.as_slice()),
        _ => None,
    }
}

fn object_as_string(doc: &LopdfDocument, obj: &Object) -> Option<String> {
    match resolve(doc, obj)? {
        Object::String(bytes, _) => {
            if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
                let units: Vec<u16> = rest
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|c| u16::from_be_bytes(*c))
                    .collect();
                Some(String::from_utf16_lossy(&units))
            } else if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
                let units: Vec<u16> = rest
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|c| u16::from_le_bytes(*c))
                    .collect();
                Some(String::from_utf16_lossy(&units))
            } else {
                Some(String::from_utf8_lossy(bytes).into_owned())
            }
        }
        _ => None,
    }
}

fn dict_get_dict<'a>(
    doc: &'a LopdfDocument,
    dict: &'a Dictionary,
    key: &[u8],
) -> Option<&'a Dictionary> {
    dict.get(key).ok().and_then(|o| object_as_dict(doc, o))
}

fn dict_get_array<'a>(
    doc: &'a LopdfDocument,
    dict: &'a Dictionary,
    key: &[u8],
) -> Option<&'a [Object]> {
    dict.get(key).ok().and_then(|o| object_as_array(doc, o))
}

fn dict_get_f64(doc: &LopdfDocument, dict: &Dictionary, key: &[u8]) -> Option<f64> {
    dict.get(key).ok().and_then(|o| object_as_f64(doc, o))
}

fn dict_get_i64(doc: &LopdfDocument, dict: &Dictionary, key: &[u8]) -> Option<i64> {
    dict.get(key).ok().and_then(|o| object_as_i64(doc, o))
}

fn dict_get_bool(doc: &LopdfDocument, dict: &Dictionary, key: &[u8]) -> Option<bool> {
    dict.get(key).ok().and_then(|o| object_as_bool(doc, o))
}

fn dict_get_name<'a>(doc: &'a LopdfDocument, dict: &'a Dictionary, key: &[u8]) -> Option<&'a [u8]> {
    dict.get(key).ok().and_then(|o| object_as_name(doc, o))
}

fn dict_get_string(doc: &LopdfDocument, dict: &Dictionary, key: &[u8]) -> Option<String> {
    dict.get(key).ok().and_then(|o| object_as_string(doc, o))
}

fn dict_get_f64_array(doc: &LopdfDocument, dict: &Dictionary, key: &[u8]) -> Option<Vec<f64>> {
    let arr = dict_get_array(doc, dict, key)?;
    arr.iter().map(|o| object_as_f64(doc, o)).collect()
}

fn dict_get_color(doc: &LopdfDocument, dict: &Dictionary, key: &[u8]) -> Option<Color> {
    let arr = dict_get_array(doc, dict, key)?;
    if arr.len() < 4 {
        return None;
    }
    let to_u8 = |o: &Object| -> Option<u8> {
        let v = object_as_i64(doc, o)?;
        Some(v.clamp(0, 255) as u8)
    };
    Some(Color::rgba(
        to_u8(&arr[0])?,
        to_u8(&arr[1])?,
        to_u8(&arr[2])?,
        to_u8(&arr[3])?,
    ))
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use editpdf_model::{Color, SceneNode};
    use kurbo::Rect;
    use lopdf::{Document as LopdfDocument, Object, dictionary};

    use super::*;

    fn paragraph_texts(paragraphs: &[Paragraph]) -> Vec<String> {
        paragraphs
            .iter()
            .map(|p| p.runs.iter().map(|r| r.text.as_str()).collect::<String>())
            .collect()
    }

    #[test]
    fn reads_table_and_text_block_from_piece_info() {
        let mut pdf = LopdfDocument::with_version("1.5");
        let pages_id = pdf.new_object_id();

        let table_node = Object::Dictionary(dictionary! {
            "Kind" => Object::Name(b"Table".to_vec()),
            "Bounds" => vec![
                Object::Real(50.0),
                Object::Real(100.0),
                Object::Real(250.0),
                Object::Real(160.0),
            ],
            "ColWidths" => vec![Object::Real(100.0), Object::Real(100.0)],
            "RowHeights" => vec![Object::Real(30.0), Object::Real(30.0)],
            "Cells" => vec![
                Object::Array(vec![
                    Object::Dictionary(dictionary! {
                        "Text" => Object::string_literal("Header 1"),
                        "Rowspan" => 1_i64,
                        "Colspan" => 1_i64,
                        "Fill" => vec![230_i64.into(), 230_i64.into(), 230_i64.into(), 255_i64.into()],
                        "BorderWidth" => Object::Real(1.5),
                    }),
                    Object::Dictionary(dictionary! {
                        "Text" => Object::string_literal("Header 2"),
                        "Rowspan" => 1_i64,
                        "Colspan" => 1_i64,
                        "BorderWidth" => Object::Real(1.5),
                    }),
                ]),
                Object::Array(vec![
                    Object::Dictionary(dictionary! {
                        "Text" => Object::string_literal("Line A\nLine B"),
                        "Rowspan" => 1_i64,
                        "Colspan" => 1_i64,
                    }),
                    Object::Dictionary(dictionary! {
                        "Text" => Object::string_literal("Value 2"),
                        "Rowspan" => 1_i64,
                        "Colspan" => 1_i64,
                    }),
                ]),
            ],
        });

        let text_node = Object::Dictionary(dictionary! {
            "Kind" => Object::Name(b"TextBlock".to_vec()),
            "Bounds" => vec![
                Object::Real(72.0),
                Object::Real(200.0),
                Object::Real(320.0),
                Object::Real(240.0),
            ],
            "Text" => Object::string_literal("First paragraph\nSecond paragraph"),
            "FontSize" => Object::Real(14.0),
            "Bold" => Object::Boolean(true),
            "Italic" => Object::Boolean(true),
            "Underline" => Object::Boolean(true),
            "Color" => vec![10_i64.into(), 20_i64.into(), 30_i64.into(), 255_i64.into()],
        });

        let piece_info = dictionary! {
            "EditPDF" => dictionary! {
                "LastModified" => Object::string_literal("D:20261229000000Z"),
                "Private" => dictionary! {
                    "Version" => 1_i64,
                    "Nodes" => vec![table_node, text_node],
                },
            },
        };

        let page_id = pdf.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "PieceInfo" => piece_info,
        });

        pdf.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![Object::Reference(page_id)],
                "Count" => 1_i64,
            }),
        );

        let catalog_id = pdf.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        pdf.trailer.set("Root", catalog_id);

        let mut bytes = Vec::new();
        pdf.save_to(&mut bytes).expect("save in-memory PDF");

        let restored =
            read_page_piece_info(&bytes, None, 0).expect("expected PieceInfo nodes to be restored");
        assert_eq!(restored.len(), 2);

        // Verify TableNode
        let SceneNode::Table(table) = &restored[0] else {
            panic!("expected first node to be Table");
        };
        assert_eq!(table.bounds, Rect::new(50.0, 100.0, 250.0, 160.0));
        assert_eq!(table.col_widths, vec![100.0, 100.0]);
        assert_eq!(table.row_heights, vec![30.0, 30.0]);
        assert_eq!(table.cells.len(), 2);
        assert_eq!(table.cells[0].len(), 2);

        let c00 = &table.cells[0][0];
        assert_eq!(paragraph_texts(&c00.content.paragraphs), vec!["Header 1"]);
        assert_eq!(c00.fill, Some(Color::rgba(230, 230, 230, 255)));
        assert_eq!(c00.borders.top.as_ref().map(|b| b.width), Some(1.5));

        let c10 = &table.cells[1][0];
        assert_eq!(
            paragraph_texts(&c10.content.paragraphs),
            vec!["Line A", "Line B"]
        );
        assert_eq!(c10.borders.top.as_ref().map(|b| b.width), Some(1.0));

        // Verify TextBlockNode
        let SceneNode::TextBlock(tb) = &restored[1] else {
            panic!("expected second node to be TextBlock");
        };
        assert_eq!(tb.bounds, Rect::new(72.0, 200.0, 320.0, 240.0));
        assert_eq!(
            paragraph_texts(&tb.paragraphs),
            vec!["First paragraph", "Second paragraph"]
        );
        let style = &tb.paragraphs[0].runs[0].style;
        assert!((style.font_size - 14.0).abs() < 1e-6);
        assert!(style.bold);
        assert!(style.italic);
        assert!(style.underline);
        assert_eq!(style.color, Color::rgba(10, 20, 30, 255));

        // Verify all assigned NodeIds are unique
        let mut ids = HashSet::new();
        assert!(ids.insert(table.id));
        for row in &table.cells {
            for cell in row {
                assert!(ids.insert(cell.content.id));
            }
        }
        assert!(ids.insert(tb.id));
    }
}
