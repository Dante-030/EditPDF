use std::collections::HashSet;

use crate::error::TextError;

/// Tracks the set of Unicode characters covered by an embedded PDF font or subset.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GlyphCoverage {
    covered: HashSet<char>,
}

impl GlyphCoverage {
    /// Creates an empty [`GlyphCoverage`] set.
    pub fn new() -> Self {
        Self {
            covered: HashSet::new(),
        }
    }

    /// Builds a [`GlyphCoverage`] set populated from an iterator of characters.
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
    pub fn contains(&self, ch: char) -> bool {
        self.covered.contains(&ch)
    }

    /// Returns the number of covered characters.
    pub fn len(&self) -> usize {
        self.covered.len()
    }

    /// Returns `true` if no characters are covered.
    pub fn is_empty(&self) -> bool {
        self.covered.is_empty()
    }

    /// Returns all unique characters in `text` that are missing from this coverage set,
    /// preserving their order of first appearance.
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

/// Per-glyph fallback resolver that selects a metric-compatible fallback font for characters
/// absent from an embedded PDF font subset.
#[derive(Debug, Default, Clone)]
pub struct FallbackResolver;

impl FallbackResolver {
    /// Creates a new [`FallbackResolver`].
    pub fn new() -> Self {
        Self
    }

    /// Resolves a fallback font capable of rendering `ch`, preferring metrics close to
    /// `preferred_family` when provided.
    ///
    /// Milestone 0 stub: `fontique` font collection lookup will be wired in Milestone 3.
    pub fn resolve_char(
        &self,
        ch: char,
        preferred_family: Option<&str>,
    ) -> Result<FallbackFontMatch, TextError> {
        tracing::trace!(
            character = %ch,
            preferred_family = preferred_family.unwrap_or("<none>"),
            "resolve_char invoked (Milestone 3 fontique lookup stub)"
        );
        Err(TextError::MissingGlyph(ch))
    }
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
    fn fallback_resolver_stub_reports_missing_glyph() {
        let resolver = FallbackResolver::default();
        let err = resolver
            .resolve_char('€', Some("Helvetica"))
            .expect_err("stub should return MissingGlyph");
        assert!(matches!(err, TextError::MissingGlyph('€')));
    }
}
