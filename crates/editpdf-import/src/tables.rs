//! Heuristic vector-grid table detector for extracted PDF pages.
//!
//! Scans [`SceneNode::VectorPath`] nodes for axis-aligned horizontal and vertical
//! segments, clusters them into rectangular grids, absorbs enclosed
//! [`SceneNode::TextBlock`] nodes and grid-line [`SceneNode::VectorPath`] nodes,
//! and emits structured [`TableNode`]s in z-order.

use std::collections::HashSet;

use editpdf_model::{
    BorderStyle, CellBorders, CellPadding, EditableSubpath, NodeId, ReflowMode, SceneNode,
    StreamOrigin, TableCell, TableNode, TextBlockNode, VectorPathNode,
};
use kurbo::{Affine, Point, Rect};

/// Maximum coordinate delta (in PDF points) for clustering collinear gridlines.
const GRID_TOLERANCE: f64 = 3.0;
/// Maximum deviation from purely horizontal/vertical (in PDF points) for a straight segment.
const AXIS_TOLERANCE: f64 = 1.0;
/// Minimum length (in PDF points) for a segment to count as a table gridline.
const MIN_SEGMENT_LEN: f64 = 4.0;
/// Minimum overall width and height (in PDF points) for a detected table grid.
const MIN_GRID_SPAN: f64 = 10.0;
/// Minimum fraction of the candidate grid span that a clustered gridline must cover.
const MIN_LINE_COVERAGE_RATIO: f64 = 0.55;
/// Maximum height (in PDF points) of any single row in a candidate table grid.
const MAX_ROW_HEIGHT: f64 = 350.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Orientation {
    Horizontal,
    Vertical,
}

#[derive(Debug, Clone, Copy)]
struct AxisSegment {
    node_idx: usize,
    orientation: Orientation,
    /// Constant coordinate (`y` for horizontal, `x` for vertical).
    coord: f64,
    /// Minimum coordinate along the segment's span (`x0` for horizontal, `y0` for vertical).
    start: f64,
    /// Maximum coordinate along the segment's span (`x1` for horizontal, `y1` for vertical).
    end: f64,
}

impl AxisSegment {
    fn connects_to(&self, other: &Self, tol: f64) -> bool {
        match (self.orientation, other.orientation) {
            (Orientation::Horizontal, Orientation::Vertical) => {
                other.coord >= self.start - tol
                    && other.coord <= self.end + tol
                    && self.coord >= other.start - tol
                    && self.coord <= other.end + tol
            }
            (Orientation::Vertical, Orientation::Horizontal) => other.connects_to(self, tol),
            (Orientation::Horizontal, Orientation::Horizontal)
            | (Orientation::Vertical, Orientation::Vertical) => {
                (self.coord - other.coord).abs() <= tol
                    && self.start <= other.end + tol
                    && other.start <= self.end + tol
            }
        }
    }
}

