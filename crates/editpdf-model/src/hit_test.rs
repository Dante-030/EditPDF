//! Geometry-aware, priority-ranked hit-testing for PDF scene graphs.
//!
//! Solves real-world PDF layout edge cases where stroked card borders, full-page
//! white backgrounds, invisible/transparent paths, or container shapes are drawn
//! at higher z-order than the text inside them.

use kurbo::{Affine, BezPath, PathEl, PathSeg, Point, Rect, Shape};

use crate::page::Page;
use crate::scene::{NodeId, SceneNode, TextBlockNode};
use crate::vector::{Paint, VectorPathNode};

/// Minimum hit distance (in PDF points) around a stroked-only vector path.
const MIN_STROKE_HIT_RADIUS_PT: f64 = 4.5;
/// Fractional width/height threshold above which a vector path is treated as a
/// full-page background layer (lowest hit priority).
const FULL_PAGE_COVERAGE_RATIO: f64 = 0.85;
/// Alpha threshold below which an opacity value is considered completely invisible.
const MIN_VISIBLE_OPACITY: f32 = 0.005;

/// Semantic hit-testing priority tier (higher wins when multiple nodes overlap).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
enum HitTier {
    /// Full-page background rectangles (only hit when clicking empty page background).
    PageBackground = 1,
    /// Regular vector shapes, lines, borders, and non-text groups.
    VectorOrGroup = 2,
    /// Raster images.
    Image = 3,
    /// Editable text blocks and tables (always beat enclosing borders/containers).
    TextOrTable = 4,
}

#[derive(Copy, Clone, Debug)]
struct HitCandidate {
    node_id: NodeId,
    tier: HitTier,
    area: f64,
    z_index: usize,
}

/// Returns the best top-level [`SceneNode`] [`NodeId`] hit at `page_pt` (in top-down
/// page coordinates relative to the page's active box).
#[must_use]
pub fn hit_test_page(page: &Page, page_pt: Point) -> Option<NodeId> {
    let active_box = page.crop_box.unwrap_or(page.media_box);
    let local_page_bounds = Rect::new(0.0, 0.0, active_box.width(), active_box.height());
    hit_test_nodes(&page.nodes, local_page_bounds, page_pt)
}

/// Returns the best top-level [`SceneNode`] [`NodeId`] from `nodes` hit at `page_pt`.
///
/// - Invisible nodes (zero alpha, zero opacity, empty/whitespace text) are never hit.
/// - Stroked-only (hollow) vector paths only hit near their stroke outline, never in
///   their empty interior.
/// - Filled vector paths use exact point-in-path geometry (winding number), not just
///   bounding boxes.
/// - Text blocks and tables take priority over enclosing containers, card borders,
///   and full-page backgrounds regardless of PDF draw order.
/// - Within the same priority tier, significantly smaller (more specific) nodes beat
///   larger enclosing containers; ties break by highest z-order.
#[must_use]
pub fn hit_test_nodes(nodes: &[SceneNode], page_bounds: Rect, page_pt: Point) -> Option<NodeId> {
    if !page_pt.x.is_finite() || !page_pt.y.is_finite() {
        return None;
    }

    let mut best: Option<HitCandidate> = None;

    for (z_index, node) in nodes.iter().enumerate() {
        let Some(candidate) = evaluate_node_hit(node, page_bounds, page_pt, z_index) else {
            continue;
        };

        best = match best {
            None => Some(candidate),
            Some(prev) => Some(pick_better_candidate(prev, candidate)),
        };
    }

    best.map(|c| c.node_id)
}

fn pick_better_candidate(a: HitCandidate, b: HitCandidate) -> HitCandidate {
    if b.tier != a.tier {
        return if b.tier > a.tier { b } else { a };
    }
    // Within the same tier, prefer a significantly smaller (more specific) target
    // over a much larger enclosing container (e.g. inner card over outer card).
    if b.area > 0.0 && a.area > 0.0 {
        if b.area < a.area * 0.85 {
            return b;
        }
        if a.area < b.area * 0.85 {
            return a;
        }
    }
    if b.z_index >= a.z_index { b } else { a }
}

