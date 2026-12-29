use std::collections::HashMap;
use std::sync::Arc;

use editpdf_model::{
    AnchorPoint, Color, EditableSubpath, ImageNode, ImageResource, ImageResourceId, LineCap,
    LineJoin, NodeId, Paint, Paragraph, ReflowMode, SceneNode, StreamOrigin, StrokeStyle,
    TextBlockNode, TextRun, TextStyle, VectorPathNode,
};
use hayro_interpret::font::GlyphRun;
use hayro_interpret::hayro_cmap::BfString;
use hayro_interpret::hayro_syntax::Filter;
use hayro_interpret::{
    BlendMode, CacheKey, ClipPath, Device, DrawMode, DrawProps, Image, ImageDrawProps,
    Paint as HayroPaint, SoftMask, StrokeProps,
};
use kurbo::{Affine, BezPath, Cap, Join, PathEl, Point, Rect, Shape};

/// Interpreter device that records PDF drawing commands into [`SceneNode`]s
/// while tracking content-stream provenance (`StreamOrigin`) and deduplicating
/// image resources.
#[derive(Debug)]
pub struct SceneGraphBuilderDevice {
    page_index: usize,
    /// Index of the content stream currently being interpreted on the page.
    pub current_stream_index: usize,
    /// Zero-based operator index within [`Self::current_stream_index`].
    pub current_op_index: usize,
    next_node_id: u64,
    next_image_id: u64,
    clip_stack: Vec<BezPath>,
    opacity_stack: Vec<f32>,
    nodes: Vec<SceneNode>,
    image_cache: HashMap<u128, ImageResourceId>,
    extracted_images: Vec<ImageResource>,
}

impl SceneGraphBuilderDevice {
    /// Creates a new builder targeting the given zero-based `page_index`.
    #[must_use]
    pub fn new(page_index: usize) -> Self {
        Self::with_id_offsets(page_index, 1, 1)
    }

    /// Creates a new builder with custom starting IDs for allocated nodes and image resources.
    #[must_use]
    pub fn with_id_offsets(page_index: usize, next_node_id: u64, next_image_id: u64) -> Self {
        Self {
            page_index,
            current_stream_index: 0,
            current_op_index: 0,
            next_node_id: next_node_id.max(1),
            next_image_id: next_image_id.max(1),
            clip_stack: Vec::new(),
            opacity_stack: Vec::new(),
            nodes: Vec::new(),
            image_cache: HashMap::new(),
            extracted_images: Vec::new(),
        }
    }

    /// Returns the zero-based index of the page being interpreted.
    #[must_use]
    pub fn page_index(&self) -> usize {
        self.page_index
    }

    /// Appends an extracted [`SceneNode`] in z-order.
    pub fn push_node(&mut self, node: SceneNode) {
        self.nodes.push(node);
    }

    /// Consumes the builder and returns all extracted [`SceneNode`]s in drawing order.
    #[must_use]
    pub fn finish(self) -> Vec<SceneNode> {
        self.nodes
    }

    /// Consumes the builder and returns both the extracted [`SceneNode`]s and
    /// deduplicated [`ImageResource`]s discovered on the page.
    #[must_use]
    pub fn finish_with_resources(self) -> (Vec<SceneNode>, Vec<ImageResource>) {
        (self.nodes, self.extracted_images)
    }

    fn alloc_node_id(&mut self) -> NodeId {
        let id = NodeId(self.next_node_id);
        self.next_node_id += 1;
        id
    }

    fn next_origin(&mut self) -> StreamOrigin {
        let op = self.current_op_index;
        self.current_op_index += 1;
        StreamOrigin {
            content_stream_index: self.current_stream_index,
            op_range: op..(op + 1),
            xobject_path: Vec::new(),
        }
    }

    fn current_clip(&self) -> Option<BezPath> {
        self.clip_stack.last().cloned()
    }

    fn current_opacity(&self) -> f32 {
        self.opacity_stack
            .iter()
            .copied()
            .fold(1.0_f32, |acc, v| acc * v)
    }
}

impl<'a> Device<'a> for SceneGraphBuilderDevice {
    fn draw_path(&mut self, path: &BezPath, props: DrawProps<'a>, draw_mode: &DrawMode) {
        if matches!(draw_mode, DrawMode::Invisible) {
            return;
        }

        let opacity = self.current_opacity();
        if opacity <= 0.005 {
            return;
        }

        let subpaths = bez_path_to_subpaths(path);
        if subpaths.is_empty() {
            return;
        }

        let paint = apply_opacity_to_paint(convert_paint(&props.paint), opacity);
        let (fill, stroke) = match draw_mode {
            DrawMode::Fill(_) => (Some(paint), None),
            DrawMode::Stroke(stroke_props) => (None, Some(convert_stroke(paint, stroke_props))),
            DrawMode::FillAndStroke(_, stroke_props) => {
                (Some(paint), Some(convert_stroke(paint, stroke_props)))
            }
            DrawMode::Invisible => return,
        };

        let fill_visible = matches!(fill, Some(Paint::Solid(c)) if c.a > 0);
        let stroke_visible = matches!(
            &stroke,
            Some(s) if s.width > 0.0 && matches!(s.paint, Paint::Solid(c) if c.a > 0)
        );
        if !fill_visible && !stroke_visible {
            return;
        }

        let id = self.alloc_node_id();
        let origin = self.next_origin();
        let clip_path = self.current_clip();

        self.nodes.push(SceneNode::VectorPath(VectorPathNode {
            id,
            origin: Some(origin),
            dirty: false,
            subpaths,
            fill,
            stroke,
            transform: props.transform,
            clip_path,
        }));
    }

