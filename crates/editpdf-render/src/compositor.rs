use std::collections::{HashMap, VecDeque};

use editpdf_model::{
    Color, LineCap, LineJoin, NodeId, Page, PageId, Paint, ResourceStore, SceneNode, StrokeStyle,
    TableNode, TextBlockNode, VectorPathNode,
};
use kurbo::{Affine, BezPath, PathEl, Rect};
use tiny_skia::{
    BlendMode, FillRule, FilterQuality, IntSize, PathBuilder, Pixmap, PixmapPaint, Stroke,
    StrokeDash, Transform,
};

use crate::error::RenderError;

/// Maximum rasterized dimension (width or height in device pixels) for the live overlay layer,
/// matching the background worker cap.
const MAX_LIVE_DIMENSION: f32 = 8192.0;

/// Unique cache lookup key identifying a rasterized page tile at a quantized zoom bucket.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub struct TileKey {
    /// Identifier of the page being rendered.
    pub page_id: PageId,
    /// Quantized zoom level bucket (e.g. percentage or fixed-point scale).
    pub zoom_bucket: u32,
    /// Horizontal tile grid coordinate.
    pub tile_x: u32,
    /// Vertical tile grid coordinate.
    pub tile_y: u32,
}

/// Premultiplied or straight RGBA8 pixel buffer for a single cached tile.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RenderedTile {
    /// Tile width in device pixels.
    pub width: u32,
    /// Tile height in device pixels.
    pub height: u32,
    /// Raw RGBA8 pixel data (`width * height * 4` bytes).
    pub pixels_rgba: Vec<u8>,
}

/// Bounded least-recently-used (LRU) cache of rasterized background [`RenderedTile`]s.
#[derive(Debug)]
pub struct TileCache {
    max_entries: usize,
    entries: HashMap<TileKey, RenderedTile>,
    order: VecDeque<TileKey>,
}

impl TileCache {
    /// Creates an empty [`TileCache`] bounded to at most `max_entries` tiles.
    pub fn new(max_entries: usize) -> Self {
        Self {
            max_entries,
            entries: HashMap::with_capacity(max_entries),
            order: VecDeque::with_capacity(max_entries),
        }
    }

    /// Looks up a cached tile and promotes it to most-recently-used position.
    pub fn get(&mut self, key: &TileKey) -> Option<&RenderedTile> {
        if !self.entries.contains_key(key) {
            return None;
        }
        if let Some(pos) = self.order.iter().position(|k| k == key) {
            self.order.remove(pos);
        }
        self.order.push_back(*key);
        self.entries.get(key)
    }

    /// Inserts or updates a tile, evicting the least-recently-used entry if at capacity.
    pub fn insert(&mut self, key: TileKey, tile: RenderedTile) {
        if self.max_entries == 0 {
            return;
        }

        if let std::collections::hash_map::Entry::Occupied(mut entry) = self.entries.entry(key) {
            entry.insert(tile);
            if let Some(pos) = self.order.iter().position(|k| *k == key) {
                self.order.remove(pos);
            }
            self.order.push_back(key);
            return;
        }

        while self.entries.len() >= self.max_entries {
            if let Some(oldest) = self.order.pop_front() {
                self.entries.remove(&oldest);
            } else {
                break;
            }
        }

        self.entries.insert(key, tile);
        self.order.push_back(key);
    }

    /// Removes all cached tiles belonging to `page_id`.
    pub fn invalidate_page(&mut self, page_id: PageId) {
        tracing::trace!(?page_id, "invalidating cached tiles for page");
        self.entries.retain(|key, _| key.page_id != page_id);
        self.order.retain(|key| key.page_id != page_id);
    }

    /// Returns the current number of cached tiles.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` if the cache holds no tiles.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Two-layer 60 FPS hybrid compositor combining cached `hayro` background tiles (Layer 1)
/// with live `tiny-skia` / canvas rendering of active nodes (Layer 2).
#[derive(Debug)]
pub struct HybridCompositor {
    cache: TileCache,
    active_nodes: Vec<NodeId>,
}

impl HybridCompositor {
    /// Creates a new [`HybridCompositor`] with a [`TileCache`] bounded to `max_cache_entries`.
    pub fn new(max_cache_entries: usize) -> Self {
        Self {
            cache: TileCache::new(max_cache_entries),
            active_nodes: Vec::new(),
        }
    }