fn evaluate_node_hit(
    node: &SceneNode,
    page_bounds: Rect,
    page_pt: Point,
    z_index: usize,
) -> Option<HitCandidate> {
    match node {
        SceneNode::TextBlock(tb) => {
            if !is_text_block_visible(tb) {
                return None;
            }
            let bounds = tb.transform.transform_rect_bbox(tb.bounds);
            // Small padding makes thin/small table lines reliably clickable over cell fills.
            let padded = bounds.inflate(2.0, 2.5);
            if !padded.contains(page_pt) {
                return None;
            }
            Some(HitCandidate {
                node_id: tb.id,
                tier: HitTier::TextOrTable,
                area: bounds.area().max(1.0),
                z_index,
            })
        }
        SceneNode::Table(tbl) => {
            if !tbl.bounds.contains(page_pt) {
                return None;
            }
            Some(HitCandidate {
                node_id: tbl.id,
                tier: HitTier::TextOrTable,
                area: tbl.bounds.area().max(1.0),
                z_index,
            })
        }
        SceneNode::Image(img) => {
            if img.opacity <= MIN_VISIBLE_OPACITY {
                return None;
            }
            let bounds = img
                .transform
                .transform_rect_bbox(Rect::new(0.0, 0.0, 1.0, 1.0));
            if !bounds.contains(page_pt) {
                return None;
            }
            if let Some(clip) = &img.clip_path
                && !point_in_transformed_path(clip, img.transform, page_pt)
            {
                return None;
            }
            Some(HitCandidate {
                node_id: img.id,
                tier: HitTier::Image,
                area: bounds.area().max(1.0),
                z_index,
            })
        }
        SceneNode::VectorPath(vp) => evaluate_vector_hit(vp, page_bounds, page_pt, z_index),
        SceneNode::Group(group) => {
            if group.opacity <= MIN_VISIBLE_OPACITY || group.children.is_empty() {
                return None;
            }
            if let Some(clip) = &group.clip_path
                && !point_in_transformed_path(clip, group.transform, page_pt)
            {
                return None;
            }
            // Transform pointer into group local space and check if any visible child hits.
            let inv = group.transform.inverse();
            let local_pt = inv * page_pt;
            if !local_pt.x.is_finite() || !local_pt.y.is_finite() {
                return None;
            }
            let mut child_best_tier: Option<HitTier> = None;
            let mut child_best_area = f64::INFINITY;
            for (idx, child) in group.children.iter().enumerate() {
                if let Some(c) = evaluate_node_hit(child, page_bounds, local_pt, idx) {
                    let is_better = match child_best_tier {
                        None => true,
                        Some(prev_t) => {
                            c.tier > prev_t || (c.tier == prev_t && c.area < child_best_area)
                        }
                    };
                    if is_better {
                        child_best_tier = Some(c.tier);
                        child_best_area = c.area;
                    }
                }
            }
            let tier = child_best_tier?;
            Some(HitCandidate {
                node_id: group.id,
                tier,
                area: child_best_area.max(1.0),
                z_index,
            })
        }
    }
}

/// Returns `true` if `tb` contains at least one non-whitespace visible run.
#[must_use]
pub fn is_text_block_visible(tb: &TextBlockNode) -> bool {
    tb.paragraphs.iter().any(|p| {
        p.runs
            .iter()
            .any(|r| r.style.color.a > 0 && !r.text.trim().is_empty())
    })
}

/// Returns `true` if `vp` has either a visible fill or a visible stroke.
#[must_use]
pub fn is_vector_path_visible(vp: &VectorPathNode) -> bool {
    has_visible_fill(vp) || has_visible_stroke(vp)
}

