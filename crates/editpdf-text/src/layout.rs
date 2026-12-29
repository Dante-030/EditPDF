use std::borrow::Cow;
use std::fmt;

use editpdf_model::{ReflowMode, TextAlign, TextBlockNode};
use parley::{
    Alignment, AlignmentOptions, FontContext, FontFamily, FontStyle, FontWeight, LayoutContext,
    LineHeight, StyleProperty,
};

/// A single laid-out line produced by [`TextLayoutEngine`].
#[derive(Debug, Clone, PartialEq)]
pub struct LaidOutLine {
    /// Text content on this line (trailing newline stripped).
    pub text: String,
    /// Baseline Y coordinate relative to the top of the [`TextBlockNode`].
    pub baseline_y: f32,
    /// Inline advance width of the line in points.
    pub width: f32,
    /// Total height of the line box in points.
    pub height: f32,
}

/// Complete paragraph-and-line layout metrics for a [`TextBlockNode`].
#[derive(Debug, Clone, PartialEq)]
pub struct LaidOutBlock {
    /// Ordered visual lines across all paragraphs in the text block.
    pub lines: Vec<LaidOutLine>,
    /// Total vertical height consumed by the laid-out block in points.
    pub total_height: f32,
}

/// Stateful `parley` text layout engine wrapping a shared [`FontContext`] and [`LayoutContext`].
pub struct TextLayoutEngine {
    font_cx: FontContext,
    layout_cx: LayoutContext<[u8; 4]>,
}

impl fmt::Debug for TextLayoutEngine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TextLayoutEngine").finish_non_exhaustive()
    }
}

impl Default for TextLayoutEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl TextLayoutEngine {
    /// Creates a new [`TextLayoutEngine`] initialized with system fonts.
    #[must_use]
    pub fn new() -> Self {
        Self {
            font_cx: FontContext::new(),
            layout_cx: LayoutContext::new(),
        }
    }

    /// Lays out all paragraphs in `block`, respecting `block.bounds.width()`,
    /// `block.reflow_mode`, per-run [`editpdf_model::TextStyle`], and `Paragraph.alignment`.
    pub fn layout_text_block(&mut self, block: &TextBlockNode) -> LaidOutBlock {
        let max_width = match block.reflow_mode {
            ReflowMode::AutoWrap if block.bounds.width() > 0.0 => Some(block.bounds.width() as f32),
            _ => None,
        };

        let mut lines = Vec::new();
        let mut y_offset = 0.0_f32;

        for paragraph in &block.paragraphs {
            y_offset += paragraph.space_before.max(0.0);

            let mut para_text = String::new();
            let mut run_ranges = Vec::with_capacity(paragraph.runs.len());
            for run in &paragraph.runs {
                let start = para_text.len();
                para_text.push_str(&run.text);
                let end = para_text.len();
                run_ranges.push((start..end, &run.style));
            }

            let default_font_size = paragraph
                .runs
                .first()
                .map_or(12.0_f32, |r| r.style.font_size.max(1.0));
            let line_height_mult = paragraph.line_height.max(1.0);

            if para_text.is_empty() {
                let empty_height = default_font_size * line_height_mult;
                lines.push(LaidOutLine {
                    text: String::new(),
                    baseline_y: y_offset + default_font_size,
                    width: 0.0,
                    height: empty_height,
                });
                y_offset += empty_height + paragraph.space_after.max(0.0);
                continue;
            }

            let mut builder =
                self.layout_cx
                    .ranged_builder(&mut self.font_cx, &para_text, 1.0, false);

            builder.push_default(StyleProperty::FontSize(default_font_size));
            builder.push_default(StyleProperty::LineHeight(LineHeight::FontSizeRelative(
                line_height_mult,
            )));
            if let Some(first_run) = paragraph.runs.first() {
                let style = &first_run.style;
                builder.push_default(StyleProperty::FontFamily(FontFamily::Source(
                    Cow::Borrowed(style.font_family.as_str()),
                )));
                builder.push_default(StyleProperty::FontWeight(if style.bold {
                    FontWeight::new(700.0)
                } else {
                    FontWeight::new(400.0)
                }));
                builder.push_default(StyleProperty::FontStyle(if style.italic {
                    FontStyle::Italic
                } else {
                    FontStyle::Normal
                }));
                builder.push_default(StyleProperty::Underline(style.underline));
                builder.push_default(StyleProperty::LetterSpacing(style.letter_spacing));
                builder.push_default(StyleProperty::Brush([
                    style.color.r,
                    style.color.g,
                    style.color.b,
                    style.color.a,
                ]));
            }

            for (range, style) in &run_ranges {
                if range.is_empty() {
                    continue;
                }
                builder.push(
                    StyleProperty::FontSize(style.font_size.max(1.0)),
                    range.clone(),
                );
                builder.push(
                    StyleProperty::FontFamily(FontFamily::Source(Cow::Borrowed(
                        style.font_family.as_str(),
                    ))),
                    range.clone(),
                );
                builder.push(
                    StyleProperty::FontWeight(if style.bold {
                        FontWeight::new(700.0)
                    } else {
                        FontWeight::new(400.0)
                    }),
                    range.clone(),
                );
                builder.push(
                    StyleProperty::FontStyle(if style.italic {
                        FontStyle::Italic
                    } else {
                        FontStyle::Normal
                    }),
                    range.clone(),
                );
                builder.push(StyleProperty::Underline(style.underline), range.clone());
                builder.push(
                    StyleProperty::LetterSpacing(style.letter_spacing),
                    range.clone(),
                );
                builder.push(
                    StyleProperty::Brush([
                        style.color.r,
                        style.color.g,
                        style.color.b,
                        style.color.a,
                    ]),
                    range.clone(),
                );
            }

            let mut layout = builder.build(&para_text);
            let alignment = match paragraph.alignment {
                TextAlign::Left => Alignment::Left,
                TextAlign::Center => Alignment::Center,
                TextAlign::Right => Alignment::Right,
                TextAlign::Justify => Alignment::Justify,
            };
            layout.set_alignment(alignment, AlignmentOptions::default());
            layout.break_all_lines(max_width);

            for line in layout.lines() {
                let text_range = line.text_range();
                let line_text = para_text
                    .get(text_range)
                    .unwrap_or("")
                    .trim_end_matches(['\r', '\n'])
                    .to_string();
                let metrics = line.metrics();
                lines.push(LaidOutLine {
                    text: line_text,
                    baseline_y: y_offset + metrics.baseline,
                    width: metrics.advance,
                    height: metrics.line_height,
                });
            }

            let para_height = layout.height();
            y_offset += if para_height > 0.0 {
                para_height
            } else {
                default_font_size * line_height_mult
            };
            y_offset += paragraph.space_after.max(0.0);
        }

        LaidOutBlock {
            lines,
            total_height: y_offset,
        }
    }
}
