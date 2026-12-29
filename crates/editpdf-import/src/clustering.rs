//! Layout clustering for extracted PDF text fragments.
//!
//! Converts raw per-run [`TextBlockNode`] fragments emitted by
//! [`crate::SceneGraphBuilderDevice`] into coherent lines and multi-line
//! paragraphs while preserving all non-text scene nodes untouched.

use editpdf_model::{Paragraph, ReflowMode, SceneNode, TextBlockNode, TextRun};
use kurbo::{Affine, Rect};

const MIN_FONT_SIZE: f64 = 4.0;
const DEFAULT_FONT_SIZE: f64 = 12.0;
const LINE_BASELINE_TOLERANCE_RATIO: f64 = 0.35;
const LINE_MAX_GAP_RATIO: f64 = 2.5;
const LINE_SPACE_GAP_RATIO: f64 = 0.22;
const LINE_MAX_FONT_SIZE_RATIO: f64 = 1.6;
const PARA_MAX_BASELINE_GAP_RATIO: f64 = 1.85;
const PARA_MAX_EDGE_GAP_RATIO: f64 = 0.9;
const PARA_MIN_VERTICAL_OVERLAP_RATIO: f64 = 0.1;
const PARA_BREAK_GAP_RATIO: f64 = 1.35;
const PARA_COLUMN_ALIGN_TOLERANCE_RATIO: f64 = 1.5;
const PARA_MAX_FONT_SIZE_RATIO: f64 = 1.35;

/// Clusters raw [`SceneNode::TextBlock`] fragments on a page into merged lines
/// and paragraphs.
///
/// All non-text nodes (`Image`, `VectorPath`, `Table`, `Group`) are preserved
/// untouched in their original relative z-order.
pub fn cluster_page_nodes(nodes: &mut Vec<SceneNode>) {
    let mut non_text = Vec::with_capacity(nodes.len());
    let mut text_fragments = Vec::new();

    for node in nodes.drain(..) {
        match node {
            SceneNode::TextBlock(tb) => text_fragments.push(normalize_text_block(tb)),
            other => non_text.push(other),
        }
    }

    if text_fragments.is_empty() {
        *nodes = non_text;
        return;
    }

    let lines = cluster_fragments_into_lines(text_fragments);
    let paragraphs = cluster_lines_into_paragraphs(lines);

    *nodes = non_text;
    nodes.extend(paragraphs.into_iter().map(SceneNode::TextBlock));
}

#[derive(Debug)]
struct NormalizedFragment {
    node: TextBlockNode,
    font_size: f64,
    center_y: f64,
}

fn normalize_text_block(mut node: TextBlockNode) -> NormalizedFragment {
    let page_bounds = node.transform.transform_rect_bbox(node.bounds);
    node.bounds = page_bounds;
    node.transform = Affine::IDENTITY;

    let font_size = extract_font_size(&node);
    let center_y = 0.5 * (page_bounds.y0 + page_bounds.y1);

    NormalizedFragment {
        node,
        font_size,
        center_y,
    }
}

fn extract_font_size(node: &TextBlockNode) -> f64 {
    node.paragraphs
        .iter()
        .flat_map(|p| p.runs.iter())
        .next()
        .map_or(DEFAULT_FONT_SIZE, |run| {
            f64::from(run.style.font_size).max(MIN_FONT_SIZE)
        })
}

fn font_sizes_compatible(a: f64, b: f64, max_ratio: f64) -> bool {
    let min_fs = a.min(b).max(MIN_FONT_SIZE);
    let max_fs = a.max(b).max(MIN_FONT_SIZE);
    (max_fs / min_fs) <= max_ratio
}

fn rect_center_x(rect: Rect) -> f64 {
    0.5 * (rect.x0 + rect.x1)
}