/// Detects rectangular vector grids in `nodes` and promotes each grid (together
/// with its enclosed [`SceneNode::TextBlock`]s) into a [`SceneNode::Table`].
///
/// Absorbed [`SceneNode::VectorPath`] and [`SceneNode::TextBlock`] nodes are
/// removed, and each resulting [`SceneNode::Table`] is inserted at the earliest
/// z-order position of its absorbed nodes.
pub fn detect_tables(nodes: &mut Vec<SceneNode>) {
    let mut segments = Vec::new();
    for (idx, node) in nodes.iter().enumerate() {
        if let SceneNode::VectorPath(vp) = node {
            extract_axis_segments(vp, idx, &mut segments);
        }
    }

    if segments.len() < 4 {
        return;
    }

    let components = connected_components(&segments, GRID_TOLERANCE);
    let mut next_node_id = nodes.iter().map(|n| n.id().0).max().unwrap_or(0) + 1;

    let mut absorbed_indices: HashSet<usize> = HashSet::new();
    let mut replacements: Vec<(usize, TableNode)> = Vec::new();

    for comp_seg_indices in components {
        let comp_segments: Vec<AxisSegment> =
            comp_seg_indices.iter().map(|&i| segments[i]).collect();

        let Some(grid) = build_grid_candidate(&comp_segments) else {
            continue;
        };

        // Skip if any contributing vector node was already absorbed by a prior table.
        if grid
            .vector_node_indices
            .iter()
            .any(|idx| absorbed_indices.contains(idx))
        {
            continue;
        }

        let num_cols = grid.xs.len() - 1;
        let num_rows = grid.ys.len() - 1;
        let bounds = Rect::new(grid.xs[0], grid.ys[0], grid.xs[num_cols], grid.ys[num_rows]);
        let col_widths: Vec<f64> = grid.xs.windows(2).map(|w| w[1] - w[0]).collect();
        let row_heights: Vec<f64> = grid.ys.windows(2).map(|w| w[1] - w[0]).collect();

        // Collect TextBlockNodes whose bounding-box center lies inside the grid.
        let mut cell_blocks: Vec<Vec<Vec<(usize, Rect)>>> =
            vec![vec![Vec::new(); num_cols]; num_rows];
        let mut table_absorbed: Vec<usize> = grid.vector_node_indices.clone();

        for (idx, node) in nodes.iter().enumerate() {
            if absorbed_indices.contains(&idx) {
                continue;
            }
            if let SceneNode::TextBlock(tb) = node {
                let page_bounds = tb.transform.transform_rect_bbox(tb.bounds);
                let center = page_bounds.center();
                if let Some((r, c)) = locate_cell(center, &grid.xs, &grid.ys) {
                    cell_blocks[r][c].push((idx, page_bounds));
                    table_absorbed.push(idx);
                }
            }
        }

        let populated_cells = cell_blocks
            .iter()
            .flat_map(|row| row.iter())
            .filter(|entries| !entries.is_empty())
            .count();
        if populated_cells < 2 {
            continue;
        }

        table_absorbed.sort_unstable();
        table_absorbed.dedup();

        let Some(&insert_pos) = table_absorbed.first() else {
            continue;
        };

        let table_id = nodes[insert_pos].id();
        let mut origins: Vec<StreamOrigin> = Vec::new();
        for &idx in &table_absorbed {
            origins.extend(nodes[idx].collect_origins());
        }

        let mut cells: Vec<Vec<TableCell>> = Vec::with_capacity(num_rows);
        for (r, row_blocks) in cell_blocks.into_iter().enumerate() {
            let mut row_cells = Vec::with_capacity(num_cols);
            for (c, mut entries) in row_blocks.into_iter().enumerate() {
                let cell_rect = Rect::new(grid.xs[c], grid.ys[r], grid.xs[c + 1], grid.ys[r + 1]);
                entries.sort_by(|a, b| {
                    a.1.y0
                        .total_cmp(&b.1.y0)
                        .then_with(|| a.1.x0.total_cmp(&b.1.x0))
                });

                let mut paragraphs = Vec::new();
                let mut first_origin: Option<StreamOrigin> = None;
                let mut extra_origins: Vec<StreamOrigin> = Vec::new();
                for (tb_idx, _) in entries {
                    if let SceneNode::TextBlock(tb) = &nodes[tb_idx] {
                        for origin in tb.origin.iter().chain(tb.extra_origins.iter()).cloned() {
                            if first_origin.is_none() {
                                first_origin = Some(origin);
                            } else if first_origin.as_ref() != Some(&origin)
                                && !extra_origins.contains(&origin)
                            {
                                extra_origins.push(origin);
                            }
                        }
                        paragraphs.extend(tb.paragraphs.iter().cloned());
                    }
                }

                let cell_node_id = NodeId(next_node_id);
                next_node_id += 1;

                row_cells.push(TableCell {
                    content: TextBlockNode {
                        id: cell_node_id,
                        origin: first_origin,
                        extra_origins,
                        dirty: false,
                        bounds: cell_rect,
                        transform: Affine::IDENTITY,
                        paragraphs,
                        reflow_mode: ReflowMode::AutoWrap,
                    },
                    rowspan: 1,
                    colspan: 1,
                    borders: CellBorders::all(BorderStyle::default()),
                    fill: None,
                    padding: CellPadding::default(),
                });
            }
            cells.push(row_cells);
        }

        for idx in table_absorbed {
            absorbed_indices.insert(idx);
        }

        replacements.push((
            insert_pos,
            TableNode {
                id: table_id,
                origins,
                dirty: false,
                bounds,
                col_widths,
                row_heights,
                cells,
            },
        ));
    }

    if replacements.is_empty() {
        return;
    }

    let mut replacement_map: std::collections::HashMap<usize, TableNode> =
        replacements.into_iter().collect();

    let old_nodes = std::mem::take(nodes);
    nodes.reserve(old_nodes.len());

    for (idx, node) in old_nodes.into_iter().enumerate() {
        if let Some(table) = replacement_map.remove(&idx) {
            nodes.push(SceneNode::Table(table));
        } else if !absorbed_indices.contains(&idx) {
            nodes.push(node);
        }
    }
}