fn has_visible_fill(vp: &VectorPathNode) -> bool {
    matches!(vp.fill, Some(Paint::Solid(c)) if c.a > 0)
}

fn has_visible_stroke(vp: &VectorPathNode) -> bool {
    matches!(
        &vp.stroke,
        Some(s) if s.width > 0.0 && matches!(s.paint, Paint::Solid(c) if c.a > 0)
    )
}

fn evaluate_vector_hit(
    vp: &VectorPathNode,
    page_bounds: Rect,
    page_pt: Point,
    z_index: usize,
) -> Option<HitCandidate> {
    let fill_visible = has_visible_fill(vp);
    let stroke_visible = has_visible_stroke(vp);
    if !fill_visible && !stroke_visible {
        return None;
    }

    let bez = vp.to_bez_path();
    if bez.elements().is_empty() {
        return None;
    }

    let mut page_bez = bez;
    page_bez.apply_affine(vp.transform);
    let bbox = page_bez.bounding_box();

    let stroke_radius = vp
        .stroke
        .as_ref()
        .map_or(0.0, |s| (s.width * 0.5).max(MIN_STROKE_HIT_RADIUS_PT));
    let quick_bounds = bbox.inflate(stroke_radius.max(1.0), stroke_radius.max(1.0));
    if !quick_bounds.contains(page_pt) {
        return None;
    }

    if let Some(clip) = &vp.clip_path
        && !point_in_transformed_path(clip, vp.transform, page_pt)
    {
        return None;
    }

    let hit_fill = fill_visible && page_bez.winding(page_pt) != 0;
    let hit_stroke = stroke_visible && point_near_path_stroke(&page_bez, page_pt, stroke_radius);

    if !hit_fill && !hit_stroke {
        return None;
    }

    let is_full_page_bg = page_bounds.width() > 0.0
        && page_bounds.height() > 0.0
        && bbox.width() >= page_bounds.width() * FULL_PAGE_COVERAGE_RATIO
        && bbox.height() >= page_bounds.height() * FULL_PAGE_COVERAGE_RATIO;

    let tier = if is_full_page_bg && !hit_stroke {
        HitTier::PageBackground
    } else {
        HitTier::VectorOrGroup
    };

    Some(HitCandidate {
        node_id: vp.id,
        tier,
        area: bbox.area().max(1.0),
        z_index,
    })
}

fn point_in_transformed_path(path: &BezPath, transform: Affine, page_pt: Point) -> bool {
    let mut transformed = path.clone();
    transformed.apply_affine(transform);
    transformed.winding(page_pt) != 0
}

/// Checks whether `pt` lies within `radius` PDF points of any stroked segment of `path`.
fn point_near_path_stroke(path: &BezPath, pt: Point, radius: f64) -> bool {
    let radius_sq = radius * radius;
    let mut current = Point::ZERO;
    let mut subpath_start = Point::ZERO;
    let mut has_current = false;

    for el in path.elements() {
        match *el {
            PathEl::MoveTo(p) => {
                current = p;
                subpath_start = p;
                has_current = true;
            }
            PathEl::LineTo(p) => {
                if has_current && dist_sq_point_to_segment(pt, current, p) <= radius_sq {
                    return true;
                }
                current = p;
                has_current = true;
            }
            PathEl::QuadTo(c, p) => {
                if has_current {
                    let seg = PathSeg::Quad(kurbo::QuadBez::new(current, c, p));
                    if dist_sq_point_to_path_seg(pt, seg) <= radius_sq {
                        return true;
                    }
                }
                current = p;
                has_current = true;
            }
            PathEl::CurveTo(c1, c2, p) => {
                if has_current {
                    let seg = PathSeg::Cubic(kurbo::CubicBez::new(current, c1, c2, p));
                    if dist_sq_point_to_path_seg(pt, seg) <= radius_sq {
                        return true;
                    }
                }
                current = p;
                has_current = true;
            }
            PathEl::ClosePath => {
                if has_current && dist_sq_point_to_segment(pt, current, subpath_start) <= radius_sq
                {
                    return true;
                }
                current = subpath_start;
            }
        }
    }
    false
}

