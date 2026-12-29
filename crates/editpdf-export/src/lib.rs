//! Surgical PDF content-stream patcher, `pdf-writer` serializer, font subsetting, and atomic save.

pub mod error;
pub mod patcher;

pub use error::ExportError;
pub use patcher::{PdfExporter, SaveOptions, SurgicalPatcher};