struct GridCandidate {
    xs: Vec<f64>,
    ys: Vec<f64>,
    vector_node_indices: Vec<usize>,
}

fn extract_axis_segments(vp: &VectorPathNode, node_idx: usize, out: &mut Vec<AxisSegment>) {
    let mut local_segments = Vec::new();

    for subpath in &vp.subpaths {
        if !extract_subpath_segments(subpath, vp.transform, node_idx, &mut local_segments) {
            // Non-axis-aligned or curved subpath: do not treat this vector path as a grid line.
            return;
        }
    }

    out.extend(local_segments);
}

fn extract_subpath_segments(
    subpath: &EditableSubpath,
    transform: Affine,
    node_idx: usize,
    out: &mut Vec<AxisSegment>,
) -> bool {
    let n = subpath.points.len();
    if n < 2 {
        return true;
    }

    let edge_count = if subpath.closed { n } else { n - 1 };

    for i in 0..edge_count {
        let a = &subpath.points[i];
        let b = &subpath.points[(i + 1) % n];

        // Curved edges disqualify the path from being a pure grid line.
        if a.handle_out.is_some() || b.handle_in.is_some() {
            return false;
        }

        let p0 = transform * a.pos;
        let p1 = transform * b.pos;
        let dx = (p1.x - p0.x).abs();
        let dy = (p1.y - p0.y).abs();

        // Ignore degenerate zero-length closing segments.
        if dx < 1e-4 && dy < 1e-4 {
            continue;
        }

        if dy <= AXIS_TOLERANCE {
            if dx >= MIN_SEGMENT_LEN {
                out.push(AxisSegment {
                    node_idx,
                    orientation: Orientation::Horizontal,
                    coord: 0.5 * (p0.y + p1.y),
                    start: p0.x.min(p1.x),
                    end: p0.x.max(p1.x),
                });
            }
        } else if dx <= AXIS_TOLERANCE {
            if dy >= MIN_SEGMENT_LEN {
                out.push(AxisSegment {
                    node_idx,
                    orientation: Orientation::Vertical,
                    coord: 0.5 * (p0.x + p1.x),
                    start: p0.y.min(p1.y),
                    end: p0.y.max(p1.y),
                });
            }
        } else {
            // Diagonal segment: not an axis-aligned grid line.
            return false;
        }
    }

    true
}

fn connected_components(segments: &[AxisSegment], tol: f64) -> Vec<Vec<usize>> {
    let n = segments.len();
    let mut visited = vec![false; n];
    let mut components = Vec::new();
    let mut stack = Vec::new();

    for start in 0..n {
        if visited[start] {
            continue;
        }
        visited[start] = true;
        stack.push(start);
        let mut comp = Vec::new();

        while let Some(cur) = stack.pop() {
            comp.push(cur);
            let seg = &segments[cur];
            for (next, other) in segments.iter().enumerate() {
                if !visited[next] && seg.connects_to(other, tol) {
                    visited[next] = true;
                    stack.push(next);
                }
            }
        }

        components.push(comp);
    }

    components
}

