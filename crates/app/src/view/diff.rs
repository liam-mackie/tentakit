//! A compact unified line-diff, shared by the regex substitution preview and
//! the agent's proposed-edit preview. Standard LCS over lines, collapsed to
//! hunks with a few lines of context so a small edit inside a big buffer stays
//! legible instead of scrolling past screens of unchanged text.

use std::ops::Range;

use iced::widget::{Column, Row, container, text};
use iced::{Element, Length};

use crate::app::{Message, pad};
use crate::theme::{self, Tokens};

/// Unchanged lines kept on each side of a change; longer runs collapse.
const CONTEXT: usize = 3;
/// Above this many lines per side the LCS (O(n·m)) is skipped for a plain
/// whole-block replace, so a live preview stays responsive on huge buffers.
const LCS_LINE_CAP: usize = 1500;
/// Above this many tokens per side the intra-line LCS is skipped and the pair
/// renders as a whole-line change.
const INTRA_TOKEN_CAP: usize = 400;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Tag {
    Same,
    Add,
    Del,
}

struct Line {
    tag: Tag,
    text: String,
}

/// The unified diff of `old` → `new` as a mono tile: additions washed green,
/// removals red, unchanged context muted, long unchanged runs collapsed. Shows
/// "No changes" when the two are line-for-line identical.
pub fn view(t: Tokens, old: &str, new: &str) -> Element<'static, Message> {
    let lines = diff_lines(old, new);
    if lines.iter().all(|l| l.tag == Tag::Same) {
        return no_changes(t);
    }

    let keep = mark_context(&lines);
    let add_bg = t.mix(t.bg1, t.success, 0.16);
    let del_bg = t.mix(t.bg1, t.danger, 0.16);

    let mut col = Column::new().width(Length::Fill);
    let mut hidden = 0usize;
    for (i, line) in lines.iter().enumerate() {
        if !keep[i] {
            hidden += 1;
            continue;
        }
        if hidden > 0 {
            col = col.push(gap(t, hidden));
            hidden = 0;
        }
        let (sign, fg, bg) = match line.tag {
            Tag::Add => ('+', t.success, Some(add_bg)),
            Tag::Del => ('-', t.danger, Some(del_bg)),
            Tag::Same => (' ', t.fg_muted, None),
        };
        col = col.push(
            container(
                text(format!("{sign} {}", line.text)).size(12.5).font(theme::mono()).color(fg),
            )
            .width(Length::Fill)
            .padding(pad(1.0, 10.0))
            .style(theme::diff_line(bg, fg)),
        );
    }
    if hidden > 0 {
        col = col.push(gap(t, hidden));
    }

    container(col).width(Length::Fill).padding(pad(6.0, 0.0)).style(theme::tile(t)).into()
}

/// One populated side of a split row: the line, its colours, and the byte
/// ranges of the text that actually changed within it.
struct Side {
    text: String,
    fg: iced::Color,
    bg: Option<iced::Color>,
    emph: Vec<Range<usize>>,
}

/// The side-by-side diff of `old` → `new`: the original on the left, the result
/// on the right, aligned row-for-row. A change block pairs its removals with its
/// additions line by line; a side with no counterpart shows a blank cell. Paired
/// lines get [`intra_line`] emphasis over the exact text that changed. Same
/// context, collapsing, and "No changes" behaviour as [`view`].
pub fn split_view(t: Tokens, old: &str, new: &str) -> Element<'static, Message> {
    let lines = diff_lines(old, new);
    if lines.iter().all(|l| l.tag == Tag::Same) {
        return no_changes(t);
    }

    let keep = mark_context(&lines);
    let add_bg = t.mix(t.bg1, t.success, 0.16);
    let del_bg = t.mix(t.bg1, t.danger, 0.16);

    let split_row = move |left, right| -> Element<'static, Message> {
        Row::new().spacing(2.0).push(cell(t, left)).push(cell(t, right)).into()
    };

    let mut col = Column::new().width(Length::Fill);
    let mut hidden = 0usize;
    let mut i = 0;
    while i < lines.len() {
        if !keep[i] {
            hidden += 1;
            i += 1;
            continue;
        }
        if hidden > 0 {
            col = col.push(gap(t, hidden));
            hidden = 0;
        }
        if lines[i].tag == Tag::Same {
            let same = |s: &str| Side {
                text: s.to_string(),
                fg: t.fg_muted,
                bg: None,
                emph: Vec::new(),
            };
            let s = lines[i].text.as_str();
            col = col.push(split_row(Some(same(s)), Some(same(s))));
            i += 1;
            continue;
        }
        // A change block: gather its removals and additions, then pair them.
        let mut dels: Vec<&str> = Vec::new();
        let mut adds: Vec<&str> = Vec::new();
        while i < lines.len() && keep[i] && lines[i].tag != Tag::Same {
            match lines[i].tag {
                Tag::Del => dels.push(&lines[i].text),
                Tag::Add => adds.push(&lines[i].text),
                Tag::Same => unreachable!(),
            }
            i += 1;
        }
        for k in 0..dels.len().max(adds.len()) {
            let (del_emph, add_emph) = match (dels.get(k), adds.get(k)) {
                (Some(d), Some(a)) => intra_line(d, a).unwrap_or_default(),
                _ => Default::default(),
            };
            let left = dels.get(k).map(|s| Side {
                text: (*s).to_string(),
                fg: t.danger,
                bg: Some(del_bg),
                emph: del_emph,
            });
            let right = adds.get(k).map(|s| Side {
                text: (*s).to_string(),
                fg: t.success,
                bg: Some(add_bg),
                emph: add_emph,
            });
            col = col.push(split_row(left, right));
        }
    }
    if hidden > 0 {
        col = col.push(gap(t, hidden));
    }

    container(col).width(Length::Fill).padding(pad(6.0, 0.0)).style(theme::tile(t)).into()
}