    /// Updates the set of scene nodes currently being interactively edited on the live layer.
    pub fn set_active_nodes(&mut self, nodes: Vec<NodeId>) {
        self.active_nodes = nodes;
    }

    /// Invalidates all background tiles cached for `page_id`.
    pub fn invalidate_page(&mut self, page_id: PageId) {
        self.cache.invalidate_page(page_id);
    }

    /// Returns the slice of node IDs currently rendered on the live overlay layer.
    pub fn active_nodes(&self) -> &[NodeId] {
        &self.active_nodes
    }

    /// Returns an immutable reference to the underlying [`TileCache`].
    pub fn cache(&self) -> &TileCache {
        &self.cache
    }

    /// Returns a mutable reference to the underlying [`TileCache`].
    pub fn cache_mut(&mut self) -> &mut TileCache {
        &mut self.cache
    }
}

/// Renders all dirty and actively-edited scene nodes of `page` onto a transparent RGBA8
/// live-overlay [`RenderedTile`] using `tiny-skia`.
pub fn render_live_layer(
    page: &Page,
    resources: &ResourceStore,
    scale: f32,
    active_nodes: &[NodeId],
) -> Result<RenderedTile, RenderError> {
    if !scale.is_finite() || scale <= 0.0 {
        return Err(RenderError::Rasterize(format!(
            "invalid live-layer scale factor: {scale}"
        )));
    }

    let page_w = page.media_box.width() as f32;
    let page_h = page.media_box.height() as f32;
    if !page_w.is_finite() || !page_h.is_finite() || page_w <= 0.0 || page_h <= 0.0 {
        return Err(RenderError::Rasterize(format!(
            "invalid page media_box dimensions: {page_w}x{page_h}"
        )));
    }

    let width = (page_w * scale).round().clamp(1.0, MAX_LIVE_DIMENSION) as u32;
    let height = (page_h * scale).round().clamp(1.0, MAX_LIVE_DIMENSION) as u32;

    let mut pixmap = Pixmap::new(width, height).ok_or_else(|| {
        RenderError::Rasterize(format!(
            "failed to allocate live-layer pixmap of size {width}x{height}"
        ))
    })?;

    let scale_x = width as f32 / page_w;
    let scale_y = height as f32 / page_h;
    let base_transform = Transform::from_scale(scale_x, scale_y);

    for node in &page.nodes {
        render_scene_node(
            &mut pixmap,
            node,
            resources,
            base_transform,
            active_nodes,
            false,
        );
    }

    let pixels_rgba = unpremultiply_rgba(pixmap.data());
    Ok(RenderedTile {
        width,
        height,
        pixels_rgba,
    })
}

/// Alpha-composites a straight RGBA8 `foreground` layer over a straight RGBA8 `background` layer
/// using standard Porter-Duff `src-over` blending.
pub fn composite_layers(
    background: &RenderedTile,
    foreground: &RenderedTile,
) -> Result<RenderedTile, RenderError> {
    if background.width != foreground.width || background.height != foreground.height {
        return Err(RenderError::Rasterize(format!(
            "layer dimension mismatch: background {}x{} vs foreground {}x{}",
            background.width, background.height, foreground.width, foreground.height
        )));
    }

    let expected_len = (background.width as usize)
        .checked_mul(background.height as usize)
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or_else(|| RenderError::Rasterize("layer byte size overflow".to_owned()))?;

    if background.pixels_rgba.len() != expected_len || foreground.pixels_rgba.len() != expected_len
    {
        return Err(RenderError::Rasterize(format!(
            "layer buffer size mismatch: expected {expected_len} bytes, got background {} and foreground {}",
            background.pixels_rgba.len(),
            foreground.pixels_rgba.len()
        )));
    }

    let mut out = vec![0u8; expected_len];
    for ((bg, fg), dst) in background
        .pixels_rgba
        .as_chunks::<4>()
        .0
        .iter()
        .zip(foreground.pixels_rgba.as_chunks::<4>().0.iter())
        .zip(out.as_chunks_mut::<4>().0.iter_mut())
    {
        let sa = fg[3];
        if sa == 0 {
            dst.copy_from_slice(bg);
            continue;
        }
        if sa == 255 {
            dst.copy_from_slice(fg);
            continue;
        }

        let sa_f = f32::from(sa) / 255.0;
        let da_f = f32::from(bg[3]) / 255.0;
        let inv_sa = 1.0 - sa_f;
        let out_a = sa_f + da_f * inv_sa;

        if out_a <= 0.0 {
            dst.copy_from_slice(&[0, 0, 0, 0]);
        } else {
            for c in 0..3 {
                let sc = f32::from(fg[c]);
                let dc = f32::from(bg[c]);
                let blended = (sc * sa_f + dc * da_f * inv_sa) / out_a;
                dst[c] = blended.round().clamp(0.0, 255.0) as u8;
            }
            dst[3] = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
        }
    }

    Ok(RenderedTile {
        width: background.width,
        height: background.height,
        pixels_rgba: out,
    })
}

fn render_scene_node(
    pixmap: &mut Pixmap,
    node: &SceneNode,
    resources: &ResourceStore,
    parent_transform: Transform,
    active_nodes: &[NodeId],
    parent_active: bool,
) {
    let is_active = parent_active || node.is_dirty() || active_nodes.contains(&node.id());

    match node {
        SceneNode::Group(group) => {
            let group_transform = parent_transform.pre_concat(affine_to_skia(group.transform));
            for child in &group.children {
                render_scene_node(
                    pixmap,
                    child,
                    resources,
                    group_transform,
                    active_nodes,
                    is_active,
                );
            }
        }
        SceneNode::VectorPath(path_node) if is_active => {
            render_vector_path(pixmap, path_node, parent_transform);
        }
        SceneNode::Image(img_node) if is_active => {
            render_image_node(pixmap, node, img_node, resources, parent_transform);
        }
        SceneNode::TextBlock(tb) if is_active => {
            render_text_block_placeholder(pixmap, tb, parent_transform);
        }
        SceneNode::Table(table) if is_active => {
            render_table_placeholder(pixmap, table, parent_transform);
        }
        _ => {}
    }
}

fn render_vector_path(
    pixmap: &mut Pixmap,
    path_node: &VectorPathNode,
    parent_transform: Transform,
) {
    let bez = path_node.to_bez_path();
    let Some(skia_path) = bez_path_to_skia(&bez) else {
        return;
    };

    let transform = parent_transform.pre_concat(affine_to_skia(path_node.transform));

    if let Some(Paint::Solid(color)) = path_node.fill {
        let paint = solid_paint(color);
        pixmap.fill_path(&skia_path, &paint, FillRule::Winding, transform, None);
    }

    if let Some(stroke_style) = &path_node.stroke {
        let Paint::Solid(color) = stroke_style.paint;
        let paint = solid_paint(color);
        let stroke = to_skia_stroke(stroke_style);
        pixmap.stroke_path(&skia_path, &paint, &stroke, transform, None);
    }
}

fn render_image_node(
    pixmap: &mut Pixmap,
    node: &SceneNode,
    img_node: &editpdf_model::ImageNode,
    resources: &ResourceStore,
    parent_transform: Transform,
) {
    let opacity = img_node.opacity.clamp(0.0, 1.0);

    if let Some(res) = resources.image(img_node.image_ref)
        && res.mime_type == "image/x-raw-rgba"
        && res.width > 0
        && res.height > 0
    {
        let expected = (res.width as usize)
            .saturating_mul(res.height as usize)
            .saturating_mul(4);
        if res.data.len() == expected
            && let Some(size) = IntSize::from_wh(res.width, res.height)
            && let Some(src_pixmap) = Pixmap::from_vec(premultiply_rgba(&res.data), size)
        {
            let img_to_unit =
                Transform::from_scale(1.0 / res.width as f32, 1.0 / res.height as f32);
            let ts = parent_transform
                .pre_concat(affine_to_skia(img_node.transform))
                .pre_concat(img_to_unit);
            let paint = PixmapPaint {
                opacity,
                blend_mode: BlendMode::SourceOver,
                quality: FilterQuality::Bilinear,
            };
            pixmap.draw_pixmap(0, 0, src_pixmap.as_ref(), &paint, ts, None);
            return;
        }
    }

    // Fallback: draw a crisp translucent placeholder framed rectangle at `node.bounds()`.
    if let Some(bounds) = node.bounds() {
        let fill_alpha = (64.0 * opacity).round().clamp(0.0, 255.0) as u8;
        let stroke_alpha = (210.0 * opacity).round().clamp(0.0, 255.0) as u8;
        draw_rect_fill_and_stroke(
            pixmap,
            bounds,
            Color::rgba(70, 140, 220, fill_alpha),
            Color::rgba(40, 100, 185, stroke_alpha),
            1.5,
            parent_transform,
        );
    }
}

fn render_text_block_placeholder(
    pixmap: &mut Pixmap,
    tb: &TextBlockNode,
    parent_transform: Transform,
) {
    let rect = tb.transform.transform_rect_bbox(tb.bounds);
    draw_rect_fill_and_stroke(
        pixmap,
        rect,
        Color::rgba(59, 130, 246, 45),
        Color::rgba(37, 99, 235, 200),
        1.0,
        parent_transform,
    );

    let line_count = tb.paragraphs.len().max(1);
    let inset_x = (rect.width() * 0.08).min(6.0);
    let x0 = (rect.x0 + inset_x) as f32;
    let x1 = (rect.x1 - inset_x) as f32;
    if x1 <= x0 {
        return;
    }

    let step = rect.height() / (line_count as f64 + 1.0);
    let mut pb = PathBuilder::new();
    for i in 1..=line_count {
        let y = (rect.y0 + step * i as f64) as f32;
        pb.move_to(x0, y);
        pb.line_to(x1, y);
    }
    if let Some(path) = pb.finish() {
        let paint = solid_paint(Color::rgba(30, 64, 175, 190));
        let stroke = Stroke {
            width: 1.25,
            ..Stroke::default()
        };
        pixmap.stroke_path(&path, &paint, &stroke, parent_transform, None);
    }
}

fn render_table_placeholder(pixmap: &mut Pixmap, table: &TableNode, parent_transform: Transform) {
    let bounds = table.bounds;
    draw_rect_fill_and_stroke(
        pixmap,
        bounds,
        Color::rgba(16, 185, 129, 32),
        Color::rgba(5, 150, 105, 210),
        1.25,
        parent_transform,
    );

    let mut pb = PathBuilder::new();
    let mut x = bounds.x0;
    for w in &table.col_widths {
        x += *w;
        if x > bounds.x0 && x < bounds.x1 {
            pb.move_to(x as f32, bounds.y0 as f32);
            pb.line_to(x as f32, bounds.y1 as f32);
        }
    }

    let mut y = bounds.y0;
    for h in &table.row_heights {
        y += *h;
        if y > bounds.y0 && y < bounds.y1 {
            pb.move_to(bounds.x0 as f32, y as f32);
            pb.line_to(bounds.x1 as f32, y as f32);
        }
    }

    if let Some(grid_path) = pb.finish() {
        let paint = solid_paint(Color::rgba(5, 150, 105, 190));
        let stroke = Stroke {
            width: 1.0,
            ..Stroke::default()
        };
        pixmap.stroke_path(&grid_path, &paint, &stroke, parent_transform, None);
    }
}

fn draw_rect_fill_and_stroke(
    pixmap: &mut Pixmap,
    rect: Rect,
    fill_color: Color,
    stroke_color: Color,
    stroke_width: f32,
    transform: Transform,
) {
    let Some(skia_rect) = tiny_skia::Rect::from_ltrb(
        rect.x0 as f32,
        rect.y0 as f32,
        rect.x1 as f32,
        rect.y1 as f32,
    ) else {
        return;
    };

    let fill_paint = solid_paint(fill_color);
    pixmap.fill_rect(skia_rect, &fill_paint, transform, None);

    let mut pb = PathBuilder::new();
    pb.push_rect(skia_rect);
    if let Some(border_path) = pb.finish() {
        let stroke_paint = solid_paint(stroke_color);
        let stroke = Stroke {
            width: stroke_width,
            ..Stroke::default()
        };
        pixmap.stroke_path(&border_path, &stroke_paint, &stroke, transform, None);
    }
}

fn affine_to_skia(affine: Affine) -> Transform {
    let [a, b, c, d, e, f] = affine.as_coeffs();
    Transform::from_row(a as f32, b as f32, c as f32, d as f32, e as f32, f as f32)
}

fn bez_path_to_skia(bez: &BezPath) -> Option<tiny_skia::Path> {
    let mut pb = PathBuilder::new();
    for el in bez.elements() {
        match *el {
            PathEl::MoveTo(p) => pb.move_to(p.x as f32, p.y as f32),
            PathEl::LineTo(p) => pb.line_to(p.x as f32, p.y as f32),
            PathEl::QuadTo(p1, p2) => {
                pb.quad_to(p1.x as f32, p1.y as f32, p2.x as f32, p2.y as f32);
            }
            PathEl::CurveTo(p1, p2, p3) => {
                pb.cubic_to(
                    p1.x as f32,
                    p1.y as f32,
                    p2.x as f32,
                    p2.y as f32,
                    p3.x as f32,
                    p3.y as f32,
                );
            }
            PathEl::ClosePath => pb.close(),
        }
    }
    pb.finish()
}

fn solid_paint(color: Color) -> tiny_skia::Paint<'static> {
    let mut paint = tiny_skia::Paint::default();
    paint.set_color_rgba8(color.r, color.g, color.b, color.a);
    paint.anti_alias = true;
    paint
}

