use editpdf_model::{Color, Page, SceneNode, TableNode, TextBlockNode};
use lopdf::{Dictionary, Document as LopdfDocument, Object, ObjectId, StringFormat, dictionary};

use crate::error::ExportError;

/// Writes the ISO 32000 `/PieceInfo` dictionary for `EditPDF` onto `page_obj_id`.
///
/// Only modifies `/PieceInfo` when `page` contains at least one [`TableNode`] or dirty
/// [`TextBlockNode`]. Any existing foreign application entries inside `/PieceInfo` are
/// preserved untouched.
pub fn write_page_piece_info(
    lopdf_doc: &mut LopdfDocument,
    page_obj_id: ObjectId,
    page: &Page,
) -> Result<(), ExportError> {
    let mut node_dicts = Vec::new();
    collect_piece_info_nodes(&page.nodes, &mut node_dicts);

    if node_dicts.is_empty() {
        return Ok(());
    }

    let private_dict = dictionary! {
        "Version" => Object::Integer(1),
        "Nodes" => Object::Array(node_dicts),
    };

    let editpdf_dict = dictionary! {
        "LastModified" => Object::String(b"D:20261229000000Z".to_vec(), StringFormat::Literal),
        "Private" => Object::Dictionary(private_dict),
    };

    // Resolve whether /PieceInfo on the page dictionary is an indirect reference or inline dict.
    let piece_info_ref: Option<ObjectId> = {
        let page_dict = lopdf_doc.get_dictionary(page_obj_id).map_err(|err| {
            ExportError::PatchFailed(format!(
                "failed to access page dictionary for /PieceInfo: {err}"
            ))
        })?;
        match page_dict.get(b"PieceInfo") {
            Ok(Object::Reference(id)) => Some(*id),
            _ => None,
        }
    };

    if let Some(mut ref_id) = piece_info_ref {
        while let Ok(Object::Reference(next_id)) = lopdf_doc.get_object(ref_id) {
            ref_id = *next_id;
        }
        let piece_info_dict = lopdf_doc.get_dictionary_mut(ref_id).map_err(|err| {
            ExportError::PatchFailed(format!(
                "failed to resolve indirect /PieceInfo dictionary: {err}"
            ))
        })?;
        piece_info_dict.set("EditPDF", Object::Dictionary(editpdf_dict));
    } else {
        let page_dict = lopdf_doc.get_dictionary_mut(page_obj_id).map_err(|err| {
            ExportError::PatchFailed(format!(
                "failed to mutate page dictionary for /PieceInfo: {err}"
            ))
        })?;
        if let Ok(existing) = page_dict
            .get_mut(b"PieceInfo")
            .and_then(Object::as_dict_mut)
        {
            existing.set("EditPDF", Object::Dictionary(editpdf_dict));
        } else {
            let mut piece_info_dict = Dictionary::new();
            piece_info_dict.set("EditPDF", Object::Dictionary(editpdf_dict));
            page_dict.set("PieceInfo", Object::Dictionary(piece_info_dict));
        }
    }

    Ok(())
}

/// Returns `true` if `page` has at least one node eligible for `/PieceInfo` serialization.
pub(crate) fn page_has_piece_info_nodes(page: &Page) -> bool {
    nodes_have_piece_info(&page.nodes)
}

fn nodes_have_piece_info(nodes: &[SceneNode]) -> bool {
    nodes.iter().any(|node| match node {
        SceneNode::Table(_) => true,
        SceneNode::TextBlock(tb) => tb.dirty,
        SceneNode::Group(group) => nodes_have_piece_info(&group.children),
        _ => false,
    })
}

fn collect_piece_info_nodes(nodes: &[SceneNode], out: &mut Vec<Object>) {
    for node in nodes {
        match node {
            SceneNode::Table(table) => {
                out.push(Object::Dictionary(serialize_table_piece_info(table)));
            }
            SceneNode::TextBlock(tb) if tb.dirty => {
                out.push(Object::Dictionary(serialize_text_block_piece_info(tb)));
            }
            SceneNode::Group(group) => {
                collect_piece_info_nodes(&group.children, out);
            }
            _ => {}
        }
    }
}

