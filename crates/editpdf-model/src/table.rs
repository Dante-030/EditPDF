use kurbo::Rect;
use serde::{Deserialize, Serialize};

use crate::page::StreamOrigin;
use crate::scene::{Color, NodeId, TextBlockNode};

/// Visual style of a single table cell border edge.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BorderStyle {
    pub width: f64,
    pub color: Color,
}

impl Default for BorderStyle {
    fn default() -> Self {
        Self {
            width: 1.0,
            color: Color::BLACK,
        }
    }
}

/// Optional border styles for all four edges of a [`TableCell`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CellBorders {
    pub top: Option<BorderStyle>,
    pub right: Option<BorderStyle>,
    pub bottom: Option<BorderStyle>,
    pub left: Option<BorderStyle>,
}

impl CellBorders {
    /// Applies the same [`BorderStyle`] to all four cell edges.
    #[must_use]
    pub fn all(style: BorderStyle) -> Self {
        Self {
            top: Some(style.clone()),
            right: Some(style.clone()),
            bottom: Some(style.clone()),
            left: Some(style),
        }
    }
}

/// Inner padding of a [`TableCell`] in PDF points.
#[derive(Copy, Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CellPadding {
    pub top: f64,
    pub right: f64,
    pub bottom: f64,
    pub left: f64,
}

impl CellPadding {
    /// Creates uniform padding on all four sides.
    #[must_use]
    pub const fn uniform(value: f64) -> Self {
        Self {
            top: value,
            right: value,
            bottom: value,
            left: value,
        }
    }
}

impl Default for CellPadding {
    fn default() -> Self {
        Self::uniform(4.0)
    }
}

/// A single cell inside a [`TableNode`].
#[derive(Clone, Debug)]
pub struct TableCell {
    pub content: TextBlockNode,
    pub rowspan: usize,
    pub colspan: usize,
    pub borders: CellBorders,
    pub fill: Option<Color>,
    pub padding: CellPadding,
}

/// A dynamic, editable table reconstructed from PDF text and vector primitives.
#[derive(Clone, Debug)]
pub struct TableNode {
    pub id: NodeId,
    /// All PDF content stream origins (text, borders, background fills) belonging to this table.
    pub origins: Vec<StreamOrigin>,
    pub dirty: bool,
    pub bounds: Rect,
    pub col_widths: Vec<f64>,
    pub row_heights: Vec<f64>,
    pub cells: Vec<Vec<TableCell>>,
}

impl TableNode {
    /// Returns the number of rows in this table.
    #[must_use]
    pub fn row_count(&self) -> usize {
        self.row_heights.len()
    }

    /// Returns the number of columns in this table.
    #[must_use]
    pub fn col_count(&self) -> usize {
        self.col_widths.len()
    }
}
