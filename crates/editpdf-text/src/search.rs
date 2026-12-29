use std::ops::Range;

use editpdf_model::{Document, NodeId, PageId, Paragraph, SceneNode, TextRun, TextStyle};

/// A single text search hit inside a [`Document`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchMatch {
    /// Identifier of the page containing the match.
    pub page_id: PageId,
    /// Zero-based index of the page in `doc.pages`.
    pub page_index: usize,
    /// Identifier of the [`editpdf_model::TextBlockNode`] containing the match.
    pub node_id: NodeId,
    /// Zero-based paragraph index inside the text block.
    pub paragraph_index: usize,
    /// UTF-8 byte range of the match within the concatenated text of the paragraph.
    pub byte_range: Range<usize>,
    /// Short surrounding text excerpt for UI display.
    pub snippet: String,
}

/// Searches all [`editpdf_model::TextBlockNode`]s in `doc` (including those inside groups)
/// for non-overlapping occurrences of `query`.
#[must_use]
pub fn find_in_document(doc: &Document, query: &str, case_sensitive: bool) -> Vec<SearchMatch> {
    if query.is_empty() {
        return Vec::new();
    }

    let mut matches = Vec::new();
    for (page_index, page) in doc.pages.iter().enumerate() {
        find_in_nodes(
            &page.nodes,
            page.id,
            page_index,
            query,
            case_sensitive,
            &mut matches,
        );
    }
    matches
}

fn find_in_nodes(
    nodes: &[SceneNode],
    page_id: PageId,
    page_index: usize,
    query: &str,
    case_sensitive: bool,
    out: &mut Vec<SearchMatch>,
) {
    for node in nodes {
        match node {
            SceneNode::TextBlock(tb) => {
                for (paragraph_index, paragraph) in tb.paragraphs.iter().enumerate() {
                    let text = paragraph_plain_text(paragraph);
                    for byte_range in find_match_ranges(&text, query, case_sensitive) {
                        let snippet = build_snippet(&text, &byte_range);
                        out.push(SearchMatch {
                            page_id,
                            page_index,
                            node_id: tb.id,
                            paragraph_index,
                            byte_range,
                            snippet,
                        });
                    }
                }
            }
            SceneNode::Group(group) => {
                find_in_nodes(
                    &group.children,
                    page_id,
                    page_index,
                    query,
                    case_sensitive,
                    out,
                );
            }
            _ => {}
        }
    }
}

/// Replaces a single UTF-8 `byte_range` inside `paragraphs[paragraph_index]` with `replacement`,
/// preserving existing [`TextRun`] styles.
///
/// Returns `None` if `paragraph_index` is out of bounds or `byte_range` is invalid / not aligned
/// to UTF-8 character boundaries.
#[must_use]
pub fn replace_match_in_paragraphs(
    paragraphs: &[Paragraph],
    paragraph_index: usize,
    byte_range: Range<usize>,
    replacement: &str,
) -> Option<Vec<Paragraph>> {
    if paragraph_index >= paragraphs.len() {
        return None;
    }

    let mut updated = paragraphs.to_vec();
    let para = &mut updated[paragraph_index];

    let total_len: usize = para.runs.iter().map(|r| r.text.len()).sum();
    if byte_range.start > byte_range.end || byte_range.end > total_len {
        return None;
    }

    if para.runs.is_empty() {
        if byte_range.start == 0 && byte_range.end == 0 {
            if !replacement.is_empty() {
                para.runs.push(TextRun {
                    text: replacement.to_string(),
                    style: TextStyle::default(),
                });
            }
            return Some(updated);
        }
        return None;
    }

    let mut new_runs: Vec<TextRun> = Vec::with_capacity(para.runs.len());
    let mut cursor: usize = 0;
    let mut inserted = false;

    for run in &para.runs {
        let run_start = cursor;
        let run_end = cursor + run.text.len();
        cursor = run_end;

        // Completely before match range (except empty insertion right at run_end when not yet inserted).
        if run_end < byte_range.start
            || (run_end == byte_range.start && (byte_range.start < byte_range.end || inserted))
        {
            new_runs.push(run.clone());
            continue;
        }

        // Completely after match range.
        if run_start >= byte_range.end && inserted {
            new_runs.push(run.clone());
            continue;
        }

        let local_start = byte_range
            .start
            .saturating_sub(run_start)
            .min(run.text.len());
        let local_end = byte_range.end.saturating_sub(run_start).min(run.text.len());
        if !run.text.is_char_boundary(local_start) || !run.text.is_char_boundary(local_end) {
            return None;
        }

        let mut text = String::new();
        text.push_str(&run.text[..local_start]);
        if !inserted {
            text.push_str(replacement);
            inserted = true;
        }
        text.push_str(&run.text[local_end..]);

        if !text.is_empty() {
            new_runs.push(TextRun {
                text,
                style: run.style.clone(),
            });
        }
    }

    if !inserted {
        if let Some(last) = new_runs.last_mut() {
            last.text.push_str(replacement);
        } else {
            let fallback_style = para
                .runs
                .first()
                .map_or_else(TextStyle::default, |r| r.style.clone());
            new_runs.push(TextRun {
                text: replacement.to_string(),
                style: fallback_style,
            });
        }
    }

    if new_runs.is_empty() {
        let fallback_style = para
            .runs
            .first()
            .map_or_else(TextStyle::default, |r| r.style.clone());
        new_runs.push(TextRun {
            text: String::new(),
            style: fallback_style,
        });
    }

    para.runs = new_runs;
    Some(updated)
}