fn serialize_table_piece_info(table: &TableNode) -> Dictionary {
    let bounds = vec![
        Object::Real(table.bounds.x0 as f32),
        Object::Real(table.bounds.y0 as f32),
        Object::Real(table.bounds.x1 as f32),
        Object::Real(table.bounds.y1 as f32),
    ];

    let col_widths: Vec<Object> = table
        .col_widths
        .iter()
        .map(|&w| Object::Real(w as f32))
        .collect();

    let row_heights: Vec<Object> = table
        .row_heights
        .iter()
        .map(|&h| Object::Real(h as f32))
        .collect();

    let cells: Vec<Object> = table
        .cells
        .iter()
        .map(|row| {
            let row_cells: Vec<Object> = row
                .iter()
                .map(|cell| {
                    let text = extract_plain_text(&cell.content);
                    let border_width = cell
                        .borders
                        .top
                        .as_ref()
                        .or(cell.borders.right.as_ref())
                        .or(cell.borders.bottom.as_ref())
                        .or(cell.borders.left.as_ref())
                        .map_or(0.0_f32, |b| b.width as f32);

                    let mut cell_dict = dictionary! {
                        "Text" => Object::String(text.into_bytes(), StringFormat::Literal),
                        "Rowspan" => Object::Integer(cell.rowspan as i64),
                        "Colspan" => Object::Integer(cell.colspan as i64),
                        "BorderWidth" => Object::Real(border_width),
                    };

                    if let Some(fill) = cell.fill {
                        cell_dict.set("Fill", color_to_array(fill));
                    }

                    Object::Dictionary(cell_dict)
                })
                .collect();
            Object::Array(row_cells)
        })
        .collect();

    dictionary! {
        "Kind" => Object::Name(b"Table".to_vec()),
        "Bounds" => Object::Array(bounds),
        "ColWidths" => Object::Array(col_widths),
        "RowHeights" => Object::Array(row_heights),
        "Cells" => Object::Array(cells),
    }
}

fn serialize_text_block_piece_info(tb: &TextBlockNode) -> Dictionary {
    let page_bounds = tb.transform.transform_rect_bbox(tb.bounds);
    let bounds = vec![
        Object::Real(page_bounds.x0 as f32),
        Object::Real(page_bounds.y0 as f32),
        Object::Real(page_bounds.x1 as f32),
        Object::Real(page_bounds.y1 as f32),
    ];

    let text = extract_plain_text(tb);
    let first_style = tb
        .paragraphs
        .iter()
        .flat_map(|p| p.runs.iter())
        .next()
        .map(|r| &r.style);

    let font_family = first_style
        .map(|s| s.font_family.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("Helvetica");
    let font_size = first_style.map_or(12.0_f32, |s| s.font_size);
    let bold = first_style.is_some_and(|s| s.bold);
    let italic = first_style.is_some_and(|s| s.italic);
    let underline = first_style.is_some_and(|s| s.underline);
    let strikethrough = first_style.is_some_and(|s| s.strikethrough);
    let letter_spacing = first_style.map_or(0.0_f32, |s| s.letter_spacing);
    let color = first_style.map_or(Color::BLACK, |s| s.color);
    let first_para = tb.paragraphs.first();
    let line_height = first_para.map_or(1.2_f32, |p| p.line_height);
    let alignment = match first_para.map_or(editpdf_model::TextAlign::Left, |p| p.alignment) {
        editpdf_model::TextAlign::Left => "Left",
        editpdf_model::TextAlign::Center => "Center",
        editpdf_model::TextAlign::Right => "Right",
        editpdf_model::TextAlign::Justify => "Justify",
    };

    dictionary! {
        "Kind" => Object::Name(b"TextBlock".to_vec()),
        "Bounds" => Object::Array(bounds),
        "Text" => Object::String(text.into_bytes(), StringFormat::Literal),
        "FontFamily" => Object::String(font_family.as_bytes().to_vec(), StringFormat::Literal),
        "FontSize" => Object::Real(font_size),
        "Bold" => Object::Boolean(bold),
        "Italic" => Object::Boolean(italic),
        "Underline" => Object::Boolean(underline),
        "Strikethrough" => Object::Boolean(strikethrough),
        "LetterSpacing" => Object::Real(letter_spacing),
        "LineHeight" => Object::Real(line_height),
        "Alignment" => Object::String(alignment.as_bytes().to_vec(), StringFormat::Literal),
        "Color" => color_to_array(color),
    }
}

fn extract_plain_text(tb: &TextBlockNode) -> String {
    tb.paragraphs
        .iter()
        .map(|p| p.runs.iter().map(|r| r.text.as_str()).collect::<String>())
        .collect::<Vec<String>>()
        .join("\n")
}

fn color_to_array(color: Color) -> Object {
    Object::Array(vec![
        Object::Integer(i64::from(color.r)),
        Object::Integer(i64::from(color.g)),
        Object::Integer(i64::from(color.b)),
        Object::Integer(i64::from(color.a)),
    ])
}
