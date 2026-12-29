use kurbo::{Affine, BezPath, Rect, Shape, Vec2};
use serde::{Deserialize, Serialize};

use crate::document::{FontResourceId, ImageResourceId};
use crate::page::StreamOrigin;
use crate::table::TableNode;
use crate::vector::VectorPathNode;

/// Unique identifier for a [`SceneNode`] within a document.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd, Serialize, Deserialize)]
pub struct NodeId(pub u64);

/// Controls how text inside a [`TextBlockNode`] wraps when edited.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash, Serialize, Deserialize)]
pub enum ReflowMode {
    /// Text wraps automatically within `bounds`.
    #[default]
    AutoWrap,
    /// Glyphs keep fixed line breaks and positions unless explicitly moved.
    FixedPosition,
}

/// Horizontal paragraph alignment.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash, Serialize, Deserialize)]
pub enum TextAlign {
    #[default]
    Left,
    Center,
    Right,
    Justify,
}

/// 8-bit sRGBA color value.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Color {
    pub const BLACK: Self = Self::rgb(0, 0, 0);
    pub const WHITE: Self = Self::rgb(255, 255, 255);
    pub const TRANSPARENT: Self = Self::rgba(0, 0, 0, 0);

    /// Creates an sRGBA color.
    #[must_use]
    pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    /// Creates an opaque sRGB color (`a = 255`).
    #[must_use]
    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b, a: 255 }
    }
}

impl Default for Color {
    fn default() -> Self {
        Self::BLACK
    }
}

/// Character-level typographic styling for a [`TextRun`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TextStyle {
    pub font_ref: Option<FontResourceId>,
    pub font_family: String,
    pub font_size: f32,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    #[serde(default)]
    pub strikethrough: bool,
    pub color: Color,
    pub letter_spacing: f32,
}

impl Default for TextStyle {
    fn default() -> Self {
        Self {
            font_ref: None,
            font_family: String::from("Helvetica"),
            font_size: 12.0,
            bold: false,
            italic: false,
            underline: false,
            strikethrough: false,
            color: Color::BLACK,
            letter_spacing: 0.0,
        }
    }
}

/// A contiguous span of text sharing a single [`TextStyle`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TextRun {
    pub text: String,
    pub style: TextStyle,
}

/// A logical paragraph composed of styled [`TextRun`]s.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Paragraph {
    pub runs: Vec<TextRun>,
    pub alignment: TextAlign,
    pub line_height: f32,
    pub space_before: f32,
    pub space_after: f32,
}

impl Default for Paragraph {
    fn default() -> Self {
        Self {
            runs: Vec::new(),
            alignment: TextAlign::Left,
            line_height: 1.2,
            space_before: 0.0,
            space_after: 0.0,
        }
    }
}

/// An editable text block on a page.
#[derive(Clone, Debug)]
pub struct TextBlockNode {
    pub id: NodeId,
    pub origin: Option<StreamOrigin>,
    /// Additional content-stream origins absorbed when multiple PDF text fragments are clustered
    /// into this block.
    pub extra_origins: Vec<StreamOrigin>,
    pub dirty: bool,
    pub bounds: Rect,
    pub transform: Affine,
    pub paragraphs: Vec<Paragraph>,
    pub reflow_mode: ReflowMode,
}

/// A raster image placed on a page.
#[derive(Clone, Debug)]
pub struct ImageNode {
    pub id: NodeId,
    pub origin: Option<StreamOrigin>,
    pub dirty: bool,
    pub image_ref: ImageResourceId,
    pub transform: Affine,
    pub clip_path: Option<BezPath>,
    pub opacity: f32,
}

/// A hierarchical group of [`SceneNode`]s sharing a transform, optional clip path, and opacity.
#[derive(Clone, Debug)]
pub struct GroupNode {
    pub id: NodeId,
    pub origin: Option<StreamOrigin>,
    pub dirty: bool,
    pub transform: Affine,
    pub clip_path: Option<BezPath>,
    pub opacity: f32,
    pub children: Vec<SceneNode>,
}

/// First-class scene graph node representing an editable PDF object.
#[derive(Clone, Debug)]
pub enum SceneNode {
    TextBlock(TextBlockNode),
    Table(TableNode),
    Image(ImageNode),
    VectorPath(VectorPathNode),
    Group(GroupNode),
}

impl SceneNode {
    /// Returns the unique [`NodeId`] of this node.
    #[must_use]
    pub fn id(&self) -> NodeId {
        match self {
            Self::TextBlock(n) => n.id,
            Self::Table(n) => n.id,
            Self::Image(n) => n.id,
            Self::VectorPath(n) => n.id,
            Self::Group(n) => n.id,
        }
    }