/// Computes all [`editpdf_model::TextBlockNode`] paragraph updates needed to replace every
/// occurrence of `query` with `replacement` across `doc`.
///
/// The returned `Vec<(PageId, NodeId, Vec<Paragraph>)>` can be passed directly into
/// `editpdf_model::ReplaceTextBatchCommand`.
#[must_use]
pub fn build_replace_all(
    doc: &Document,
    query: &str,
    replacement: &str,
    case_sensitive: bool,
) -> Vec<(PageId, NodeId, Vec<Paragraph>)> {
    if query.is_empty() {
        return Vec::new();
    }

    let mut updates = Vec::new();
    for page in &doc.pages {
        collect_replace_all_in_nodes(
            &page.nodes,
            page.id,
            query,
            replacement,
            case_sensitive,
            &mut updates,
        );
    }
    updates
}

fn collect_replace_all_in_nodes(
    nodes: &[SceneNode],
    page_id: PageId,
    query: &str,
    replacement: &str,
    case_sensitive: bool,
    out: &mut Vec<(PageId, NodeId, Vec<Paragraph>)>,
) {
    for node in nodes {
        match node {
            SceneNode::TextBlock(tb) => {
                let mut paragraphs = tb.paragraphs.clone();
                let mut changed = false;

                for p_idx in 0..paragraphs.len() {
                    let text = paragraph_plain_text(&paragraphs[p_idx]);
                    let ranges = find_match_ranges(&text, query, case_sensitive);
                    if ranges.is_empty() {
                        continue;
                    }
                    // Apply from end to start so earlier byte offsets remain valid.
                    for range in ranges.into_iter().rev() {
                        if let Some(next_paras) =
                            replace_match_in_paragraphs(&paragraphs, p_idx, range, replacement)
                        {
                            paragraphs = next_paras;
                            changed = true;
                        }
                    }
                }

                if changed {
                    out.push((page_id, tb.id, paragraphs));
                }
            }
            SceneNode::Group(group) => {
                collect_replace_all_in_nodes(
                    &group.children,
                    page_id,
                    query,
                    replacement,
                    case_sensitive,
                    out,
                );
            }
            _ => {}
        }
    }
}

fn paragraph_plain_text(paragraph: &Paragraph) -> String {
    let mut out = String::new();
    for run in &paragraph.runs {
        out.push_str(&run.text);
    }
    out
}

/// Finds all non-overlapping UTF-8 byte ranges matching `query` in `haystack`.
///
/// Case-insensitive matching maps each lowered character back to its original UTF-8 byte span
/// in `haystack`, preventing any invalid UTF-8 slice panics for multi-byte or length-changing
/// Unicode case folds.
fn find_match_ranges(haystack: &str, query: &str, case_sensitive: bool) -> Vec<Range<usize>> {
    if query.is_empty() || haystack.is_empty() {
        return Vec::new();
    }

    if case_sensitive {
        return haystack
            .match_indices(query)
            .map(|(start, matched)| start..(start + matched.len()))
            .collect();
    }

    let query_lower: Vec<char> = query.chars().flat_map(char::to_lowercase).collect();
    if query_lower.is_empty() {
        return Vec::new();
    }

    let mut lowered: Vec<(usize, usize, char)> = Vec::with_capacity(haystack.len());
    for (byte_start, ch) in haystack.char_indices() {
        let byte_end = byte_start + ch.len_utf8();
        for lc in ch.to_lowercase() {
            lowered.push((byte_start, byte_end, lc));
        }
    }

    let qlen = query_lower.len();
    let mut results = Vec::new();
    let mut i = 0;
    while i + qlen <= lowered.len() {
        let is_match = (0..qlen).all(|k| lowered[i + k].2 == query_lower[k]);
        if is_match {
            let start = lowered[i].0;
            let end = lowered[i + qlen - 1].1;
            results.push(start..end);
            i += qlen;
        } else {
            i += 1;
        }
    }
    results
}