fn build_grid_candidate(segments: &[AxisSegment]) -> Option<GridCandidate> {
    let h_segs: Vec<&AxisSegment> = segments
        .iter()
        .filter(|s| s.orientation == Orientation::Horizontal)
        .collect();
    let v_segs: Vec<&AxisSegment> = segments
        .iter()
        .filter(|s| s.orientation == Orientation::Vertical)
        .collect();

    if h_segs.len() < 2 || v_segs.len() < 2 {
        return None;
    }

    let raw_ys = cluster_coords(h_segs.iter().map(|s| s.coord).collect(), GRID_TOLERANCE);
    let raw_xs = cluster_coords(v_segs.iter().map(|s| s.coord).collect(), GRID_TOLERANCE);

    if raw_xs.len() < 2 || raw_ys.len() < 2 {
        return None;
    }

    let raw_x0 = raw_xs[0];
    let raw_x1 = *raw_xs.last()?;
    let raw_y0 = raw_ys[0];
    let raw_y1 = *raw_ys.last()?;
    let raw_w = raw_x1 - raw_x0;
    let raw_h = raw_y1 - raw_y0;

    if raw_w < MIN_GRID_SPAN || raw_h < MIN_GRID_SPAN {
        return None;
    }

    // Keep only gridlines whose segments actually span a meaningful portion of the grid.
    let mut ys = Vec::new();
    for y in raw_ys {
        let intervals: Vec<(f64, f64)> = h_segs
            .iter()
            .filter(|s| (s.coord - y).abs() <= GRID_TOLERANCE)
            .map(|s| (s.start.max(raw_x0), s.end.min(raw_x1)))
            .filter(|(a, b)| b > a)
            .collect();
        if merged_span_length(intervals) >= raw_w * MIN_LINE_COVERAGE_RATIO {
            ys.push(y);
        }
    }

    let mut xs = Vec::new();
    for x in raw_xs {
        let intervals: Vec<(f64, f64)> = v_segs
            .iter()
            .filter(|s| (s.coord - x).abs() <= GRID_TOLERANCE)
            .map(|s| (s.start.max(raw_y0), s.end.min(raw_y1)))
            .filter(|(a, b)| b > a)
            .collect();
        if merged_span_length(intervals) >= raw_h * MIN_LINE_COVERAGE_RATIO {
            xs.push(x);
        }
    }

    // Require a true 2D grid (at least 2 rows and 2 columns, i.e. >= 3 gridlines each).
    if xs.len() < 3 || ys.len() < 3 {
        return None;
    }

    // Reject grids with giant half-page decorative rows.
    if ys.windows(2).any(|w| (w[1] - w[0]) > MAX_ROW_HEIGHT) {
        return None;
    }

    let grid_x0 = xs[0];
    let grid_x1 = *xs.last()?;
    let grid_y0 = ys[0];
    let grid_y1 = *ys.last()?;
    if (grid_x1 - grid_x0) < MIN_GRID_SPAN || (grid_y1 - grid_y0) < MIN_GRID_SPAN {
        return None;
    }

    let mut vector_node_indices: Vec<usize> = segments.iter().map(|s| s.node_idx).collect();
    vector_node_indices.sort_unstable();
    vector_node_indices.dedup();

    Some(GridCandidate {
        xs,
        ys,
        vector_node_indices,
    })
}

fn cluster_coords(mut coords: Vec<f64>, tol: f64) -> Vec<f64> {
    if coords.is_empty() {
        return Vec::new();
    }
    coords.sort_by(f64::total_cmp);

    let mut clusters: Vec<(f64, usize)> = Vec::new();
    for val in coords {
        if let Some((mean, count)) = clusters.last_mut()
            && (val - *mean).abs() <= tol
        {
            let c = *count as f64;
            *mean = (*mean * c + val) / (c + 1.0);
            *count += 1;
        } else {
            clusters.push((val, 1));
        }
    }

    clusters.into_iter().map(|(mean, _)| mean).collect()
}

fn merged_span_length(mut intervals: Vec<(f64, f64)>) -> f64 {
    if intervals.is_empty() {
        return 0.0;
    }
    intervals.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.total_cmp(&b.1)));

    let mut total = 0.0;
    let mut cur_start = intervals[0].0;
    let mut cur_end = intervals[0].1;

    for (s, e) in intervals.into_iter().skip(1) {
        if s <= cur_end + GRID_TOLERANCE {
            cur_end = cur_end.max(e);
        } else {
            total += cur_end - cur_start;
            cur_start = s;
            cur_end = e;
        }
    }
    total + (cur_end - cur_start)
}