    /// Returns a short display name for the node variant.
    #[must_use]
    pub const fn kind_name(&self) -> &'static str {
        match self {
            Self::TextBlock(_) => "TextBlock",
            Self::Table(_) => "Table",
            Self::Image(_) => "Image",
            Self::VectorPath(_) => "VectorPath",
            Self::Group(_) => "Group",
        }
    }

    /// Computes the axis-aligned bounding box of this node in page coordinates, if non-empty.
    #[must_use]
    pub fn bounds(&self) -> Option<Rect> {
        match self {
            Self::TextBlock(n) => Some(n.transform.transform_rect_bbox(n.bounds)),
            Self::Table(n) => Some(n.bounds),
            Self::Image(n) => Some(
                n.transform
                    .transform_rect_bbox(Rect::new(0.0, 0.0, 1.0, 1.0)),
            ),
            Self::VectorPath(n) => {
                let b = n.to_bez_path().bounding_box();
                if b.area() > 0.0 || b.width() > 0.0 || b.height() > 0.0 {
                    Some(n.transform.transform_rect_bbox(b))
                } else {
                    None
                }
            }
            Self::Group(n) => {
                let mut union: Option<Rect> = None;
                for child in &n.children {
                    if let Some(child_rect) = child.bounds() {
                        union = Some(match union {
                            Some(acc) => acc.union(child_rect),
                            None => child_rect,
                        });
                    }
                }
                union.map(|r| n.transform.transform_rect_bbox(r))
            }
        }
    }

    /// Returns whether this node has been modified since extraction.
    #[must_use]
    pub fn is_dirty(&self) -> bool {
        match self {
            Self::TextBlock(n) => n.dirty,
            Self::Table(n) => n.dirty,
            Self::Image(n) => n.dirty,
            Self::VectorPath(n) => n.dirty,
            Self::Group(n) => n.dirty,
        }
    }

    /// Sets the dirty flag on this node.
    pub fn set_dirty(&mut self, dirty: bool) {
        match self {
            Self::TextBlock(n) => n.dirty = dirty,
            Self::Table(n) => n.dirty = dirty,
            Self::Image(n) => n.dirty = dirty,
            Self::VectorPath(n) => n.dirty = dirty,
            Self::Group(n) => n.dirty = dirty,
        }
    }

    /// Returns the primary [`StreamOrigin`] of this node, if it was extracted from a PDF stream.
    ///
    /// For [`SceneNode::Table`], returns the first associated origin if any.
    #[must_use]
    pub fn origin(&self) -> Option<&StreamOrigin> {
        match self {
            Self::TextBlock(n) => n.origin.as_ref(),
            Self::Table(n) => n.origins.first(),
            Self::Image(n) => n.origin.as_ref(),
            Self::VectorPath(n) => n.origin.as_ref(),
            Self::Group(n) => n.origin.as_ref(),
        }
    }

    /// Collects all [`StreamOrigin`]s owned by this node (including all origins of a table
    /// or nested children of a group).
    #[must_use]
    pub fn collect_origins(&self) -> Vec<StreamOrigin> {
        match self {
            Self::TextBlock(n) => n
                .origin
                .iter()
                .chain(n.extra_origins.iter())
                .cloned()
                .collect(),
            Self::Table(n) => n.origins.clone(),
            Self::Image(n) => n.origin.iter().cloned().collect(),
            Self::VectorPath(n) => n.origin.iter().cloned().collect(),
            Self::Group(n) => {
                let mut origins: Vec<StreamOrigin> = n.origin.iter().cloned().collect();
                for child in &n.children {
                    origins.extend(child.collect_origins());
                }
                origins
            }
        }
    }

    /// Translates this node by `(dx, dy)` in page coordinates.
    pub fn translate(&mut self, dx: f64, dy: f64) {
        let delta = Affine::translate(Vec2::new(dx, dy));
        match self {
            Self::TextBlock(n) => n.transform = delta * n.transform,
            Self::Table(n) => {
                n.bounds = Rect::new(
                    n.bounds.x0 + dx,
                    n.bounds.y0 + dy,
                    n.bounds.x1 + dx,
                    n.bounds.y1 + dy,
                );
            }
            Self::Image(n) => n.transform = delta * n.transform,
            Self::VectorPath(n) => n.transform = delta * n.transform,
            Self::Group(n) => n.transform = delta * n.transform,
        }
    }

    /// Finds a node matching `node_id`, checking `self` and recursively searching group children.
    #[must_use]
    pub fn find_node(&self, node_id: NodeId) -> Option<&Self> {
        if self.id() == node_id {
            return Some(self);
        }
        if let Self::Group(group) = self {
            return group.children.iter().find_map(|c| c.find_node(node_id));
        }
        None
    }

    /// Finds a mutable node matching `node_id`, checking `self` and recursively searching group children.
    pub fn find_node_mut(&mut self, node_id: NodeId) -> Option<&mut Self> {
        if self.id() == node_id {
            return Some(self);
        }
        if let Self::Group(group) = self {
            return group
                .children
                .iter_mut()
                .find_map(|c| c.find_node_mut(node_id));
        }
        None
    }
}