/// A side of one split row (blank when the other side has no counterpart).
/// Emphasis ranges render under a stronger wash of the line's own hue, with the
/// text lifted to full foreground so the changed part stays readable on it.
fn cell(t: Tokens, side: Option<Side>) -> Element<'static, Message> {
    let Some(Side { text: s, fg, bg, emph }) = side else {
        return container(text("").size(12.5).font(theme::mono()))
            .width(Length::FillPortion(1))
            .padding(pad(1.0, 10.0))
            .style(theme::diff_line(None, t.fg_faint))
            .into();
    };
    let line: Element<'static, Message> = if emph.is_empty() {
        text(s).size(12.5).font(theme::mono()).color(fg).width(Length::Fill).into()
    } else {
        let emph_bg = t.mix(t.bg1, fg, 0.45);
        let mut spans: Vec<iced::widget::text::Span<'static, (), iced::Font>> = Vec::new();
        let mut pos = 0;
        for r in &emph {
            if pos < r.start {
                spans.push(iced::widget::span(s[pos..r.start].to_string()).color(fg));
            }
            spans.push(
                iced::widget::span(s[r.clone()].to_string())
                    .color(t.fg)
                    .background(emph_bg)
                    .border(iced::border::rounded(2.0)),
            );
            pos = r.end;
        }
        if pos < s.len() {
            spans.push(iced::widget::span(s[pos..].to_string()).color(fg));
        }
        iced::widget::rich_text(spans).size(12.5).font(theme::mono()).width(Length::Fill).into()
    };
    container(line)
        .width(Length::FillPortion(1))
        .padding(pad(1.0, 10.0))
        .style(theme::diff_line(bg, fg))
        .into()
}

/// The "No changes" tile shown when the two texts are line-for-line identical.
fn no_changes(t: Tokens) -> Element<'static, Message> {
    container(text("No changes").size(12.0).font(theme::mono()).color(t.fg_faint))
        .width(Length::Fill)
        .padding(pad(10.0, 12.0))
        .style(theme::tile(t))
        .into()
}

/// The "⋯ N unchanged lines" separator standing in for a collapsed run.
fn gap(t: Tokens, n: usize) -> Element<'static, Message> {
    let label = if n == 1 { "⋯ 1 unchanged line".to_string() } else { format!("⋯ {n} unchanged lines") };
    container(text(label).size(11.0).font(theme::mono()).color(t.fg_faint))
        .width(Length::Fill)
        .padding(pad(3.0, 10.0))
        .into()
}

/// Which lines to render: every change, plus [`CONTEXT`] unchanged lines on
/// each side of one. The rest collapse into a gap marker.
fn mark_context(lines: &[Line]) -> Vec<bool> {
    let mut keep = vec![false; lines.len()];
    for (i, line) in lines.iter().enumerate() {
        if line.tag == Tag::Same {
            continue;
        }
        let lo = i.saturating_sub(CONTEXT);
        let hi = (i + CONTEXT + 1).min(lines.len());
        keep[lo..hi].fill(true);
    }
    keep
}