fn locate_cell(point: Point, xs: &[f64], ys: &[f64]) -> Option<(usize, usize)> {
    let num_cols = xs.len().checked_sub(1)?;
    let num_rows = ys.len().checked_sub(1)?;

    if point.x < xs[0] || point.x > xs[num_cols] || point.y < ys[0] || point.y > ys[num_rows] {
        return None;
    }

    let col = (0..num_cols).find(|&c| point.x >= xs[c] && point.x <= xs[c + 1])?;
    let row = (0..num_rows).find(|&r| point.y >= ys[r] && point.y <= ys[r + 1])?;

    Some((row, col))
}

#[cfg(test)]
mod tests {
    use editpdf_model::{
        AnchorPoint, Color, EditableSubpath, NodeId, Paint, Paragraph, ReflowMode, SceneNode,
        StreamOrigin, StrokeStyle, TextBlockNode, TextRun, TextStyle, VectorPathNode,
    };
    use kurbo::{Affine, Point, Rect};

    use super::*;

    fn make_line(id: u64, op_idx: usize, p0: Point, p1: Point) -> SceneNode {
        SceneNode::VectorPath(VectorPathNode {
            id: NodeId(id),
            origin: Some(StreamOrigin {
                content_stream_index: 0,
                op_range: op_idx..(op_idx + 1),
                xobject_path: Vec::new(),
            }),
            dirty: false,
            subpaths: vec![EditableSubpath {
                points: vec![AnchorPoint::corner(p0), AnchorPoint::corner(p1)],
                closed: false,
            }],
            fill: None,
            stroke: Some(StrokeStyle {
                paint: Paint::Solid(Color::BLACK),
                width: 1.0,
                ..StrokeStyle::default()
            }),
            transform: Affine::IDENTITY,
            clip_path: None,
        })
    }

    fn make_text(id: u64, op_idx: usize, text: &str, bounds: Rect) -> SceneNode {
        SceneNode::TextBlock(TextBlockNode {
            id: NodeId(id),
            origin: Some(StreamOrigin {
                content_stream_index: 0,
                op_range: op_idx..(op_idx + 1),
                xobject_path: Vec::new(),
            }),
            extra_origins: Vec::new(),
            dirty: false,
            bounds,
            transform: Affine::IDENTITY,
            paragraphs: vec![Paragraph {
                runs: vec![TextRun {
                    text: text.to_owned(),
                    style: TextStyle::default(),
                }],
                ..Paragraph::default()
            }],
            reflow_mode: ReflowMode::AutoWrap,
        })
    }

    fn cell_text(cell: &TableCell) -> String {
        cell.content
            .paragraphs
            .iter()
            .flat_map(|p| p.runs.iter())
            .map(|r| r.text.as_str())
            .collect()
    }

    #[test]
    fn detects_two_by_two_grid_and_absorbs_cell_texts() {
        let mut nodes = vec![
            // Horizontal gridlines at y = 100, 130, 160
            make_line(1, 0, Point::new(50.0, 100.0), Point::new(250.0, 100.0)),
            make_line(2, 1, Point::new(50.0, 130.0), Point::new(250.0, 130.0)),
            make_line(3, 2, Point::new(50.0, 160.0), Point::new(250.0, 160.0)),
            // Vertical gridlines at x = 50, 150, 250
            make_line(4, 3, Point::new(50.0, 100.0), Point::new(50.0, 160.0)),
            make_line(5, 4, Point::new(150.0, 100.0), Point::new(150.0, 160.0)),
            make_line(6, 5, Point::new(250.0, 100.0), Point::new(250.0, 160.0)),
            // Cell text blocks
            make_text(7, 6, "R0C0", Rect::new(60.0, 108.0, 110.0, 122.0)),
            make_text(8, 7, "R0C1", Rect::new(160.0, 108.0, 210.0, 122.0)),
            make_text(9, 8, "R1C0", Rect::new(60.0, 138.0, 110.0, 152.0)),
            make_text(10, 9, "R1C1", Rect::new(160.0, 138.0, 210.0, 152.0)),
        ];

        detect_tables(&mut nodes);

        assert_eq!(nodes.len(), 1);
        let SceneNode::Table(table) = &nodes[0] else {
            panic!("expected TableNode");
        };

        assert_eq!(table.id, NodeId(1));
        assert!(!table.dirty);
        assert_eq!(table.row_count(), 2);
        assert_eq!(table.col_count(), 2);
        assert_eq!(table.col_widths, vec![100.0, 100.0]);
        assert_eq!(table.row_heights, vec![30.0, 30.0]);
        assert_eq!(table.bounds, Rect::new(50.0, 100.0, 250.0, 160.0));
        assert_eq!(table.origins.len(), 10);

        assert_eq!(cell_text(&table.cells[0][0]), "R0C0");
        assert_eq!(cell_text(&table.cells[0][1]), "R0C1");
        assert_eq!(cell_text(&table.cells[1][0]), "R1C0");
        assert_eq!(cell_text(&table.cells[1][1]), "R1C1");
    }

