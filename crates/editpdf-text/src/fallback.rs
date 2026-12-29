use std::collections::HashSet;
use std::fmt;
use std::sync::Arc;

use fontique::{
    Attributes, Collection, CollectionOptions, FallbackKey, FontStyle, FontWeight, FontWidth,
    GenericFamily, QueryFamily, QueryStatus, Script, SourceCache,
};

use crate::error::TextError;

/// Tracks the set of Unicode characters covered by an embedded PDF font or subset.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GlyphCoverage {
    covered: HashSet<char>,
}

impl GlyphCoverage {
    /// Creates an empty [`GlyphCoverage`] set.
    #[must_use]
    pub fn new() -> Self {
        Self {
            covered: HashSet::new(),
        }
    }

    /// Builds a [`GlyphCoverage`] set populated from an iterator of characters.
    #[must_use]
    pub fn from_chars(chars: impl IntoIterator<Item = char>) -> Self {
        Self {
            covered: chars.into_iter().collect(),
        }
    }

    /// Inserts a covered character into the set. Returns `true` if newly inserted.
    pub fn insert(&mut self, ch: char) -> bool {
        self.covered.insert(ch)
    }

    /// Returns `true` if `ch` is present in the covered glyph set.
    #[must_use]
    pub fn contains(&self, ch: char) -> bool {
        self.covered.contains(&ch)
    }

    /// Returns the number of covered characters.
    #[must_use]
    pub fn len(&self) -> usize {
        self.covered.len()
    }

    /// Returns `true` if no characters are covered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.covered.is_empty()
    }

    /// Returns all unique characters in `text` that are missing from this coverage set,
    /// preserving their order of first appearance.
    #[must_use]
    pub fn missing_from(&self, text: &str) -> Vec<char> {
        let mut missing = Vec::new();
        for ch in text.chars() {
            if !self.contains(ch) && !missing.contains(&ch) {
                missing.push(ch);
            }
        }
        missing
    }
}

/// A contiguous run of text partitioned by whether its characters are present in an
/// embedded font's [`GlyphCoverage`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CoverageSegment {
    /// Characters covered by the original embedded font.
    Original(String),
    /// Characters missing from the original font that require per-glyph fallback.
    Fallback(String),
}

/// Splits `text` into contiguous [`CoverageSegment`] runs grouping consecutive characters
/// that are present in vs. absent from `coverage`.
#[must_use]
pub fn split_runs_by_coverage(text: &str, coverage: &GlyphCoverage) -> Vec<CoverageSegment> {
    let mut segments: Vec<CoverageSegment> = Vec::new();

    for ch in text.chars() {
        let is_covered = coverage.contains(ch);
        match (segments.last_mut(), is_covered) {
            (Some(CoverageSegment::Original(buf)), true)
            | (Some(CoverageSegment::Fallback(buf)), false) => {
                buf.push(ch);
            }
            (_, true) => {
                let mut buf = String::new();
                buf.push(ch);
                segments.push(CoverageSegment::Original(buf));
            }
            (_, false) => {
                let mut buf = String::new();
                buf.push(ch);
                segments.push(CoverageSegment::Fallback(buf));
            }
        }
    }

    segments
}

/// Description of a system or bundled fallback font matched for a missing glyph.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FallbackFontMatch {
    /// Resolved font family name.
    pub family: String,
    /// OpenType / CSS weight value (e.g. `400` for regular, `700` for bold).
    pub weight: u16,
    /// Whether an italic or oblique style was matched.
    pub italic: bool,
}

/// Resolved fallback font including raw OpenType/TrueType font bytes and the nominal
/// glyph identifier for the requested character.
#[derive(Debug, Clone)]
pub struct ResolvedFallbackFont {
    /// Resolved font family name.
    pub family: String,
    /// Requested OpenType / CSS weight value (e.g. `400` for regular, `700` for bold).
    pub weight: u16,
    /// Whether an italic or oblique style was requested.
    pub italic: bool,
    /// Raw OpenType/TrueType font file bytes.
    pub font_data: Arc<Vec<u8>>,
    /// Face index inside a `.ttc`/`.otc` font collection (`0` for single-face files).
    pub face_index: u32,
    /// Nominal glyph ID in the resolved font face for the queried character.
    pub glyph_id: u16,
}

/// Per-glyph fallback resolver backed by `fontique`'s system font collection and source cache.
#[derive(Clone)]
pub struct FallbackResolver {
    collection: Collection,
    source_cache: SourceCache,
}

impl fmt::Debug for FallbackResolver {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FallbackResolver").finish_non_exhaustive()
    }
}

impl Default for FallbackResolver {
    fn default() -> Self {
        Self::new()
    }
}

impl FallbackResolver {
    /// Creates a new [`FallbackResolver`] backed by system fonts.
    #[must_use]
    pub fn new() -> Self {
        Self {
            collection: Collection::new(CollectionOptions::default()),
            source_cache: SourceCache::default(),
        }
    }

    /// Resolves a fallback font capable of rendering `ch`, preferring metrics close to
    /// `preferred_family` when provided.
    ///
    /// For full `fontique` font-data and glyph-ID resolution, use [`Self::resolve_char_with_data`].
    pub fn resolve_char(
        &self,
        ch: char,
        preferred_family: Option<&str>,
    ) -> Result<FallbackFontMatch, TextError> {
        tracing::trace!(
            character = %ch,
            preferred_family = preferred_family.unwrap_or("<none>"),
            "resolve_char invoked"
        );
        Err(TextError::MissingGlyph(ch))
    }