fn dist_sq_point_to_segment(pt: Point, a: Point, b: Point) -> f64 {
    let ab = b - a;
    let len_sq = ab.hypot2();
    if len_sq <= 1e-12 {
        return (pt - a).hypot2();
    }
    let t = ((pt - a).dot(ab) / len_sq).clamp(0.0, 1.0);
    let proj = a + ab * t;
    (pt - proj).hypot2()
}

fn dist_sq_point_to_path_seg(pt: Point, seg: PathSeg) -> f64 {
    use kurbo::ParamCurveNearest;
    let nearest = seg.nearest(pt, 0.25);
    nearest.distance_sq
}

#[cfg(test)]
mod tests {
    use kurbo::Affine;

    use super::*;
    use crate::ImageResourceId;
    use crate::scene::{Color, GroupNode, ImageNode, Paragraph, ReflowMode, TextRun, TextStyle};
    use crate::vector::{AnchorPoint, EditableSubpath, StrokeStyle};

    const A4: Rect = Rect::new(0.0, 0.0, 595.0, 842.0);

    fn rect_vector(
        id: u64,
        rect: Rect,
        fill: Option<Color>,
        stroke: Option<(Color, f64)>,
    ) -> SceneNode {
        SceneNode::VectorPath(VectorPathNode {
            id: NodeId(id),
            origin: None,
            dirty: false,
            subpaths: vec![EditableSubpath {
                points: vec![
                    AnchorPoint::corner(Point::new(rect.x0, rect.y0)),
                    AnchorPoint::corner(Point::new(rect.x1, rect.y0)),
                    AnchorPoint::corner(Point::new(rect.x1, rect.y1)),
                    AnchorPoint::corner(Point::new(rect.x0, rect.y1)),
                ],
                closed: true,
            }],
            fill: fill.map(Paint::Solid),
            stroke: stroke.map(|(color, width)| StrokeStyle {
                paint: Paint::Solid(color),
                width,
                ..StrokeStyle::default()
            }),
            transform: Affine::IDENTITY,
            clip_path: None,
        })
    }

    fn text_node(id: u64, rect: Rect, text: &str, color: Color) -> SceneNode {
        SceneNode::TextBlock(TextBlockNode {
            id: NodeId(id),
            origin: None,
            extra_origins: Vec::new(),
            dirty: false,
            bounds: rect,
            transform: Affine::IDENTITY,
            paragraphs: vec![Paragraph {
                runs: vec![TextRun {
                    text: text.to_owned(),
                    style: TextStyle {
                        color,
                        ..TextStyle::default()
                    },
                }],
                ..Paragraph::default()
            }],
            reflow_mode: ReflowMode::AutoWrap,
        })
    }

    // --- POSITIVE CASES (MUST HIT EXPECTED TARGET) ---

    #[test]
    fn text_inside_hollow_stroked_border_drawn_on_top_hits_text_immediately() {
        // Reproduces Page 1 of the Latin grammar PDF:
        // Text is drawn FIRST, then a big outer stroked card border is drawn AFTER (higher z-order).
        let nodes = vec![
            text_node(
                10,
                Rect::new(60.0, 90.0, 460.0, 125.0),
                "Schemi Completi di Grammatica Latina",
                Color::BLACK,
            ),
            rect_vector(
                20,
                Rect::new(30.0, 40.0, 565.0, 340.0),
                None,
                Some((Color::rgb(30, 50, 80), 2.0)),
            ),
        ];

        assert_eq!(
            hit_test_nodes(&nodes, A4, Point::new(200.0, 108.0)),
            Some(NodeId(10)),
            "clicking text inside a stroked-only border drawn on top must immediately select the text"
        );
    }