/// Step 1: Groups single-line text fragments into baseline-aligned horizontal lines.
fn cluster_fragments_into_lines(mut fragments: Vec<NormalizedFragment>) -> Vec<NormalizedFragment> {
    fragments.sort_by(|a, b| {
        a.center_y
            .total_cmp(&b.center_y)
            .then_with(|| a.node.bounds.x0.total_cmp(&b.node.bounds.x0))
    });

    struct BaselineBucket {
        center_y: f64,
        font_size: f64,
        items: Vec<NormalizedFragment>,
    }

    let mut buckets: Vec<BaselineBucket> = Vec::new();

    for frag in fragments {
        let target_bucket = buckets.iter_mut().rev().find(|bucket| {
            let ref_fs = bucket.font_size.min(frag.font_size);
            (frag.center_y - bucket.center_y).abs() <= LINE_BASELINE_TOLERANCE_RATIO * ref_fs
                && font_sizes_compatible(bucket.font_size, frag.font_size, LINE_MAX_FONT_SIZE_RATIO)
        });

        if let Some(bucket) = target_bucket {
            let count = bucket.items.len() as f64;
            bucket.center_y = (bucket.center_y * count + frag.center_y) / (count + 1.0);
            bucket.items.push(frag);
        } else {
            buckets.push(BaselineBucket {
                center_y: frag.center_y,
                font_size: frag.font_size,
                items: vec![frag],
            });
        }
    }

    let mut merged_lines = Vec::new();

    for mut bucket in buckets {
        bucket
            .items
            .sort_by(|a, b| a.node.bounds.x0.total_cmp(&b.node.bounds.x0));

        let mut iter = bucket.items.into_iter();
        let Some(mut current) = iter.next() else {
            continue;
        };

        for next in iter {
            let ref_fs = current.font_size.min(next.font_size);
            let gap = next.node.bounds.x0 - current.node.bounds.x1;

            if gap <= LINE_MAX_GAP_RATIO * ref_fs
                && font_sizes_compatible(
                    current.font_size,
                    next.font_size,
                    LINE_MAX_FONT_SIZE_RATIO,
                )
            {
                let insert_space = gap >= LINE_SPACE_GAP_RATIO * ref_fs
                    && !ends_with_whitespace(&current.node)
                    && !starts_with_whitespace(&next.node);

                merge_inline_runs(&mut current.node, next.node.paragraphs, insert_space);
                absorb_origins(&mut current.node, next.node.origin, next.node.extra_origins);
                current.node.bounds = current.node.bounds.union(next.node.bounds);
                current.node.transform = Affine::IDENTITY;
                current.center_y = 0.5 * (current.node.bounds.y0 + current.node.bounds.y1);
            } else {
                merged_lines.push(current);
                current = next;
            }
        }

        merged_lines.push(current);
    }

    merged_lines
}

/// Step 2: Merges vertically consecutive, column-compatible lines into paragraph blocks.
fn cluster_lines_into_paragraphs(mut lines: Vec<NormalizedFragment>) -> Vec<TextBlockNode> {
    lines.sort_by(|a, b| {
        a.node
            .bounds
            .y0
            .total_cmp(&b.node.bounds.y0)
            .then_with(|| a.node.bounds.x0.total_cmp(&b.node.bounds.x0))
    });

    struct ParagraphBlock {
        node: TextBlockNode,
        last_line_bounds: Rect,
        font_size: f64,
    }

    let mut blocks: Vec<ParagraphBlock> = Vec::new();

    for mut line in lines {
        line.node.transform = Affine::IDENTITY;
        line.node.reflow_mode = ReflowMode::AutoWrap;

        let target_block = blocks.iter_mut().rev().find(|block| {
            can_merge_line_into_block(
                block.node.bounds,
                block.last_line_bounds,
                block.font_size,
                line.node.bounds,
                line.font_size,
            )
        });

        if let Some(block) = target_block {
            let ref_fs = block.font_size.min(line.font_size);
            let dy_top = line.node.bounds.y0 - block.last_line_bounds.y0;

            if dy_top > PARA_BREAK_GAP_RATIO * ref_fs {
                block.node.paragraphs.extend(line.node.paragraphs);
            } else {
                let insert_space =
                    !ends_with_whitespace(&block.node) && !starts_with_whitespace(&line.node);
                merge_inline_runs(&mut block.node, line.node.paragraphs, insert_space);
            }

            absorb_origins(&mut block.node, line.node.origin, line.node.extra_origins);
            block.node.bounds = block.node.bounds.union(line.node.bounds);
            block.node.transform = Affine::IDENTITY;
            block.node.reflow_mode = ReflowMode::AutoWrap;
            block.last_line_bounds = line.node.bounds;
        } else {
            let last_line_bounds = line.node.bounds;
            blocks.push(ParagraphBlock {
                node: line.node,
                last_line_bounds,
                font_size: line.font_size,
            });
        }
    }

    blocks.into_iter().map(|b| b.node).collect()
}