    fn push_clip_path(&mut self, clip_path: &ClipPath) {
        self.clip_stack.push(clip_path.path.clone());
    }

    fn push_transparency_group(
        &mut self,
        opacity: f32,
        _mask: Option<SoftMask<'a>>,
        _blend_mode: BlendMode,
    ) {
        self.opacity_stack.push(opacity.clamp(0.0, 1.0));
    }

    fn draw_glyph_run(
        &mut self,
        glyph_run: &GlyphRun<'_, 'a>,
        props: DrawProps<'a>,
        draw_mode: &DrawMode,
    ) {
        if matches!(draw_mode, DrawMode::Invisible) {
            return;
        }

        let opacity = self.current_opacity();
        if opacity <= 0.005 {
            return;
        }

        let glyphs = glyph_run.glyphs();
        if glyphs.is_empty() {
            return;
        }

        let mut text = String::new();
        let mut bounds: Option<Rect> = None;
        let mut font_size_sum = 0.0_f64;
        let mut font_size_count = 0usize;

        for glyph in glyphs {
            if let Some(bf) = glyph.as_unicode() {
                match bf {
                    BfString::Char(ch) => text.push(ch),
                    BfString::String(s) => text.push_str(&s),
                }
            }

            // `glyph.transform()` is in text space scaled by 1 / UNITS_PER_EM (1000).
            // Composing with `props.transform` (the CTM) yields page/device coordinates.
            let full = props.transform * glyph.transform();
            let p_origin = full * Point::new(0.0, 0.0);
            let p_em_top = full * Point::new(0.0, 1000.0);
            let em_height = (p_em_top - p_origin).hypot();
            if em_height.is_finite() && em_height > 0.1 {
                font_size_sum += em_height;
                font_size_count += 1;
            }

            // Approximate glyph box covering typical descender (-200) to ascender (800)
            // and nominal advance width (600) in 1000-unit em space.
            let glyph_rect = full.transform_rect_bbox(Rect::new(0.0, -200.0, 600.0, 800.0));
            bounds = Some(match bounds {
                Some(acc) => acc.union(glyph_rect),
                None => glyph_rect,
            });
        }

        if text.trim().is_empty() {
            return;
        }

        let font_size = if font_size_count > 0 {
            (font_size_sum / font_size_count as f64) as f32
        } else {
            12.0
        };

        let Paint::Solid(color) = apply_opacity_to_paint(convert_paint(&props.paint), opacity);
        if color.a == 0 {
            return;
        }

        let style = TextStyle {
            font_size,
            color,
            ..TextStyle::default()
        };

        let paragraph = Paragraph {
            runs: vec![TextRun { text, style }],
            ..Paragraph::default()
        };

        let id = self.alloc_node_id();
        let origin = self.next_origin();

        self.nodes.push(SceneNode::TextBlock(TextBlockNode {
            id,
            origin: Some(origin),
            extra_origins: Vec::new(),
            dirty: false,
            bounds: bounds.unwrap_or(Rect::ZERO),
            transform: Affine::IDENTITY,
            paragraphs: vec![paragraph],
            reflow_mode: ReflowMode::FixedPosition,
        }));
    }

    fn draw_image(&mut self, image: Image<'a, '_>, props: ImageDrawProps<'a>) {
        let opacity = self.current_opacity();
        if opacity <= 0.005 {
            return;
        }
        let cache_key = image.cache_key();
        let image_ref = if let Some(&existing_id) = self.image_cache.get(&cache_key) {
            existing_id
        } else {
            let (width, height, stream) = match &image {
                Image::Raster(r) => (r.width(), r.height(), r.stream()),
                Image::Stencil(s) => (s.width(), s.height(), s.stream()),
            };

            let mime_type = detect_image_mime_type(&stream.filters()).to_owned();
            let raw_bytes = stream.raw_data().into_owned();

            let resource_id = ImageResourceId(self.next_image_id);
            self.next_image_id += 1;

            self.extracted_images.push(ImageResource {
                id: resource_id,
                data: Arc::new(raw_bytes),
                width,
                height,
                mime_type,
            });
            self.image_cache.insert(cache_key, resource_id);
            resource_id
        };

        let id = self.alloc_node_id();
        let origin = self.next_origin();
        let clip_path = self.current_clip();
        let opacity = self.current_opacity();

        self.nodes.push(SceneNode::Image(ImageNode {
            id,
            origin: Some(origin),
            dirty: false,
            image_ref,
            transform: props.transform,
            clip_path,
            opacity,
        }));
    }