    #[test]
    fn text_inside_filled_card_drawn_after_text_still_hits_text_first() {
        // Even if a filled card background or semi-transparent overlay is drawn at higher z-order,
        // clicking directly on text must select the text.
        let nodes = vec![
            text_node(
                11,
                Rect::new(70.0, 190.0, 260.0, 212.0),
                "1. Morfologia del Nome",
                Color::BLACK,
            ),
            rect_vector(
                21,
                Rect::new(50.0, 170.0, 290.0, 250.0),
                Some(Color::rgba(255, 255, 255, 180)),
                Some((Color::rgb(200, 200, 200), 1.0)),
            ),
        ];

        assert_eq!(
            hit_test_nodes(&nodes, A4, Point::new(150.0, 200.0)),
            Some(NodeId(11))
        );
    }

    #[test]
    fn clicking_directly_on_hollow_border_stroke_selects_the_border() {
        let nodes = vec![rect_vector(
            20,
            Rect::new(30.0, 40.0, 565.0, 340.0),
            None,
            Some((Color::rgb(30, 50, 80), 2.0)),
        )];

        // Right on the top stroke edge (y = 40.5)
        assert_eq!(
            hit_test_nodes(&nodes, A4, Point::new(200.0, 40.5)),
            Some(NodeId(20))
        );
    }

    #[test]
    fn nested_filled_cards_prefer_smaller_inner_card_over_outer_card() {
        let nodes = vec![
            // Inner card (smaller) drawn BEFORE outer card (larger)
            rect_vector(
                30,
                Rect::new(60.0, 180.0, 280.0, 240.0),
                Some(Color::rgb(245, 247, 250)),
                Some((Color::rgb(200, 200, 200), 1.0)),
            ),
            rect_vector(
                31,
                Rect::new(30.0, 40.0, 565.0, 340.0),
                Some(Color::WHITE),
                Some((Color::BLACK, 1.5)),
            ),
        ];

        assert_eq!(
            hit_test_nodes(&nodes, A4, Point::new(150.0, 210.0)),
            Some(NodeId(30)),
            "smaller inner card must win over much larger enclosing outer card"
        );
    }

    #[test]
    fn full_page_white_background_loses_to_all_foreground_elements_but_hits_empty_margin() {
        let nodes = vec![
            text_node(
                10,
                Rect::new(60.0, 90.0, 260.0, 115.0),
                "Heading",
                Color::BLACK,
            ),
            // Full-page white background placed LAST (worst-case z-order)
            rect_vector(99, A4, Some(Color::WHITE), None),
        ];

        assert_eq!(
            hit_test_nodes(&nodes, A4, Point::new(120.0, 100.0)),
            Some(NodeId(10)),
            "foreground text must beat full-page white background"
        );
        assert_eq!(
            hit_test_nodes(&nodes, A4, Point::new(500.0, 750.0)),
            Some(NodeId(99)),
            "clicking empty area with only full-page background still hits background"
        );
    }

    // --- NEGATIVE CASES (MUST NOT HIT / MUST IGNORE INVISIBLE OR HOLLOW AREAS) ---

    #[test]
    fn clicking_hollow_interior_of_stroked_only_border_must_not_hit() {
        let nodes = vec![rect_vector(
            20,
            Rect::new(30.0, 40.0, 565.0, 340.0),
            None,
            Some((Color::rgb(30, 50, 80), 2.0)),
        )];

        // Dead center of the hollow rectangle (far from all 4 border edges)
        assert_eq!(
            hit_test_nodes(&nodes, A4, Point::new(300.0, 190.0)),
            None,
            "empty interior of a stroked-only border must NOT be hit"
        );
    }