fn can_merge_line_into_block(
    block_bounds: Rect,
    last_line_bounds: Rect,
    block_font_size: f64,
    line_bounds: Rect,
    line_font_size: f64,
) -> bool {
    if !font_sizes_compatible(block_font_size, line_font_size, PARA_MAX_FONT_SIZE_RATIO) {
        return false;
    }

    let ref_fs = block_font_size.min(line_font_size);
    let dy_top = line_bounds.y0 - last_line_bounds.y0;
    let dy_edge = line_bounds.y0 - last_line_bounds.y1;

    let vertically_compatible = (0.0..=PARA_MAX_BASELINE_GAP_RATIO * ref_fs).contains(&dy_top)
        || (dy_edge <= PARA_MAX_EDGE_GAP_RATIO * ref_fs
            && line_bounds.y0 >= last_line_bounds.y0 - PARA_MIN_VERTICAL_OVERLAP_RATIO * ref_fs);

    if !vertically_compatible {
        return false;
    }

    let horizontal_overlap = line_bounds.x0 <= block_bounds.x1 && line_bounds.x1 >= block_bounds.x0;
    let left_aligned =
        (line_bounds.x0 - block_bounds.x0).abs() <= PARA_COLUMN_ALIGN_TOLERANCE_RATIO * ref_fs;
    let center_aligned = (rect_center_x(line_bounds) - rect_center_x(block_bounds)).abs()
        <= PARA_COLUMN_ALIGN_TOLERANCE_RATIO * ref_fs;

    horizontal_overlap || left_aligned || center_aligned
}

fn ends_with_whitespace(node: &TextBlockNode) -> bool {
    node.paragraphs
        .iter()
        .rev()
        .flat_map(|p| p.runs.iter().rev())
        .find(|r| !r.text.is_empty())
        .is_some_and(|r| r.text.chars().last().is_some_and(char::is_whitespace))
}

fn starts_with_whitespace(node: &TextBlockNode) -> bool {
    node.paragraphs
        .iter()
        .flat_map(|p| p.runs.iter())
        .find(|r| !r.text.is_empty())
        .is_some_and(|r| r.text.chars().next().is_some_and(char::is_whitespace))
}

fn merge_inline_runs(
    target: &mut TextBlockNode,
    incoming_paragraphs: Vec<Paragraph>,
    mut insert_space: bool,
) {
    if target.paragraphs.is_empty() {
        target.paragraphs.push(Paragraph::default());
    }

    let target_para = target
        .paragraphs
        .last_mut()
        .expect("target has at least one paragraph");

    for para in incoming_paragraphs {
        for run in para.runs {
            if run.text.is_empty() {
                continue;
            }
            append_run(target_para, run, insert_space);
            insert_space = false;
        }
    }
}

fn absorb_origins(
    target: &mut TextBlockNode,
    incoming_origin: Option<editpdf_model::StreamOrigin>,
    incoming_extra: Vec<editpdf_model::StreamOrigin>,
) {
    for origin in incoming_origin.into_iter().chain(incoming_extra) {
        if target.origin.as_ref() == Some(&origin) || target.extra_origins.contains(&origin) {
            continue;
        }
        if target.origin.is_none() {
            target.origin = Some(origin);
        } else {
            target.extra_origins.push(origin);
        }
    }
}

fn append_run(paragraph: &mut Paragraph, run: TextRun, insert_space: bool) {
    if let Some(last) = paragraph.runs.last_mut() {
        if insert_space {
            last.text.push(' ');
        }
        if last.style == run.style {
            last.text.push_str(&run.text);
        } else {
            paragraph.runs.push(run);
        }
    } else {
        paragraph.runs.push(run);
    }
}

#[cfg(test)]
mod tests {
    use editpdf_model::{
        Color, ImageNode, ImageResourceId, NodeId, Paint, Paragraph, ReflowMode, SceneNode,
        TextBlockNode, TextRun, TextStyle, VectorPathNode,
    };
    use kurbo::{Affine, Rect};

    use super::*;

    fn make_text_fragment(id: u64, text: &str, bounds: Rect, font_size: f32) -> SceneNode {
        SceneNode::TextBlock(TextBlockNode {
            id: NodeId(id),
            origin: None,
            extra_origins: Vec::new(),
            dirty: false,
            bounds,
            transform: Affine::IDENTITY,
            paragraphs: vec![Paragraph {
                runs: vec![TextRun {
                    text: text.to_owned(),
                    style: TextStyle {
                        font_size,
                        ..TextStyle::default()
                    },
                }],
                ..Paragraph::default()
            }],
            reflow_mode: ReflowMode::FixedPosition,
        })
    }

