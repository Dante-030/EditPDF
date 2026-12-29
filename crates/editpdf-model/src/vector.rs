use kurbo::{Affine, BezPath, Point};
use serde::{Deserialize, Serialize};

use crate::page::StreamOrigin;
use crate::scene::{Color, NodeId};

/// A single vertex on an [`EditableSubpath`] with optional cubic Bézier control handles.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct AnchorPoint {
    pub pos: Point,
    pub handle_in: Option<Point>,
    pub handle_out: Option<Point>,
    pub smooth: bool,
}

impl AnchorPoint {
    /// Creates a sharp corner anchor point with no Bézier handles.
    #[must_use]
    pub const fn corner(pos: Point) -> Self {
        Self {
            pos,
            handle_in: None,
            handle_out: None,
            smooth: false,
        }
    }

    /// Creates a smooth anchor point with optional incoming/outgoing control handles.
    #[must_use]
    pub const fn smooth(pos: Point, handle_in: Option<Point>, handle_out: Option<Point>) -> Self {
        Self {
            pos,
            handle_in,
            handle_out,
            smooth: true,
        }
    }
}

/// An editable sequence of [`AnchorPoint`]s representing one contour of a vector path.
#[derive(Clone, Debug, PartialEq)]
pub struct EditableSubpath {
    pub points: Vec<AnchorPoint>,
    pub closed: bool,
}

impl EditableSubpath {
    /// Converts this editable subpath into a [`kurbo::BezPath`].
    #[must_use]
    pub fn to_bez_path(&self) -> BezPath {
        let mut path = BezPath::new();
        let Some(first) = self.points.first() else {
            return path;
        };

        path.move_to(first.pos);

        for segment in self.points.windows(2) {
            emit_segment(&mut path, &segment[0], &segment[1]);
        }

        if self.closed {
            if self.points.len() >= 2 {
                let last = &self.points[self.points.len() - 1];
                if last.handle_out.is_some() || first.handle_in.is_some() {
                    emit_segment(&mut path, last, first);
                }
            }
            path.close_path();
        }

        path
    }
}

fn emit_segment(path: &mut BezPath, from: &AnchorPoint, to: &AnchorPoint) {
    match (from.handle_out, to.handle_in) {
        (None, None) => path.line_to(to.pos),
        (out_handle, in_handle) => {
            let c1 = out_handle.unwrap_or(from.pos);
            let c2 = in_handle.unwrap_or(to.pos);
            path.curve_to(c1, c2, to.pos);
        }
    }
}

/// Fill or stroke paint description.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
pub enum Paint {
    Solid(Color),
}

/// Stroke end-cap style.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash, Serialize, Deserialize)]
pub enum LineCap {
    #[default]
    Butt,
    Round,
    Square,
}

/// Stroke corner join style.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash, Serialize, Deserialize)]
pub enum LineJoin {
    #[default]
    Miter,
    Round,
    Bevel,
}

/// Stroke styling parameters for a [`VectorPathNode`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StrokeStyle {
    pub paint: Paint,
    pub width: f64,
    pub line_cap: LineCap,
    pub line_join: LineJoin,
    pub miter_limit: f64,
    pub dash_pattern: Vec<f64>,
    pub dash_offset: f64,
}

impl Default for StrokeStyle {
    fn default() -> Self {
        Self {
            paint: Paint::Solid(Color::BLACK),
            width: 1.0,
            line_cap: LineCap::Butt,
            line_join: LineJoin::Miter,
            miter_limit: 4.0,
            dash_pattern: Vec::new(),
            dash_offset: 0.0,
        }
    }
}

/// An editable vector shape composed of one or more [`EditableSubpath`]s.
#[derive(Clone, Debug)]
pub struct VectorPathNode {
    pub id: NodeId,
    pub origin: Option<StreamOrigin>,
    pub dirty: bool,
    pub subpaths: Vec<EditableSubpath>,
    pub fill: Option<Paint>,
    pub stroke: Option<StrokeStyle>,
    pub transform: Affine,
    pub clip_path: Option<BezPath>,
}

impl VectorPathNode {
    /// Builds a combined [`kurbo::BezPath`] from all subpaths in local coordinates.
    #[must_use]
    pub fn to_bez_path(&self) -> BezPath {
        let mut combined = BezPath::new();
        for subpath in &self.subpaths {
            for el in subpath.to_bez_path().elements() {
                combined.push(*el);
            }
        }
        combined
    }
}
