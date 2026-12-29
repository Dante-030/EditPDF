//! Two-layer 60 FPS hybrid compositor (`hayro` background tile cache + `tiny-skia` active layer).

pub mod compositor;
pub mod error;
pub mod metrics;
pub mod tiling;
pub mod worker;

pub use compositor::{
    HybridCompositor, RenderedTile, TileCache, TileKey, composite_layers, render_live_layer,
};
pub use error::RenderError;
pub use metrics::{VisualDiffReport, compare_tiles};
pub use tiling::{DEFAULT_TILE_SIZE, render_page_grid_parallel, render_page_tile_rgba};
pub use worker::{AsyncRenderWorker, RenderRequest, RenderResponse, render_page_rgba};