    #[test]
    fn invisible_transparent_vector_path_must_never_hit() {
        let nodes = vec![
            // Alpha = 0 fill, no stroke
            rect_vector(
                1,
                Rect::new(20.0, 20.0, 400.0, 400.0),
                Some(Color::TRANSPARENT),
                None,
            ),
            // Alpha = 0 fill AND alpha = 0 stroke
            rect_vector(
                2,
                Rect::new(20.0, 20.0, 400.0, 400.0),
                Some(Color::TRANSPARENT),
                Some((Color::TRANSPARENT, 3.0)),
            ),
            // Zero-width stroke, no fill
            rect_vector(
                3,
                Rect::new(20.0, 20.0, 400.0, 400.0),
                None,
                Some((Color::BLACK, 0.0)),
            ),
        ];

        assert_eq!(
            hit_test_nodes(&nodes, A4, Point::new(100.0, 100.0)),
            None,
            "completely invisible vector paths must never intercept clicks"
        );
    }

    #[test]
    fn invisible_or_whitespace_only_text_block_must_never_hit() {
        let nodes = vec![
            text_node(
                1,
                Rect::new(50.0, 50.0, 250.0, 80.0),
                "   \t  ",
                Color::BLACK,
            ),
            text_node(
                2,
                Rect::new(50.0, 50.0, 250.0, 80.0),
                "Hidden OCR",
                Color::TRANSPARENT,
            ),
        ];

        assert_eq!(
            hit_test_nodes(&nodes, A4, Point::new(100.0, 65.0)),
            None,
            "whitespace-only or transparent text blocks must never intercept clicks"
        );
    }

    #[test]
    fn zero_opacity_image_and_group_must_never_hit() {
        let nodes = vec![
            SceneNode::Image(ImageNode {
                id: NodeId(50),
                origin: None,
                dirty: false,
                image_ref: ImageResourceId(1),
                transform: Affine::scale(200.0),
                clip_path: None,
                opacity: 0.0,
            }),
            SceneNode::Group(GroupNode {
                id: NodeId(51),
                origin: None,
                dirty: false,
                transform: Affine::IDENTITY,
                clip_path: None,
                opacity: 0.0,
                children: vec![rect_vector(
                    52,
                    Rect::new(0.0, 0.0, 200.0, 200.0),
                    Some(Color::BLACK),
                    None,
                )],
            }),
        ];

        assert_eq!(hit_test_nodes(&nodes, A4, Point::new(50.0, 50.0)), None);
    }

    #[test]
    fn clicking_outside_filled_triangle_but_inside_its_bbox_must_not_hit() {
        // Right triangle occupying bottom-right half of [100..200] x [100..200].
        let tri = SceneNode::VectorPath(VectorPathNode {
            id: NodeId(77),
            origin: None,
            dirty: false,
            subpaths: vec![EditableSubpath {
                points: vec![
                    AnchorPoint::corner(Point::new(200.0, 100.0)),
                    AnchorPoint::corner(Point::new(200.0, 200.0)),
                    AnchorPoint::corner(Point::new(100.0, 200.0)),
                ],
                closed: true,
            }],
            fill: Some(Paint::Solid(Color::rgb(220, 40, 40))),
            stroke: None,
            transform: Affine::IDENTITY,
            clip_path: None,
        });

        // Top-left corner (110, 110) is inside the bbox [100..200]x[100..200] but OUTSIDE the triangle!
        assert_eq!(
            hit_test_nodes(std::slice::from_ref(&tri), A4, Point::new(110.0, 110.0)),
            None
        );
        // Bottom-right interior (180, 180) is INSIDE the triangle!
        assert_eq!(
            hit_test_nodes(&[tri], A4, Point::new(180.0, 180.0)),
            Some(NodeId(77))
        );
    }

    #[test]
    fn nan_or_infinite_pointer_coordinates_return_none() {
        let nodes = vec![rect_vector(1, A4, Some(Color::BLACK), None)];
        assert_eq!(hit_test_nodes(&nodes, A4, Point::new(f64::NAN, 10.0)), None);
        assert_eq!(
            hit_test_nodes(&nodes, A4, Point::new(10.0, f64::INFINITY)),
            None
        );
    }
}