/// The LCS line diff of `old` → `new`. Beyond [`LCS_LINE_CAP`] lines a side, it
/// degrades to "delete everything, then add everything" rather than run the
/// quadratic table.
fn diff_lines(old: &str, new: &str) -> Vec<Line> {
    let a: Vec<&str> = old.lines().collect();
    let b: Vec<&str> = new.lines().collect();

    if a.len() > LCS_LINE_CAP || b.len() > LCS_LINE_CAP {
        let mut out: Vec<Line> =
            a.iter().map(|l| Line { tag: Tag::Del, text: (*l).to_string() }).collect();
        out.extend(b.iter().map(|l| Line { tag: Tag::Add, text: (*l).to_string() }));
        return out;
    }

    let (n, m) = (a.len(), b.len());
    // Flat DP table of LCS lengths for suffixes: dp[i*(m+1) + j].
    let mut dp = vec![0u32; (n + 1) * (m + 1)];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            dp[i * (m + 1) + j] = if a[i] == b[j] {
                dp[(i + 1) * (m + 1) + (j + 1)] + 1
            } else {
                dp[(i + 1) * (m + 1) + j].max(dp[i * (m + 1) + (j + 1)])
            };
        }
    }

    let mut out = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < n && j < m {
        if a[i] == b[j] {
            out.push(Line { tag: Tag::Same, text: a[i].to_string() });
            i += 1;
            j += 1;
        } else if dp[(i + 1) * (m + 1) + j] >= dp[i * (m + 1) + (j + 1)] {
            out.push(Line { tag: Tag::Del, text: a[i].to_string() });
            i += 1;
        } else {
            out.push(Line { tag: Tag::Add, text: b[j].to_string() });
            j += 1;
        }
    }
    while i < n {
        out.push(Line { tag: Tag::Del, text: a[i].to_string() });
        i += 1;
    }
    while j < m {
        out.push(Line { tag: Tag::Add, text: b[j].to_string() });
        j += 1;
    }
    out
}

/// Word-ish tokens of `s` as byte ranges: runs of identifier characters, runs
/// of whitespace, single characters of anything else. The unit [`intra_line`]
/// compares, so an edited word highlights whole rather than char-by-char.
fn tokenize(s: &str) -> Vec<Range<usize>> {
    fn class(c: char) -> u8 {
        match c {
            c if c.is_alphanumeric() || c == '_' => 0,
            c if c.is_whitespace() => 1,
            _ => 2,
        }
    }
    let mut out: Vec<Range<usize>> = Vec::new();
    let mut prev = None;
    for (i, c) in s.char_indices() {
        let cl = class(c);
        match out.last_mut() {
            Some(last) if prev == Some(cl) && cl != 2 => last.end = i + c.len_utf8(),
            _ => out.push(i..i + c.len_utf8()),
        }
        prev = Some(cl);
    }
    out
}

/// Changed byte ranges per side, one `Vec` for `a` and one for `b`.
type SidePair = (Vec<Range<usize>>, Vec<Range<usize>>);

