//! Typography, `parley` + `fontique` layout integration, and per-glyph font fallback.

pub mod error;
pub mod fallback;

pub use error::TextError;
pub use fallback::{FallbackFontMatch, FallbackResolver, GlyphCoverage};
