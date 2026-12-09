use super::*;
pub(crate) use socode_core::search::Matcher;

/// Which of a row's matches is the one the reader is on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Current {
    None,
    /// Every match, as on the message a saved search hit opened.
    All,
    /// One match, counted from the row's first.
    Nth(usize),
}
impl Current {
    fn is(self, index: usize) -> bool {
        match self {
            Current::None => false,
            Current::All => true,
            Current::Nth(nth) => nth == index,
        }
    }
    /// The same match, counted past `passed` earlier ones.
    fn after(self, passed: usize) -> Self {
        match self {
            Current::Nth(nth) => nth.checked_sub(passed).map_or(Current::None, Current::Nth),
            other => other,
        }
    }
}
/// What to mark in one row.
#[derive(Clone, Copy)]
pub(crate) struct Marks<'a> {
    pub matcher: &'a Matcher,
    pub current: Current,
}
/// What a transcript marks: every match, and the one the reader is on.
#[derive(Clone, PartialEq)]
pub(crate) struct SearchMark {
    pub matcher: Matcher,
    pub target: Target,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Target {
    None,
    /// A saved hit: the message starting at this row.
    Message(usize),
    /// A find's match: the row with this key, and the match's place in it.
    Match {
        row: (usize, usize),
        index: usize,
    },
}
impl SearchMark {
    pub(crate) fn current(&self, key: (usize, usize)) -> Current {
        match self.target {
            Target::Message(start) if start == key.0 => Current::All,
            Target::Match { row, index } if row == key => Current::Nth(index),
            _ => Current::None,
        }
    }
    pub(crate) fn marks(&self, key: (usize, usize)) -> Marks<'_> {
        Marks {
            matcher: &self.matcher,
            current: self.current(key),
        }
    }
}