/// The byte ranges of `a` and `b` that differ, by LCS over [`tokenize`]'s
/// tokens, adjacent changed tokens merged into one range. `None` when a side
/// exceeds [`INTRA_TOKEN_CAP`] or the pair shares less than half its tokens —
/// a rewrite reads better as a plain wash than a line-wide highlight. Tokens,
/// not bytes: renaming the identifiers in `log_totals(total)` swaps most of
/// the line's characters but leaves its shape intact, and should highlight.
fn intra_line(a: &str, b: &str) -> Option<SidePair> {
    let ta = tokenize(a);
    let tb = tokenize(b);
    if ta.len() > INTRA_TOKEN_CAP || tb.len() > INTRA_TOKEN_CAP {
        return None;
    }

    let (n, m) = (ta.len(), tb.len());
    let mut dp = vec![0u32; (n + 1) * (m + 1)];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            dp[i * (m + 1) + j] = if a[ta[i].clone()] == b[tb[j].clone()] {
                dp[(i + 1) * (m + 1) + (j + 1)] + 1
            } else {
                dp[(i + 1) * (m + 1) + j].max(dp[i * (m + 1) + (j + 1)])
            };
        }
    }

    fn push(v: &mut Vec<Range<usize>>, r: Range<usize>) {
        match v.last_mut() {
            Some(last) if last.end == r.start => last.end = r.end,
            _ => v.push(r),
        }
    }

    let (mut ra, mut rb) = (Vec::new(), Vec::new());
    let mut common = 0usize;
    let (mut i, mut j) = (0, 0);
    while i < n && j < m {
        if a[ta[i].clone()] == b[tb[j].clone()] {
            common += 1;
            i += 1;
            j += 1;
        } else if dp[(i + 1) * (m + 1) + j] >= dp[i * (m + 1) + (j + 1)] {
            push(&mut ra, ta[i].clone());
            i += 1;
        } else {
            push(&mut rb, tb[j].clone());
            j += 1;
        }
    }
    while i < n {
        push(&mut ra, ta[i].clone());
        i += 1;
    }
    while j < m {
        push(&mut rb, tb[j].clone());
        j += 1;
    }

    (common * 2 >= n.max(m)).then_some((ra, rb))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tags(old: &str, new: &str) -> Vec<(Tag, String)> {
        diff_lines(old, new).into_iter().map(|l| (l.tag, l.text)).collect()
    }

    #[test]
    fn identical_is_all_same() {
        let d = tags("a\nb\nc", "a\nb\nc");
        assert!(d.iter().all(|(t, _)| *t == Tag::Same));
    }

    #[test]
    fn single_line_change_is_del_then_add() {
        let d = tags("a\nb\nc", "a\nB\nc");
        assert_eq!(d[0], (Tag::Same, "a".into()));
        assert!(d.contains(&(Tag::Del, "b".into())));
        assert!(d.contains(&(Tag::Add, "B".into())));
        assert_eq!(d.last().unwrap(), &(Tag::Same, "c".into()));
    }

    #[test]
    fn pure_insert_and_delete() {
        assert_eq!(tags("", "x"), vec![(Tag::Add, "x".into())]);
        assert_eq!(tags("x", ""), vec![(Tag::Del, "x".into())]);
    }

    #[test]
    fn intra_line_marks_the_changed_word() {
        let (del, add) = intra_line("let x = foo(1);", "let x = bar(1);").unwrap();
        assert_eq!(del, vec![8..11]);
        assert_eq!(add, vec![8..11]);
        assert_eq!(&"let x = foo(1);"[8..11], "foo");
    }

    #[test]
    fn intra_line_pure_insert_marks_only_one_side() {
        let (del, add) = intra_line("let x = 1;", "let mut x = 1;").unwrap();
        assert!(del.is_empty());
        assert_eq!(add, vec![4..8]);
        assert_eq!(&"let mut x = 1;"[4..8], "mut ");
    }

    #[test]
    fn intra_line_merges_adjacent_changed_tokens() {
        let (del, add) = intra_line("a.b.c = value + 1", "a_b_c = value + 1").unwrap();
        assert_eq!(del, vec![0..5]);
        assert_eq!(add, vec![0..5]);
    }

    #[test]
    fn intra_line_highlights_identifier_heavy_lines() {
        // Most of the *bytes* change, but the line's shape survives: guard on
        // tokens, so both renamed identifiers still get emphasis.
        let (del, add) = intra_line("log_totals(total);", "log_sums(sum);").unwrap();
        assert_eq!(del, vec![0..10, 11..16]);
        assert_eq!(add, vec![0..8, 9..12]);
    }

    #[test]
    fn intra_line_rejects_whole_line_rewrites() {
        assert!(intra_line("totally different text", "nothing shared here!").is_none());
    }

    #[test]
    fn intra_line_handles_multibyte_chars() {
        let (del, add) = intra_line("say “hello” now", "say “héllo” now").unwrap();
        assert_eq!(del.len(), 1);
        assert_eq!(add.len(), 1);
        assert_eq!(&"say “hello” now"[del[0].clone()], "hello");
        assert_eq!(&"say “héllo” now"[add[0].clone()], "héllo");
    }

    #[test]
    fn tokenize_groups_words_and_splits_punctuation() {
        let s = "foo_1.bar  baz";
        let toks: Vec<&str> = tokenize(s).into_iter().map(|r| &s[r]).collect();
        assert_eq!(toks, vec!["foo_1", ".", "bar", "  ", "baz"]);
    }

    #[test]
    fn context_collapses_far_from_changes() {
        // Ten unchanged lines then one change: the head collapses, the change
        // and its CONTEXT neighbours stay.
        let old = (0..10).map(|n| n.to_string()).collect::<Vec<_>>().join("\n");
        let new = format!("{old}\nnew");
        let lines = diff_lines(&old, &new);
        let keep = mark_context(&lines);
        assert!(keep.iter().any(|k| !k), "expected some lines collapsed");
        // The added line is always kept.
        let added = lines.iter().position(|l| l.tag == Tag::Add).unwrap();
        assert!(keep[added]);
    }
}