fn to_skia_stroke(style: &StrokeStyle) -> Stroke {
    let dash = if style.dash_pattern.len() >= 2 {
        let mut pattern: Vec<f32> = style.dash_pattern.iter().map(|v| *v as f32).collect();
        if pattern.len() % 2 != 0 {
            let copy = pattern.clone();
            pattern.extend(copy);
        }
        StrokeDash::new(pattern, style.dash_offset as f32)
    } else {
        None
    };

    Stroke {
        width: style.width.max(0.0) as f32,
        miter_limit: style.miter_limit.max(0.0) as f32,
        line_cap: match style.line_cap {
            LineCap::Butt => tiny_skia::LineCap::Butt,
            LineCap::Round => tiny_skia::LineCap::Round,
            LineCap::Square => tiny_skia::LineCap::Square,
        },
        line_join: match style.line_join {
            LineJoin::Miter => tiny_skia::LineJoin::Miter,
            LineJoin::Round => tiny_skia::LineJoin::Round,
            LineJoin::Bevel => tiny_skia::LineJoin::Bevel,
        },
        dash,
    }
}

fn premultiply_rgba(straight: &[u8]) -> Vec<u8> {
    let mut premul = Vec::with_capacity(straight.len());
    for px in straight.as_chunks::<4>().0 {
        let a = px[3];
        if a == 255 {
            premul.extend_from_slice(px);
        } else if a == 0 {
            premul.extend_from_slice(&[0, 0, 0, 0]);
        } else {
            let af = f32::from(a) / 255.0;
            premul.push((f32::from(px[0]) * af).round().clamp(0.0, 255.0) as u8);
            premul.push((f32::from(px[1]) * af).round().clamp(0.0, 255.0) as u8);
            premul.push((f32::from(px[2]) * af).round().clamp(0.0, 255.0) as u8);
            premul.push(a);
        }
    }
    premul
}