fn build_snippet(text: &str, byte_range: &Range<usize>) -> String {
    const CONTEXT_CHARS: usize = 24;

    let prefix = &text[..byte_range.start];
    let snippet_start = prefix
        .char_indices()
        .rev()
        .nth(CONTEXT_CHARS.saturating_sub(1))
        .map_or(0, |(idx, _)| idx);

    let suffix = &text[byte_range.end..];
    let snippet_end = suffix
        .char_indices()
        .nth(CONTEXT_CHARS)
        .map_or(text.len(), |(idx, _)| byte_range.end + idx);

    let mut snippet = String::new();
    if snippet_start > 0 {
        snippet.push('…');
    }
    snippet.push_str(&text[snippet_start..snippet_end]);
    if snippet_end < text.len() {
        snippet.push('…');
    }
    snippet
}

#[cfg(test)]
mod tests {
    use editpdf_model::{Page, ReflowMode, TextBlockNode};
    use kurbo::{Affine, Rect};

    use super::*;

    fn sample_doc() -> Document {
        let mut doc = Document::new_empty();
        let mut page = Page::new_blank(PageId(1), Rect::new(0.0, 0.0, 595.0, 842.0));
        page.nodes.push(SceneNode::TextBlock(TextBlockNode {
            id: NodeId(10),
            origin: None,
            extra_origins: Vec::new(),
            dirty: false,
            bounds: Rect::new(40.0, 40.0, 300.0, 120.0),
            transform: Affine::IDENTITY,
            paragraphs: vec![
                Paragraph {
                    runs: vec![
                        TextRun {
                            text: String::from("Hello "),
                            style: TextStyle::default(),
                        },
                        TextRun {
                            text: String::from("Café world, hello!"),
                            style: TextStyle {
                                bold: true,
                                ..TextStyle::default()
                            },
                        },
                    ],
                    ..Paragraph::default()
                },
                Paragraph {
                    runs: vec![TextRun {
                        text: String::from("İstanbul café"),
                        style: TextStyle::default(),
                    }],
                    ..Paragraph::default()
                },
            ],
            reflow_mode: ReflowMode::AutoWrap,
        }));
        doc.pages.push(page);
        doc
    }

    #[test]
    fn find_in_document_case_sensitive_and_insensitive_utf8() {
        let doc = sample_doc();

        let exact = find_in_document(&doc, "Hello", true);
        assert_eq!(exact.len(), 1);
        assert_eq!(exact[0].page_id, PageId(1));
        assert_eq!(exact[0].node_id, NodeId(10));
        assert_eq!(exact[0].paragraph_index, 0);
        assert_eq!(exact[0].byte_range, 0..5);

        let ci = find_in_document(&doc, "hello", false);
        assert_eq!(ci.len(), 2);
        assert_eq!(ci[0].byte_range, 0..5);
        assert_eq!(ci[1].byte_range, 19..24);

        let accent = find_in_document(&doc, "CAFÉ", false);
        assert_eq!(accent.len(), 2);
        assert_eq!(accent[0].paragraph_index, 0);
        assert_eq!(accent[1].paragraph_index, 1);
    }

    #[test]
    fn replace_match_in_paragraphs_preserves_styles_across_runs() {
        let doc = sample_doc();
        let SceneNode::TextBlock(tb) = &doc.pages[0].nodes[0] else {
            panic!("expected TextBlock");
        };

        // Match spans across run 0 ("Hello ") and run 1 ("Café...").
        let updated =
            replace_match_in_paragraphs(&tb.paragraphs, 0, 3..11, "XYZ").expect("valid range");
        let combined: String = updated[0].runs.iter().map(|r| r.text.as_str()).collect();
        assert_eq!(combined, "HelXYZ world, hello!");
        assert!(!updated[0].runs[0].style.bold);
        assert!(updated[0].runs[1].style.bold);
    }

    #[test]
    fn build_replace_all_replaces_every_occurrence() {
        let doc = sample_doc();
        let updates = build_replace_all(&doc, "café", "bistro", false);
        assert_eq!(updates.len(), 1);
        let (page_id, node_id, paras) = &updates[0];
        assert_eq!(*page_id, PageId(1));
        assert_eq!(*node_id, NodeId(10));

        let p0: String = paras[0].runs.iter().map(|r| r.text.as_str()).collect();
        let p1: String = paras[1].runs.iter().map(|r| r.text.as_str()).collect();
        assert_eq!(p0, "Hello bistro world, hello!");
        assert_eq!(p1, "İstanbul bistro");
    }
}
