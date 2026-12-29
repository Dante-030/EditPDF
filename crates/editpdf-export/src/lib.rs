//! Surgical PDF content-stream patcher, `pdf-writer` serializer, font subsetting, and atomic save.

pub mod error;
pub mod patcher;
pub mod piece_info;

pub use error::ExportError;
pub use patcher::{PdfExporter, SaveOptions, SurgicalPatcher};
pub use piece_info::write_page_piece_info;