fn unpremultiply_rgba(premul: &[u8]) -> Vec<u8> {
    let mut straight = Vec::with_capacity(premul.len());
    for px in premul.as_chunks::<4>().0 {
        let a = px[3];
        if a == 0 || a == 255 {
            straight.extend_from_slice(px);
        } else {
            let inv_a = 255.0 / f32::from(a);
            straight.push((f32::from(px[0]) * inv_a).round().clamp(0.0, 255.0) as u8);
            straight.push((f32::from(px[1]) * inv_a).round().clamp(0.0, 255.0) as u8);
            straight.push((f32::from(px[2]) * inv_a).round().clamp(0.0, 255.0) as u8);
            straight.push(a);
        }
    }
    straight
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_tile(fill: u8) -> RenderedTile {
        RenderedTile {
            width: 2,
            height: 2,
            pixels_rgba: vec![fill; 16],
        }
    }

    #[test]
    fn tile_cache_evicts_least_recently_used_entry() {
        let mut cache = TileCache::new(2);
        let k1 = TileKey {
            page_id: PageId(1),
            zoom_bucket: 100,
            tile_x: 0,
            tile_y: 0,
        };
        let k2 = TileKey {
            page_id: PageId(1),
            zoom_bucket: 100,
            tile_x: 1,
            tile_y: 0,
        };
        let k3 = TileKey {
            page_id: PageId(1),
            zoom_bucket: 100,
            tile_x: 0,
            tile_y: 1,
        };

        cache.insert(k1, sample_tile(1));
        cache.insert(k2, sample_tile(2));
        assert_eq!(cache.len(), 2);

        // Touch k1 so k2 becomes least-recently-used.
        assert!(cache.get(&k1).is_some());

        // Inserting k3 must evict k2 while preserving k1.
        cache.insert(k3, sample_tile(3));
        assert_eq!(cache.len(), 2);
        assert!(cache.get(&k1).is_some());
        assert!(cache.get(&k2).is_none());
        assert!(cache.get(&k3).is_some());
    }

    #[test]
    fn invalidate_page_removes_only_matching_page_tiles() {
        let mut compositor = HybridCompositor::new(8);
        let p1_tile_a = TileKey {
            page_id: PageId(1),
            zoom_bucket: 100,
            tile_x: 0,
            tile_y: 0,
        };
        let p1_tile_b = TileKey {
            page_id: PageId(1),
            zoom_bucket: 150,
            tile_x: 1,
            tile_y: 1,
        };
        let p2_tile = TileKey {
            page_id: PageId(2),
            zoom_bucket: 100,
            tile_x: 0,
            tile_y: 0,
        };

        compositor.cache_mut().insert(p1_tile_a, sample_tile(10));
        compositor.cache_mut().insert(p1_tile_b, sample_tile(11));
        compositor.cache_mut().insert(p2_tile, sample_tile(20));
        assert_eq!(compositor.cache().len(), 3);

        compositor.invalidate_page(PageId(1));
        assert_eq!(compositor.cache().len(), 1);
        assert!(compositor.cache_mut().get(&p1_tile_a).is_none());
        assert!(compositor.cache_mut().get(&p1_tile_b).is_none());
        assert!(compositor.cache_mut().get(&p2_tile).is_some());
    }

    #[test]
    fn render_live_layer_paints_dirty_vector_path() {
        use editpdf_model::{AnchorPoint, EditableSubpath};
        use kurbo::Point;

        let mut page = Page::new_from_source(PageId(1), 0, Rect::new(0.0, 0.0, 100.0, 100.0));
        page.nodes.push(SceneNode::VectorPath(VectorPathNode {
            id: NodeId(7),
            origin: None,
            dirty: true,
            subpaths: vec![EditableSubpath {
                points: vec![
                    AnchorPoint::corner(Point::new(20.0, 20.0)),
                    AnchorPoint::corner(Point::new(60.0, 20.0)),
                    AnchorPoint::corner(Point::new(60.0, 60.0)),
                    AnchorPoint::corner(Point::new(20.0, 60.0)),
                ],
                closed: true,
            }],
            fill: Some(Paint::Solid(Color::rgba(220, 40, 40, 255))),
            stroke: None,
            transform: Affine::IDENTITY,
            clip_path: None,
        }));

        let resources = ResourceStore::new();
        let tile = render_live_layer(&page, &resources, 1.0, &[]).expect("live render succeeds");
        assert_eq!(tile.width, 100);
        assert_eq!(tile.height, 100);

        // Pixel at (40, 40) is inside the filled square.
        let inside_idx = (40 * 100 + 40) * 4;
        assert_eq!(tile.pixels_rgba[inside_idx], 220);
        assert_eq!(tile.pixels_rgba[inside_idx + 1], 40);
        assert_eq!(tile.pixels_rgba[inside_idx + 2], 40);
        assert_eq!(tile.pixels_rgba[inside_idx + 3], 255);

        // Pixel at (5, 5) is outside the square and must remain transparent.
        let outside_idx = (5 * 100 + 5) * 4;
        assert_eq!(
            &tile.pixels_rgba[outside_idx..outside_idx + 4],
            &[0, 0, 0, 0]
        );
    }

    #[test]
    fn composite_layers_blends_foreground_over_white() {
        let white_bg = RenderedTile {
            width: 1,
            height: 1,
            pixels_rgba: vec![255, 255, 255, 255],
        };
        // ~50% opaque red (alpha = 128).
        let red_fg = RenderedTile {
            width: 1,
            height: 1,
            pixels_rgba: vec![255, 0, 0, 128],
        };

        let blended = composite_layers(&white_bg, &red_fg).expect("composite succeeds");
        assert_eq!(blended.width, 1);
        assert_eq!(blended.height, 1);
        assert_eq!(blended.pixels_rgba[0], 255);
        assert!((126..=128).contains(&blended.pixels_rgba[1]));
        assert!((126..=128).contains(&blended.pixels_rgba[2]));
        assert_eq!(blended.pixels_rgba[3], 255);

        // Mismatched dimensions must return an error.
        let mismatched = RenderedTile {
            width: 2,
            height: 1,
            pixels_rgba: vec![0; 8],
        };
        assert!(matches!(
            composite_layers(&white_bg, &mismatched),
            Err(RenderError::Rasterize(_))
        ));
    }
}
