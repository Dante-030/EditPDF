use std::collections::HashMap;
use std::fmt::Write as _;

use subsetter::GlyphRemapper;

use crate::error::TextError;

/// Result of subsetting an OpenType/TrueType font for PDF Type0 CIDFont embedding.
#[derive(Debug, Clone)]
pub struct SubsetFontOutput {
    /// Compact subsetted OpenType/TrueType font bytes (suitable for `/FontFile2`).
    pub subset_bytes: Vec<u8>,
    /// Valid Adobe PDF `ToUnicode` CMap stream mapping subset CIDs back to Unicode scalars.
    pub to_unicode_cmap: Vec<u8>,
    /// Mapping from each requested Unicode character to its assigned 16-bit subset CID.
    pub char_to_cid: HashMap<char, u16>,
    /// Subsetter-tagged PostScript base font name (e.g. `ABCDEF+SegoeUI`).
    pub base_font_name: String,
}

/// Builds a valid Adobe PDF `ToUnicode` CMap stream mapping `(cid, char)` pairs.
///
/// Emits `1 begincodespacerange <0000> <FFFF> endcodespacerange` and chunks `beginbfchar`
/// sections to at most 100 entries per block as required by the PDF specification,
/// encoding supplementary-plane characters (`ch as u32 > 0xFFFF`) as UTF-16BE surrogate pairs.
#[must_use]
pub fn build_to_unicode_cmap(cid_to_char: &[(u16, char)]) -> Vec<u8> {
    let mut entries: Vec<(u16, char)> = cid_to_char.to_vec();
    entries.sort_unstable_by_key(|&(cid, _)| cid);
    entries.dedup_by_key(|entry| entry.0);

    let mut cmap = String::with_capacity(512 + entries.len() * 20);
    cmap.push_str("/CIDInit /ProcSet findresource begin\n");
    cmap.push_str("12 dict begin\n");
    cmap.push_str("begincmap\n");
    cmap.push_str("/CIDSystemInfo <<\n");
    cmap.push_str("  /Registry (Adobe)\n");
    cmap.push_str("  /Ordering (UCS)\n");
    cmap.push_str("  /Supplement 0\n");
    cmap.push_str(">> def\n");
    cmap.push_str("/CMapName /Adobe-Identity-UCS def\n");
    cmap.push_str("/CMapType 2 def\n");
    cmap.push_str("1 begincodespacerange\n");
    cmap.push_str("<0000> <FFFF>\n");
    cmap.push_str("endcodespacerange\n");

    for chunk in entries.chunks(100) {
        let _ = writeln!(cmap, "{} beginbfchar", chunk.len());
        for &(cid, ch) in chunk {
            let mut utf16 = [0u16; 2];
            let units = ch.encode_utf16(&mut utf16);
            let _ = write!(cmap, "<{cid:04X}> <");
            for unit in &*units {
                let _ = write!(cmap, "{unit:04X}");
            }
            cmap.push_str(">\n");
        }
        cmap.push_str("endbfchar\n");
    }

    cmap.push_str("endcmap\n");
    cmap.push_str("CMapName currentdict /CMap defineresource pop\n");
    cmap.push_str("end\n");
    cmap.push_str("end\n");

    cmap.into_bytes()
}

/// Subsets an OpenType/TrueType font face to only the glyphs listed in `char_glyphs`
/// (plus `.notdef` at CID 0) and constructs a matching PDF `ToUnicode` CMap.
pub fn build_pdf_font_subset(
    font_bytes: &[u8],
    face_index: u32,
    char_glyphs: &[(char, u16)],
    base_name: &str,
) -> Result<SubsetFontOutput, TextError> {
    let mut remapper = GlyphRemapper::new();
    // Ensure `.notdef` (GID 0) is always mapped to CID 0.
    remapper.remap(0);

    let mut char_to_cid = HashMap::with_capacity(char_glyphs.len());
    let mut cid_to_char = Vec::with_capacity(char_glyphs.len());

    for &(ch, gid) in char_glyphs {
        let cid = remapper.remap(gid);
        if char_to_cid.insert(ch, cid).is_none() {
            cid_to_char.push((cid, ch));
        }
    }

    let subset_bytes = subsetter::subset(font_bytes, face_index, &remapper)
        .map_err(|err| TextError::Layout(format!("font subsetting failed: {err}")))?;
    let to_unicode_cmap = build_to_unicode_cmap(&cid_to_char);
    let base_font_name = format_subset_base_name(base_name, &cid_to_char);

    Ok(SubsetFontOutput {
        subset_bytes,
        to_unicode_cmap,
        char_to_cid,
        base_font_name,
    })
}

fn format_subset_base_name(base_name: &str, cid_to_char: &[(u16, char)]) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in base_name.as_bytes() {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    for &(cid, ch) in cid_to_char {
        hash ^= u64::from(cid) ^ u64::from(ch as u32);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }

    let mut tag = String::with_capacity(6);
    for shift in 0..6 {
        let idx = ((hash >> (shift * 5)) % 26) as u8;
        tag.push((b'A' + idx) as char);
    }

    let clean: String = base_name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    let suffix = if clean.is_empty() {
        "EditPdfSubset"
    } else {
        clean.as_str()
    };

    format!("{tag}+{suffix}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn to_unicode_cmap_encodes_bmp_and_surrogate_pairs() {
        let pairs = vec![(1, 'A'), (2, '€'), (3, '😀')];
        let cmap_bytes = build_to_unicode_cmap(&pairs);
        let cmap = String::from_utf8(cmap_bytes).expect("CMap must be valid ASCII/UTF-8");

        assert!(cmap.contains("begincmap"));
        assert!(cmap.contains("1 begincodespacerange\n<0000> <FFFF>\nendcodespacerange"));
        assert!(cmap.contains("3 beginbfchar"));
        assert!(cmap.contains("<0001> <0041>"));
        assert!(cmap.contains("<0002> <20AC>"));
        assert!(cmap.contains("<0003> <D83DDE00>"));
        assert!(cmap.contains("endcmap"));
    }

    #[test]
    fn to_unicode_cmap_chunks_bfchar_blocks_to_at_most_100() {
        let pairs: Vec<(u16, char)> = (1u16..=205)
            .map(|i| (i, char::from_u32(0x0041 + u32::from(i)).unwrap()))
            .collect();
        let cmap =
            String::from_utf8(build_to_unicode_cmap(&pairs)).expect("CMap must be valid UTF-8");

        assert_eq!(cmap.matches("100 beginbfchar").count(), 2);
        assert_eq!(cmap.matches("5 beginbfchar").count(), 1);
        assert_eq!(cmap.matches("endbfchar").count(), 3);
    }
}
