//! Typography, `parley` + `fontique` layout integration, per-glyph font fallback,
//! OpenType font subsetting, and document text search/replace.

pub mod error;
pub mod fallback;
pub mod layout;
pub mod search;
pub mod subset;

pub use error::TextError;
pub use fallback::{
    CoverageSegment, FallbackFontMatch, FallbackResolver, GlyphCoverage, ResolvedFallbackFont,
    split_runs_by_coverage,
};
pub use layout::{LaidOutBlock, LaidOutLine, TextLayoutEngine};
pub use search::{SearchMatch, build_replace_all, find_in_document, replace_match_in_paragraphs};
pub use subset::{SubsetFontOutput, build_pdf_font_subset, build_to_unicode_cmap};