    fn collect_block_text(tb: &TextBlockNode) -> String {
        tb.paragraphs
            .iter()
            .flat_map(|p| p.runs.iter())
            .map(|r| r.text.as_str())
            .collect()
    }

    #[test]
    fn inline_fragments_merge_with_spacing() {
        let mut nodes = vec![
            make_text_fragment(1, "Hel", Rect::new(10.0, 100.0, 28.0, 112.0), 12.0),
            make_text_fragment(2, "lo", Rect::new(28.5, 100.0, 40.0, 112.0), 12.0),
            make_text_fragment(3, "World", Rect::new(45.0, 100.0, 80.0, 112.0), 12.0),
        ];

        cluster_page_nodes(&mut nodes);

        assert_eq!(nodes.len(), 1);
        let SceneNode::TextBlock(tb) = &nodes[0] else {
            panic!("expected TextBlock");
        };
        assert_eq!(tb.id, NodeId(1));
        assert_eq!(collect_block_text(tb), "Hello World");
        assert_eq!(tb.bounds, Rect::new(10.0, 100.0, 80.0, 112.0));
        assert_eq!(tb.transform, Affine::IDENTITY);
        assert_eq!(tb.reflow_mode, ReflowMode::AutoWrap);
    }

    #[test]
    fn consecutive_lines_merge_into_single_block() {
        let mut nodes = vec![
            make_text_fragment(1, "First line", Rect::new(72.0, 100.0, 200.0, 112.0), 12.0),
            make_text_fragment(2, "Second line", Rect::new(72.0, 114.4, 210.0, 126.4), 12.0),
        ];

        cluster_page_nodes(&mut nodes);

        assert_eq!(nodes.len(), 1);
        let SceneNode::TextBlock(tb) = &nodes[0] else {
            panic!("expected TextBlock");
        };
        assert_eq!(collect_block_text(tb), "First line Second line");
        assert_eq!(tb.bounds, Rect::new(72.0, 100.0, 210.0, 126.4));
        assert_eq!(tb.reflow_mode, ReflowMode::AutoWrap);
    }

    #[test]
    fn side_by_side_columns_stay_separate() {
        let mut nodes = vec![
            make_text_fragment(1, "Left column", Rect::new(72.0, 100.0, 180.0, 112.0), 12.0),
            make_text_fragment(
                2,
                "Right column",
                Rect::new(320.0, 100.0, 440.0, 112.0),
                12.0,
            ),
        ];

        cluster_page_nodes(&mut nodes);

        assert_eq!(nodes.len(), 2);
        let texts: Vec<String> = nodes
            .iter()
            .map(|n| match n {
                SceneNode::TextBlock(tb) => collect_block_text(tb),
                _ => panic!("expected TextBlock"),
            })
            .collect();
        assert_eq!(texts, vec!["Left column", "Right column"]);
    }

    #[test]
    fn non_text_nodes_are_preserved() {
        let vector_node = SceneNode::VectorPath(VectorPathNode {
            id: NodeId(10),
            origin: None,
            dirty: false,
            subpaths: Vec::new(),
            fill: Some(Paint::Solid(Color::BLACK)),
            stroke: None,
            transform: Affine::IDENTITY,
            clip_path: None,
        });
        let image_node = SceneNode::Image(ImageNode {
            id: NodeId(20),
            origin: None,
            dirty: false,
            image_ref: ImageResourceId(1),
            transform: Affine::scale_non_uniform(100.0, 80.0),
            clip_path: None,
            opacity: 1.0,
        });

        let mut nodes = vec![
            vector_node,
            make_text_fragment(1, "Hello", Rect::new(10.0, 100.0, 40.0, 112.0), 12.0),
            image_node,
            make_text_fragment(2, "World", Rect::new(45.0, 100.0, 80.0, 112.0), 12.0),
        ];

        cluster_page_nodes(&mut nodes);

        assert_eq!(nodes.len(), 3);
        assert!(matches!(nodes[0], SceneNode::VectorPath(ref v) if v.id == NodeId(10)));
        assert!(matches!(nodes[1], SceneNode::Image(ref img) if img.id == NodeId(20)));
        assert!(
            matches!(nodes[2], SceneNode::TextBlock(ref tb) if collect_block_text(tb) == "Hello World")
        );
    }
}