    #[test]
    fn ignores_decorative_outer_page_frame() {
        // Case 1: 2x2 outer page frame with a giant row (> MAX_ROW_HEIGHT = 350pt).
        let mut tall_frame_nodes = vec![
            // Horizontal lines at y = 40, 100, 750 (row heights: 60pt, 650pt)
            make_line(1, 0, Point::new(40.0, 40.0), Point::new(550.0, 40.0)),
            make_line(2, 1, Point::new(40.0, 100.0), Point::new(550.0, 100.0)),
            make_line(3, 2, Point::new(40.0, 750.0), Point::new(550.0, 750.0)),
            // Vertical lines at x = 40, 300, 550
            make_line(4, 3, Point::new(40.0, 40.0), Point::new(40.0, 750.0)),
            make_line(5, 4, Point::new(300.0, 40.0), Point::new(300.0, 750.0)),
            make_line(6, 5, Point::new(550.0, 40.0), Point::new(550.0, 750.0)),
            // Enclosed cover-page text blocks
            make_text(7, 6, "Title", Rect::new(60.0, 55.0, 200.0, 85.0)),
            make_text(8, 7, "Subtitle", Rect::new(320.0, 55.0, 480.0, 85.0)),
            make_text(9, 8, "Body Left", Rect::new(60.0, 200.0, 220.0, 240.0)),
            make_text(10, 9, "Body Right", Rect::new(320.0, 200.0, 480.0, 240.0)),
        ];

        detect_tables(&mut tall_frame_nodes);

        assert_eq!(tall_frame_nodes.len(), 10);
        assert!(
            tall_frame_nodes
                .iter()
                .all(|n| !matches!(n, SceneNode::Table(_)))
        );
        assert_eq!(
            tall_frame_nodes
                .iter()
                .filter(|n| matches!(n, SceneNode::TextBlock(_)))
                .count(),
            4
        );

        // Case 2: 2x2 decorative vector frame with fewer than 2 populated cells.
        let mut sparse_frame_nodes = vec![
            make_line(11, 0, Point::new(50.0, 100.0), Point::new(250.0, 100.0)),
            make_line(12, 1, Point::new(50.0, 130.0), Point::new(250.0, 130.0)),
            make_line(13, 2, Point::new(50.0, 160.0), Point::new(250.0, 160.0)),
            make_line(14, 3, Point::new(50.0, 100.0), Point::new(50.0, 160.0)),
            make_line(15, 4, Point::new(150.0, 100.0), Point::new(150.0, 160.0)),
            make_line(16, 5, Point::new(250.0, 100.0), Point::new(250.0, 160.0)),
            make_text(17, 6, "Only One Cell", Rect::new(60.0, 108.0, 110.0, 122.0)),
        ];

        detect_tables(&mut sparse_frame_nodes);

        assert_eq!(sparse_frame_nodes.len(), 7);
        assert!(
            sparse_frame_nodes
                .iter()
                .all(|n| !matches!(n, SceneNode::Table(_)))
        );
        assert_eq!(
            sparse_frame_nodes
                .iter()
                .filter(|n| matches!(n, SceneNode::TextBlock(_)))
                .count(),
            1
        );
    }
}