pub(crate) fn search_background(current: bool) -> gpui::Hsla {
    let mut color = if current {
        accent_color()
    } else {
        rgb(0xe2c08d).into()
    };
    color.a = if current { 0.62 } else { 0.46 };
    color
}
pub(crate) fn row_text(row: &MarkdownRow) -> String {
    match &row.part {
        Part::Text { runs, .. } => runs.iter().map(|r| r.text.as_str()).collect(),
        Part::Table { cells, .. } => cells
            .iter()
            .flatten()
            .flatten()
            .map(|r| r.text.as_str())
            .collect(),
        Part::Code { fence, lines } => lines
            .clone()
            .map(|ix| fence.code[fence.lines[ix].clone()].to_owned())
            .collect::<Vec<_>>()
            .join("\n"),
        Part::Math(text) => text.clone(),
        Part::Mermaid { fence } => fence.code.to_string(),
        Part::Visual { caption, .. } => caption.clone(),
        Part::Rule => String::new(),
    }
}
/// The texts a find reads in a row, each on its own, in the order their
/// matches are marked: a paragraph, each table cell, each code line.
pub(crate) fn search_segments(row: &MarkdownRow) -> Vec<String> {
    let join = |runs: &[InlineRun]| runs.iter().map(|r| r.text.as_str()).collect::<String>();
    match &row.part {
        Part::Text { runs, .. } => vec![join(runs)],
        Part::Table { cells, .. } => cells.iter().flatten().map(|runs| join(runs)).collect(),
        Part::Code { fence, lines } => lines
            .clone()
            .map(|ix| fence.code[fence.lines[ix].clone()].to_owned())
            .collect(),
        _ => Vec::new(),
    }
}
pub(crate) fn mark_row(row: &mut MarkdownRow, marks: Marks) {
    let mut seen = 0;
    let mut mark = |runs: &mut Vec<InlineRun>| {
        let text = runs.iter().map(|r| r.text.as_str()).collect::<String>();
        let matches = marks.matcher.ranges(&text);
        if matches.is_empty() {
            return;
        }
        let mut marked = Vec::new();
        let mut offset = 0;
        for run in runs.drain(..) {
            let end = offset + run.text.len();
            let mut cuts = vec![offset, end];
            for m in &matches {
                if m.start > offset && m.start < end {
                    cuts.push(m.start);
                }
                if m.end > offset && m.end < end {
                    cuts.push(m.end);
                }
            }
            cuts.sort_unstable();
            cuts.dedup();
            for span in cuts.windows(2) {
                let mut style = run.style.clone();
                if let Some(index) = matches
                    .iter()
                    .position(|m| m.start < span[1] && m.end > span[0])
                {
                    style.search = Some(marks.current.is(seen + index));
                }
                marked.push(InlineRun {
                    text: run.text[span[0] - offset..span[1] - offset].to_owned(),
                    style,
                });
            }
            offset = end;
        }
        seen += matches.len();
        *runs = marked;
    };
    match &mut row.part {
        Part::Text { runs, .. } => mark(runs),
        Part::Table { cells, .. } => {
            for runs in cells.iter_mut().flatten() {
                mark(runs);
            }
        }
        _ => (),
    }
}
/// Compose matches with syntax colours without overlapping shaped text runs.
pub(crate) fn mark_styles(
    text: &str,
    styles: Vec<(Range<usize>, HighlightStyle)>,
    marks: Option<Marks>,
) -> Vec<(Range<usize>, HighlightStyle)> {
    mark_styles_counted(text, styles, marks).0
}
/// `mark_styles`, with how many matches the text held, for a caller that
/// marks the next piece of the same row.
pub(crate) fn mark_styles_counted(
    text: &str,
    styles: Vec<(Range<usize>, HighlightStyle)>,
    marks: Option<Marks>,
) -> (Vec<(Range<usize>, HighlightStyle)>, usize) {
    let Some(marks) = marks else {
        return (styles, 0);
    };
    let matches = marks.matcher.ranges(text);
    if matches.is_empty() {
        return (styles, 0);
    }
    let mut cuts = vec![0, text.len()];
    for (r, _) in &styles {
        cuts.extend([r.start, r.end]);
    }
    for r in &matches {
        cuts.extend([r.start, r.end]);
    }
    cuts.sort_unstable();
    cuts.dedup();
    let marked = cuts
        .windows(2)
        .map(|span| {
            let range = span[0]..span[1];
            let mut style = styles
                .iter()
                .find(|(r, _)| r.start <= range.start && r.end >= range.end)
                .map(|(_, s)| *s)
                .unwrap_or_default();
            if let Some(index) = matches
                .iter()
                .position(|m| m.start < range.end && m.end > range.start)
            {
                style.background_color = Some(search_background(marks.current.is(index)));
            }
            (range, style)
        })
        .collect();
    (marked, matches.len())
}
impl<'a> Marks<'a> {
    /// These marks for the next piece of the row, `passed` matches on.
    pub(crate) fn after(self, passed: usize) -> Self {
        Marks {
            matcher: self.matcher,
            current: self.current.after(passed),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn matches_span_inline_styles_and_preserve_utf8_and_syntax() {
        let mut row = MarkdownRow {
            part: Part::Text {
                runs: vec![
                    InlineRun {
                        text: "Find ca".into(),
                        style: Default::default(),
                    },
                    InlineRun {
                        text: "fé here".into(),
                        style: crate::markdown_model::InlineStyle {
                            bold: true,
                            ..Default::default()
                        },
                    },
                ],
                heading: 0,
            },
            indent: 0,
            quote: 0,
            marker: None,
            gap: 0.,
            word_start: 0,
        };
        let cafe = Matcher::literal("café").unwrap();
        mark_row(
            &mut row,
            Marks {
                matcher: &cafe,
                current: Current::All,
            },
        );
        assert_eq!(row_text(&row), "Find café here");
        let Part::Text { runs, .. } = row.part else {
            unreachable!()
        };
        assert_eq!(
            runs.iter()
                .filter(|r| r.style.search.is_some())
                .map(|r| r.text.as_str())
                .collect::<String>(),
            "café"
        );
        let styles = mark_styles(
            "é needle",
            vec![(
                0..9,
                HighlightStyle {
                    color: Some(rgb(0xffffff).into()),
                    ..Default::default()
                },
            )],
            Some(Marks {
                matcher: &Matcher::literal("needle").unwrap(),
                current: Current::All,
            }),
        );
        assert_eq!(styles.last().unwrap().0, 3..9);
        assert!(styles.last().unwrap().1.background_color.is_some());
    }
    fn text(text: &str) -> MarkdownRow {
        MarkdownRow {
            part: Part::Text {
                runs: vec![InlineRun {
                    text: text.into(),
                    style: Default::default(),
                }],
                heading: 0,
            },
            indent: 0,
            quote: 0,
            marker: None,
            gap: 0.,
            word_start: 0,
        }
    }
    #[test]
    fn only_the_match_the_reader_is_on_is_current() {
        let matcher = Matcher::literal("ab").unwrap();
        let mut row = text("ab AB xab");
        mark_row(
            &mut row,
            Marks {
                matcher: &matcher,
                current: Current::Nth(1),
            },
        );
        let Part::Text { runs, .. } = &row.part else {
            unreachable!()
        };
        let marked: Vec<_> = runs
            .iter()
            .filter_map(|run| Some((run.text.as_str(), run.style.search?)))
            .collect();
        assert_eq!(marked, [("ab", false), ("AB", true), ("ab", false)]);
        assert_eq!(search_segments(&row), ["ab AB xab"]);

        // A later piece of the same row counts on from the matches before it.
        let marks = Marks {
            matcher: &matcher,
            current: Current::Nth(2),
        };
        let (first, passed) = mark_styles_counted("ab ab", Vec::new(), Some(marks));
        assert_eq!(passed, 2);
        assert!(
            first
                .iter()
                .all(|(_, style)| style.background_color != Some(search_background(true)))
        );
        let second = mark_styles("x ab", Vec::new(), Some(marks.after(passed)));
        assert_eq!(second.last().unwrap().0, 2..4);
        assert_eq!(
            second.last().unwrap().1.background_color,
            Some(search_background(true))
        );
        assert_eq!(mark_styles("none", Vec::new(), None), Vec::new());
    }
}
