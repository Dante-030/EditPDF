//! Two-layer 60 FPS hybrid compositor (`hayro` background tile cache + `tiny-skia` active layer).

pub mod compositor;
pub mod error;

pub use compositor::{HybridCompositor, RenderedTile, TileCache, TileKey};
pub use error::RenderError;