    /// Resolves a system fallback font containing a non-zero glyph for `ch`, returning
    /// the font bytes, collection face index, and nominal glyph ID ready for PDF subsetting.
    pub fn resolve_char_with_data(
        &mut self,
        ch: char,
        preferred_family: Option<&str>,
        weight: u16,
        italic: bool,
    ) -> Result<ResolvedFallbackFont, TextError> {
        let script = script_for_char(ch);
        let style = if italic {
            FontStyle::Italic
        } else {
            FontStyle::Normal
        };
        let attributes = Attributes::new(
            FontWidth::default(),
            style,
            FontWeight::new(f32::from(weight)),
        );

        let mut families: Vec<QueryFamily<'_>> = Vec::with_capacity(4);
        if let Some(name) = preferred_family
            && !name.trim().is_empty()
        {
            families.push(QueryFamily::Named(name));
        }
        families.push(QueryFamily::Generic(GenericFamily::SansSerif));
        families.push(QueryFamily::Generic(GenericFamily::Serif));
        families.push(QueryFamily::Generic(GenericFamily::Monospace));

        let mut matched: Option<(fontique::FamilyId, Vec<u8>, u32, u16)> = None;
        {
            let mut query = self.collection.query(&mut self.source_cache);
            query.set_attributes(attributes);
            query.set_families(families);
            query.set_fallbacks(FallbackKey::new(script, None));
            query.matches_with(|font| {
                let gid = font
                    .charmap()
                    .and_then(|cm| cm.map(ch))
                    .filter(|&g| g != 0 && g <= u32::from(u16::MAX));
                if let Some(g) = gid {
                    matched = Some((
                        font.family.0,
                        font.blob.as_ref().to_vec(),
                        font.index,
                        g as u16,
                    ));
                    QueryStatus::Stop
                } else {
                    QueryStatus::Continue
                }
            });
        }

        if let Some((family_id, font_bytes, face_index, glyph_id)) = matched {
            let family = self
                .collection
                .family_name(family_id)
                .unwrap_or("Fallback")
                .to_string();
            return Ok(ResolvedFallbackFont {
                family,
                weight,
                italic,
                font_data: Arc::new(font_bytes),
                face_index,
                glyph_id,
            });
        }

        Err(TextError::MissingGlyph(ch))
    }
}

/// Maps a Unicode character to a coarse ISO 15924 [`Script`] tag for `fontique` fallback lookup.
fn script_for_char(ch: char) -> Script {
    let cp = ch as u32;
    let tag: [u8; 4] = match cp {
        0x0370..=0x03FF | 0x1F00..=0x1FFF => *b"Grek",
        0x0400..=0x052F | 0x2DE0..=0x2DFF | 0xA640..=0xA69F => *b"Cyrl",
        0x0590..=0x05FF => *b"Hebr",
        0x0600..=0x06FF | 0x0750..=0x077F | 0x08A0..=0x08FF => *b"Arab",
        0x0900..=0x097F => *b"Deva",
        0x0E00..=0x0E7F => *b"Thai",
        0x3040..=0x309F => *b"Hira",
        0x30A0..=0x30FF => *b"Kana",
        0xAC00..=0xD7AF | 0x1100..=0x11FF | 0x3130..=0x318F => *b"Hang",
        0x4E00..=0x9FFF | 0x3400..=0x4DBF | 0x20000..=0x2A6DF | 0xF900..=0xFAFF => *b"Hani",
        _ => *b"Latn",
    };
    Script::from_bytes(tag)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_from_identifies_uncovered_characters_in_order() {
        let mut coverage = GlyphCoverage::from_chars("Helo Wrd".chars());
        coverage.insert('!');

        assert!(coverage.contains('H'));
        assert!(coverage.contains('!'));
        assert!(!coverage.contains('€'));

        assert!(coverage.missing_from("Hello World!").is_empty());

        let missing = coverage.missing_from("Hello €10 + €20!");
        assert_eq!(missing, vec!['€', '1', '0', '+', '2']);
    }

    #[test]
    fn missing_from_deduplicates_repeated_missing_glyphs() {
        let coverage = GlyphCoverage::from_chars(['a', 'b', 'c']);
        assert_eq!(coverage.missing_from("abçdçd!"), vec!['ç', 'd', '!']);
    }

    #[test]
    fn split_runs_by_coverage_partitions_covered_and_missing_runs() {
        let coverage = GlyphCoverage::from_chars("Hello !".chars());

        assert!(split_runs_by_coverage("", &coverage).is_empty());

        let segments = split_runs_by_coverage("Hello 世界!", &coverage);
        assert_eq!(
            segments,
            vec![
                CoverageSegment::Original(String::from("Hello ")),
                CoverageSegment::Fallback(String::from("世界")),
                CoverageSegment::Original(String::from("!")),
            ]
        );

        let all_missing = split_runs_by_coverage("αβγ", &coverage);
        assert_eq!(
            all_missing,
            vec![CoverageSegment::Fallback(String::from("αβγ"))]
        );
    }

    #[test]
    fn fallback_resolver_stub_reports_missing_glyph() {
        let resolver = FallbackResolver::default();
        let err = resolver
            .resolve_char('€', Some("Helvetica"))
            .expect_err("stub should return MissingGlyph");
        assert!(matches!(err, TextError::MissingGlyph('€')));
    }
}