    fn pop_clip(&mut self) {
        self.clip_stack.pop();
    }

    fn pop_transparency_group(&mut self) {
        self.opacity_stack.pop();
    }

    fn draw_rect(&mut self, rect: &Rect, props: DrawProps<'a>, draw_mode: &DrawMode) {
        self.draw_path(&rect.to_path(0.1), props, draw_mode);
    }
}

fn apply_opacity_to_paint(paint: Paint, opacity: f32) -> Paint {
    let alpha_scale = opacity.clamp(0.0, 1.0);
    match paint {
        Paint::Solid(c) => Paint::Solid(Color::rgba(
            c.r,
            c.g,
            c.b,
            (f32::from(c.a) * alpha_scale).round().clamp(0.0, 255.0) as u8,
        )),
    }
}

fn convert_paint(paint: &HayroPaint<'_>) -> Paint {
    match paint {
        HayroPaint::Color(color) => {
            let [r, g, b, a] = color.to_rgba().to_rgba8();
            Paint::Solid(Color::rgba(r, g, b, a))
        }
        HayroPaint::Pattern(_) => Paint::Solid(Color::BLACK),
    }
}

fn convert_stroke(paint: Paint, props: &StrokeProps) -> StrokeStyle {
    let line_cap = match props.line_cap {
        Cap::Butt => LineCap::Butt,
        Cap::Round => LineCap::Round,
        Cap::Square => LineCap::Square,
    };

    let line_join = match props.line_join {
        Join::Miter => LineJoin::Miter,
        Join::Round => LineJoin::Round,
        Join::Bevel => LineJoin::Bevel,
    };

    StrokeStyle {
        paint,
        width: f64::from(props.line_width),
        line_cap,
        line_join,
        miter_limit: f64::from(props.miter_limit),
        dash_pattern: props.dash_array.iter().map(|&d| f64::from(d)).collect(),
        dash_offset: f64::from(props.dash_offset),
    }
}

fn detect_image_mime_type(filters: &[Filter]) -> &'static str {
    for filter in filters {
        match filter {
            Filter::DctDecode => return "image/jpeg",
            Filter::JpxDecode => return "image/jp2",
            Filter::Jbig2Decode => return "image/x-jbig2",
            _ => {}
        }
    }
    "application/octet-stream"
}

fn bez_path_to_subpaths(path: &BezPath) -> Vec<EditableSubpath> {
    let mut subpaths = Vec::new();
    let mut current: Option<EditableSubpath> = None;

    for &el in path.elements() {
        match el {
            PathEl::MoveTo(p) => {
                if let Some(sp) = current.take()
                    && !sp.points.is_empty()
                {
                    subpaths.push(sp);
                }
                current = Some(EditableSubpath {
                    points: vec![AnchorPoint::corner(p)],
                    closed: false,
                });
            }
            PathEl::LineTo(p) => {
                let sp = current.get_or_insert_with(|| EditableSubpath {
                    points: Vec::new(),
                    closed: false,
                });
                sp.points.push(AnchorPoint::corner(p));
            }
            PathEl::QuadTo(c, p) => {
                let sp = current.get_or_insert_with(|| EditableSubpath {
                    points: Vec::new(),
                    closed: false,
                });
                if let Some(last) = sp.points.last_mut() {
                    let p0 = last.pos;
                    let c1 = Point::new(
                        p0.x + (2.0 / 3.0) * (c.x - p0.x),
                        p0.y + (2.0 / 3.0) * (c.y - p0.y),
                    );
                    let c2 = Point::new(
                        p.x + (2.0 / 3.0) * (c.x - p.x),
                        p.y + (2.0 / 3.0) * (c.y - p.y),
                    );
                    last.handle_out = Some(c1);
                    sp.points.push(AnchorPoint::smooth(p, Some(c2), None));
                } else {
                    sp.points.push(AnchorPoint::corner(p));
                }
            }
            PathEl::CurveTo(c1, c2, p) => {
                let sp = current.get_or_insert_with(|| EditableSubpath {
                    points: Vec::new(),
                    closed: false,
                });
                if let Some(last) = sp.points.last_mut() {
                    last.handle_out = Some(c1);
                }
                sp.points.push(AnchorPoint::smooth(p, Some(c2), None));
            }
            PathEl::ClosePath => {
                if let Some(mut sp) = current.take() {
                    sp.closed = true;
                    if sp.points.len() > 1 {
                        let first_pos = sp.points[0].pos;
                        let last_pos = sp.points[sp.points.len() - 1].pos;
                        if (first_pos.x - last_pos.x).abs() < 1e-6
                            && (first_pos.y - last_pos.y).abs() < 1e-6
                            && let Some(last) = sp.points.pop()
                            && last.handle_in.is_some()
                        {
                            sp.points[0].handle_in = last.handle_in;
                        }
                    }
                    if !sp.points.is_empty() {
                        subpaths.push(sp);
                    }
                }
            }
        }
    }

    if let Some(sp) = current
        && !sp.points.is_empty()
    {
        subpaths.push(sp);
    }

    subpaths
}
