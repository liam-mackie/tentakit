//! Regex tester: run a pattern against the input in a chosen flavor, showing
//! every match and capture group, or substituting a replacement template.
//!
//! Three engines back the flavors: the `regex` crate (Rust), `fancy-regex`
//! (PCRE-style lookaround/backreferences), and `regress` (ECMAScript). Each is
//! normalised into [`MatchData`] so sections, marks, and replacement expansion
//! are engine-agnostic.

use std::ops::Range;

use crate::tool::*;

/// Collection stops here — far beyond any real use, it only bounds pathology.
const MATCH_CAP: usize = 10_000;
/// Sections rendered per run by default; the rest collapse into a trailing
/// summary row. The unspec'd `limit` param raises it (the UI's "Show more").
const SECTION_CAP: usize = 100;
/// Highlight spans handed to the UI; rich text slows down far past this.
const MARK_CAP: usize = 1_000;

pub struct RegexTest;

impl Tool for RegexTest {
    fn id(&self) -> &'static str {
        "regex"
    }
    fn name(&self) -> &'static str {
        "Regex Tester"
    }
    fn category(&self) -> Category {
        Category::Text
    }
    fn description(&self) -> &'static str {
        "Test a regular expression against text: matches, capture groups, replacements."
    }
    fn keywords(&self) -> &'static [&'static str] {
        &[
            "regex", "regexp", "regular", "expression", "match", "capture", "group", "pattern",
            "grep", "replace", "substitute", "pcre", "ecma",
        ]
    }
    fn live(&self) -> bool {
        true
    }
    /// The body is the match list (or substitution result), not a
    /// transformation to commit — and the tool has its own "replace" mode, so
    /// a panel-level Replace next to it only confuses.
    fn replaceable(&self) -> bool {
        false
    }
    fn params(&self) -> Vec<ParamSpec> {
        vec![
            ParamSpec::expression("pattern", "Pattern", ""),
            ParamSpec::expression("replacement", "Replacement — $1, ${name}", "")
                .only_when("mode", "replace"),
            ParamSpec::choice("flavor", "Flavor", vec!["rust", "pcre", "ecma"], "rust")
                .option_hints(&[
                    ("rust", "Rust regex crate — linear time; no lookaround or backreferences"),
                    ("pcre", "PCRE-style — lookaround, backreferences, atomic groups"),
                    ("ecma", "JavaScript (ECMAScript) regex semantics"),
                ]),
            ParamSpec::boolean("i", "i", false).hint("Case-insensitive"),
            ParamSpec::boolean("m", "m", false)
                .hint("Multiline — ^ and $ also match at line breaks"),
            ParamSpec::boolean("s", "s", false).hint("Dot matches newlines too"),
            ParamSpec::choice("mode", "Mode", vec!["match", "replace"], "match").option_hints(&[
                ("match", "List every match and its capture groups"),
                ("replace", "Substitute every match with the replacement template"),
            ]),
        ]
    }
    fn run(&self, input: &Input, params: &Params) -> Result<Output, ToolError> {
        // No trimming: every offset reported must index the text as given.
        let text = input.as_str();
        let pattern = params.get_or("pattern", "");
        if pattern.is_empty() {
            return Err(ToolError::Invalid("enter a pattern".into()));
        }
        let flags =
            Flags { i: params.get_bool("i"), m: params.get_bool("m"), s: params.get_bool("s") };
        let (matches, names) = find_matches(params.get_or("flavor", "rust"), pattern, flags, text)?;

        let mut out = if params.get_or("mode", "match") == "replace" {
            let (replaced, marks) =
                replace_all(text, &matches, params.get_or("replacement", ""), &names);
            let result =
                MarkedText { text: replaced.clone(), marks, match_count: matches.len() };
            Output::mono(replaced).with_result(result)
        } else {
            Output::mono(
                matches.iter().map(|m| &text[m.range.clone()]).collect::<Vec<_>>().join("\n"),
            )
        };
        // `limit` is set by the UI's "Show more", not a ParamSpec control.
        let limit =
            params.get("limit").and_then(|v| v.parse().ok()).unwrap_or(SECTION_CAP);
        out = out
            .with_sections(match_sections(text, &matches, &names, limit))
            .with_marks(build_marks(text, &matches, &names));
        Ok(out)
    }
}

#[derive(Debug, Clone, Copy)]
struct Flags {
    i: bool,
    m: bool,
    s: bool,
}

/// One match, engine-agnostic: the whole-match byte range plus each capture
/// group's range (`None` when the group didn't participate). Group `n` lives
/// at `groups[n - 1]`.
#[derive(Debug, Clone)]
struct MatchData {
    range: Range<usize>,
    groups: Vec<Option<Range<usize>>>,
}

/// Capture-group names by position (`names[n - 1]` for group `n`).
type Names = Vec<Option<String>>;

fn find_matches(
    flavor: &str,
    pattern: &str,
    flags: Flags,
    text: &str,
) -> Result<(Vec<MatchData>, Names), ToolError> {
    match flavor {
        "pcre" => find_pcre(pattern, flags, text),
        "ecma" => find_ecma(pattern, flags, text),
        _ => find_rust(pattern, flags, text),
    }
}

fn find_rust(pattern: &str, flags: Flags, text: &str) -> Result<(Vec<MatchData>, Names), ToolError> {
    let re = ::regex::RegexBuilder::new(pattern)
        .case_insensitive(flags.i)
        .multi_line(flags.m)
        .dot_matches_new_line(flags.s)
        .build()
        .map_err(|e| ToolError::Invalid(e.to_string()))?;
    let names = re.capture_names().skip(1).map(|n| n.map(str::to_string)).collect();
    let matches = re
        .captures_iter(text)
        .take(MATCH_CAP)
        .map(|caps| MatchData {
            range: caps.get(0).expect("group 0 always participates").range(),
            groups: (1..caps.len()).map(|g| caps.get(g).map(|m| m.range())).collect(),
        })
        .collect();
    Ok((matches, names))
}

fn find_pcre(pattern: &str, flags: Flags, text: &str) -> Result<(Vec<MatchData>, Names), ToolError> {
    // fancy-regex understands inline flags, so `(?ims)` prefixing covers the
    // toggles without depending on builder options it may not expose.
    let re = ::fancy_regex::RegexBuilder::new(&inline_flags(pattern, flags))
        .backtrack_limit(1_000_000)
        .build()
        .map_err(|e| ToolError::Invalid(e.to_string()))?;
    let names = re.capture_names().skip(1).map(|n| n.map(str::to_string)).collect();
    let mut matches = Vec::new();
    for caps in re.captures_iter(text).take(MATCH_CAP) {
        // Matching itself can fail here: fancy-regex reports a blown
        // backtrack limit per attempt, not at compile time.
        let caps = caps.map_err(|e| ToolError::Other(format!("matching failed: {e}")))?;
        matches.push(MatchData {
            range: caps.get(0).expect("group 0 always participates").range(),
            groups: (1..caps.len()).map(|g| caps.get(g).map(|m| m.range())).collect(),
        });
    }
    Ok((matches, names))
}

fn find_ecma(pattern: &str, flags: Flags, text: &str) -> Result<(Vec<MatchData>, Names), ToolError> {
    let re_flags = ::regress::Flags {
        icase: flags.i,
        multiline: flags.m,
        dot_all: flags.s,
        ..Default::default()
    };
    let re = ::regress::Regex::with_flags(pattern, re_flags)
        .map_err(|e| ToolError::Invalid(e.to_string()))?;
    let matches = re
        .find_iter(text)
        .take(MATCH_CAP)
        .map(|m| MatchData { range: m.range(), groups: m.captures.clone() })
        .collect();
    Ok((matches, ecma_group_names(pattern)))
}

fn inline_flags(pattern: &str, flags: Flags) -> String {
    let mut f = String::new();
    if flags.i {
        f.push('i');
    }
    if flags.m {
        f.push('m');
    }
    if flags.s {
        f.push('s');
    }
    if f.is_empty() { pattern.to_string() } else { format!("(?{f}){pattern}") }
}

/// Group names scanned straight from the pattern: regress exposes no name
/// table, but ECMA capture numbering is syntactic — every bare `(` and every
/// `(?<name>` captures, in order; any other `(?` construct (including the
/// `(?<=`/`(?<!` lookbehinds) does not. Escapes and character classes are
/// honoured so their parens don't count.
fn ecma_group_names(pattern: &str) -> Names {
    let chars: Vec<char> = pattern.chars().collect();
    let mut names = Vec::new();
    let mut in_class = false;
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '\\' => i += 1,
            '[' if !in_class => in_class = true,
            ']' if in_class => in_class = false,
            '(' if !in_class => {
                if chars.get(i + 1) == Some(&'?') {
                    if chars.get(i + 2) == Some(&'<')
                        && !matches!(chars.get(i + 3), Some('=') | Some('!'))
                    {
                        let name: String =
                            chars[i + 3..].iter().take_while(|&&c| c != '>').collect();
                        names.push(Some(name));
                    }
                } else {
                    names.push(None);
                }
            }
            _ => {}
        }
        i += 1;
    }
    names
}

/// The captured text of group `n` (0 = whole match), empty when it didn't
/// participate.
fn group_text<'t>(text: &'t str, m: &MatchData, n: usize) -> &'t str {
    if n == 0 {
        return &text[m.range.clone()];
    }
    match m.groups.get(n - 1) {
        Some(Some(r)) => &text[r.clone()],
        _ => "",
    }
}

/// Expand a replacement template over one match: `$1`/`$12` by number,
/// `${name}` (or `${2}`) by name, `$0` the whole match, `$$` a literal `$`.
/// A group that doesn't exist or didn't participate expands to nothing —
/// matching the `regex` crate's convention. A two-digit reference past the
/// group count falls back to one digit plus a literal, so `$12` with one
/// group reads as `$1` then `2`.
fn expand(template: &str, text: &str, m: &MatchData, names: &Names) -> String {
    let mut out = String::new();
    let mut it = template.chars().peekable();
    while let Some(c) = it.next() {
        if c != '$' {
            out.push(c);
            continue;
        }
        match it.peek() {
            Some('$') => {
                out.push('$');
                it.next();
            }
            Some('{') => {
                it.next();
                let mut name = String::new();
                let mut closed = false;
                for c in it.by_ref() {
                    if c == '}' {
                        closed = true;
                        break;
                    }
                    name.push(c);
                }
                if !closed {
                    // An unterminated brace is literal text, not a reference.
                    out.push_str("${");
                    out.push_str(&name);
                } else if let Ok(n) = name.parse::<usize>() {
                    out.push_str(group_text(text, m, n));
                } else if let Some(idx) =
                    names.iter().position(|g| g.as_deref() == Some(name.as_str()))
                {
                    out.push_str(group_text(text, m, idx + 1));
                }
            }
            Some(d) if d.is_ascii_digit() => {
                let mut digits = String::new();
                while digits.len() < 2 && it.peek().is_some_and(|c| c.is_ascii_digit()) {
                    digits.push(it.next().expect("peeked"));
                }
                let n: usize = digits.parse().expect("ascii digits");
                if digits.len() == 2 && n > m.groups.len() {
                    let first = digits[..1].parse::<usize>().expect("ascii digit");
                    out.push_str(group_text(text, m, first));
                    out.push_str(&digits[1..]);
                } else {
                    out.push_str(group_text(text, m, n));
                }
            }
            _ => out.push('$'),
        }
    }
    out
}

/// The whole text with every match replaced by the expanded template, plus a
/// mark over each injected span so the UI can show what landed where (an
/// expansion to nothing leaves no mark — there's nothing to tint). Matches
/// arrive in ascending, non-overlapping order from the engines.
fn replace_all(
    text: &str,
    matches: &[MatchData],
    template: &str,
    names: &Names,
) -> (String, Vec<Mark>) {
    let mut out = String::new();
    let mut marks = Vec::new();
    let mut last = 0;
    for (i, m) in matches.iter().enumerate() {
        out.push_str(&text[last..m.range.start]);
        let start = out.len();
        out.push_str(&expand(template, text, m, names));
        if out.len() > start && marks.len() < MARK_CAP {
            marks.push(Mark { range: start..out.len(), match_index: i, group: None });
        }
        last = m.range.end;
    }
    out.push_str(&text[last..]);
    (out, marks)
}

/// Line starts (byte offsets) of a text, for mapping match offsets to the
/// `Ln 3, Col 5` labels the sections show. Built once per run.
struct LineIndex(Vec<usize>);

impl LineIndex {
    fn new(text: &str) -> Self {
        let mut starts = vec![0];
        starts.extend(
            text.bytes().enumerate().filter(|&(_, b)| b == b'\n').map(|(i, _)| i + 1),
        );
        Self(starts)
    }

    /// The 1-based (line, column) of a byte offset; columns count characters,
    /// not bytes, so the label matches what a reader would count.
    fn line_col(&self, text: &str, offset: usize) -> (usize, usize) {
        let line = self.0.partition_point(|&start| start <= offset);
        let col = text[self.0[line - 1]..offset].chars().count() + 1;
        (line, col)
    }

    fn label(&self, text: &str, offset: usize) -> String {
        let (line, col) = self.line_col(text, offset);
        format!("Ln {line}, Col {col}")
    }
}

/// One section per match — `$0` then each group, named groups labelled — each
/// anchored at its match's start, with a trailing summary when the list is cut
/// at `limit`.
fn match_sections(
    text: &str,
    matches: &[MatchData],
    names: &Names,
    limit: usize,
) -> Vec<Section> {
    if matches.is_empty() {
        return vec![Section::new(
            "Matches",
            vec![Row::new("", "No matches").status(RowStatus::Warn)],
        )];
    }
    let index = LineIndex::new(text);
    let mut sections = Vec::new();
    for (i, m) in matches.iter().take(limit).enumerate() {
        let mut rows = vec![
            Row::new("$0", &text[m.range.clone()]).note(index.label(text, m.range.start)),
        ];
        for (g, group) in m.groups.iter().enumerate() {
            let key = match names.get(g).and_then(|n| n.as_deref()) {
                Some(name) => format!("${} {name}", g + 1),
                None => format!("${}", g + 1),
            };
            rows.push(match group {
                Some(r) => Row::new(key, &text[r.clone()]).note(index.label(text, r.start)),
                None => Row::new(key, "—").note("no match"),
            });
        }
        sections.push(
            Section::new(
                format!("Match {} · {}", i + 1, index.label(text, m.range.start)),
                rows,
            )
            .anchor(m.range.start),
        );
    }
    if matches.len() > limit {
        sections.push(Section::new(
            "Truncated",
            vec![Row::new(
                "",
                format!("showing first {limit} of {} matches", matches.len()),
            )
            .status(RowStatus::Warn)],
        ));
    }
    sections
}

/// Highlight spans for the panel: a whole-match mark per match plus one per
/// participating, non-empty group. Zero-width ranges have no glyphs to tint.
fn build_marks(text: &str, matches: &[MatchData], names: &Names) -> MarkedText {
    let mut marks = Vec::new();
    'outer: for (i, m) in matches.iter().enumerate() {
        if !m.range.is_empty() {
            marks.push(Mark { range: m.range.clone(), match_index: i, group: None });
        }
        for (g, group) in m.groups.iter().enumerate() {
            let Some(r) = group else { continue };
            if r.is_empty() {
                continue;
            }
            marks.push(Mark {
                range: r.clone(),
                match_index: i,
                group: Some(GroupRef {
                    number: g + 1,
                    name: names.get(g).and_then(|n| n.clone()),
                }),
            });
            if marks.len() >= MARK_CAP {
                break 'outer;
            }
        }
        if marks.len() >= MARK_CAP {
            break;
        }
    }
    MarkedText { text: text.to_string(), marks, match_count: matches.len() }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(text: &str, kv: &[(&str, &str)]) -> Result<Output, ToolError> {
        let mut params = Params::new();
        for (k, v) in kv {
            params.set(*k, *v);
        }
        RegexTest.run(&Input::text(text), &params.with_defaults(&RegexTest.params()))
    }

    #[test]
    fn rust_matches_and_groups() {
        let out = run("deploy 2024-01-15 ok", &[("pattern", r"(?<year>\d{4})-(\d{2})-(\d{2})")])
            .unwrap();
        assert_eq!(out.body, "2024-01-15");
        let rows = &out.sections[0].rows;
        assert_eq!(out.sections[0].title, "Match 1 · Ln 1, Col 8");
        assert_eq!(out.sections[0].anchor, Some(7));
        assert_eq!(rows[0].note.as_deref(), Some("Ln 1, Col 8"));
        assert_eq!((rows[0].key.as_str(), rows[0].value.as_str()), ("$0", "2024-01-15"));
        assert_eq!((rows[1].key.as_str(), rows[1].value.as_str()), ("$1 year", "2024"));
        assert_eq!((rows[2].key.as_str(), rows[2].value.as_str()), ("$2", "01"));
        let marks = out.marks.unwrap();
        assert_eq!(marks.marks.len(), 4); // whole match + 3 groups
        assert_eq!(marks.marks[0].range, 7..17);
        assert_eq!(marks.marks[1].group.as_ref().unwrap().name.as_deref(), Some("year"));
    }

    #[test]
    fn multiple_matches_body_lines() {
        let out = run("a1 b22 c333", &[("pattern", r"\d+")]).unwrap();
        assert_eq!(out.body, "1\n22\n333");
        assert_eq!(out.sections.len(), 3);
    }

    #[test]
    fn no_matches_is_soft() {
        let out = run("hello", &[("pattern", r"\d+")]).unwrap();
        assert_eq!(out.body, "");
        assert_eq!(out.sections[0].rows[0].value, "No matches");
        assert!(out.marks.unwrap().marks.is_empty());
    }

    #[test]
    fn case_insensitive_flag() {
        let out = run("Foo foo FOO", &[("pattern", "foo"), ("i", "true")]).unwrap();
        assert_eq!(out.body, "Foo\nfoo\nFOO");
    }

    #[test]
    fn multiline_and_dotall_flags() {
        let out = run("a\nb", &[("pattern", "^b"), ("m", "true")]).unwrap();
        assert_eq!(out.body, "b");
        let out = run("a\nb", &[("pattern", "a.b"), ("s", "true")]).unwrap();
        assert_eq!(out.body, "a\nb");
    }

    #[test]
    fn pcre_backreference_and_lookahead() {
        let out = run("foo baa", &[("pattern", r"(\w)\1"), ("flavor", "pcre")]).unwrap();
        assert_eq!(out.body, "oo\naa");
        let out = run("foobar foobaz", &[("pattern", r"foo(?=bar)"), ("flavor", "pcre")]).unwrap();
        assert_eq!(out.body, "foo");
    }

    #[test]
    fn ecma_named_group_and_lookbehind() {
        let out =
            run("on 2024-01-15", &[("pattern", r"(?<y>\d{4})-\d{2}-\d{2}"), ("flavor", "ecma")])
                .unwrap();
        assert_eq!(out.sections[0].rows[1].key, "$1 y");
        assert_eq!(out.sections[0].rows[1].value, "2024");
        let out = run("$100 and 50", &[("pattern", r"(?<=\$)\d+"), ("flavor", "ecma")]).unwrap();
        assert_eq!(out.body, "100");
    }

    #[test]
    fn replace_numbered_and_named() {
        let out = run(
            "2024-01-15",
            &[
                ("pattern", r"(?<y>\d{4})-(\d{2})-(\d{2})"),
                ("mode", "replace"),
                ("replacement", "$3/$2/${y}"),
            ],
        )
        .unwrap();
        assert_eq!(out.body, "15/01/2024");
    }

    #[test]
    fn replace_dollar_escapes_and_missing_groups() {
        let out = run(
            "ab",
            &[("pattern", "a(x)?(b)"), ("mode", "replace"), ("replacement", "$$$1[$2]$9")],
        )
        .unwrap();
        // $$ → literal, $1 didn't participate → empty, $9 doesn't exist → empty.
        assert_eq!(out.body, "$[b]");
    }

    #[test]
    fn replace_two_digit_fallback() {
        let out = run("ab", &[("pattern", "(a)"), ("mode", "replace"), ("replacement", "$12")])
            .unwrap();
        // One group: $12 reads as $1 then a literal 2.
        assert_eq!(out.body, "a2b");
    }

    #[test]
    fn replace_marks_injected_spans() {
        let out =
            run("a 1 b 2", &[("pattern", r"(\d)"), ("mode", "replace"), ("replacement", "[$1]")])
                .unwrap();
        assert_eq!(out.body, "a [1] b [2]");
        let result = out.result.unwrap();
        assert_eq!(result.text, out.body);
        let spans: Vec<_> = result.marks.iter().map(|m| m.range.clone()).collect();
        assert_eq!(spans, vec![2..5, 8..11]);
    }

    #[test]
    fn empty_replacement_deletes_matches() {
        let out = run("a1b2", &[("pattern", r"\d"), ("mode", "replace")]).unwrap();
        assert_eq!(out.body, "ab");
    }

    #[test]
    fn invalid_pattern_errors_per_flavor() {
        for flavor in ["rust", "pcre", "ecma"] {
            assert!(matches!(
                run("x", &[("pattern", "(unclosed"), ("flavor", flavor)]),
                Err(ToolError::Invalid(_))
            ));
        }
    }

    #[test]
    fn rust_rejects_backreference() {
        assert!(run("oo", &[("pattern", r"(\w)\1")]).is_err());
    }

    #[test]
    fn empty_pattern_asks_for_one() {
        assert!(matches!(run("x", &[]), Err(ToolError::Invalid(_))));
    }

    #[test]
    fn unicode_offsets_stay_on_char_boundaries() {
        let out = run("héllo wörld", &[("pattern", r"[äöüé]")]).unwrap();
        let marks = out.marks.unwrap();
        for mark in &marks.marks {
            assert!(marks.text.is_char_boundary(mark.range.start));
            assert!(marks.text.is_char_boundary(mark.range.end));
        }
        assert_eq!(out.body, "é\nö");
    }

    #[test]
    fn positions_are_line_and_column() {
        // Lines are 1-based and reset the column; columns count characters,
        // so the multibyte é shifts bytes but not the reported column.
        let out = run("héllo\nsee 42", &[("pattern", r"\d+")]).unwrap();
        assert_eq!(out.sections[0].title, "Match 1 · Ln 2, Col 5");
        assert_eq!(out.sections[0].anchor, Some(11));
        let out = run("héllo", &[("pattern", "llo")]).unwrap();
        assert_eq!(out.sections[0].title, "Match 1 · Ln 1, Col 3");
    }

    #[test]
    fn sections_page_with_the_limit_param() {
        let text = "x ".repeat(150);
        // Default cap: 100 match sections plus the truncated summary.
        let out = run(&text, &[("pattern", "x")]).unwrap();
        assert_eq!(out.sections.len(), 101);
        assert_eq!(out.sections[100].title, "Truncated");
        assert_eq!(out.sections[100].rows[0].value, "showing first 100 of 150 matches");
        // A raised limit pages more in; past the total, the summary goes away.
        let out = run(&text, &[("pattern", "x"), ("limit", "150")]).unwrap();
        assert_eq!(out.sections.len(), 150);
        assert!(out.sections.iter().all(|s| s.anchor.is_some()));
    }

    #[test]
    fn ecma_group_name_scanner() {
        assert_eq!(ecma_group_names(r"(a)(?<x>b)(?:c)(?<=d)(?<!e)(?=f)\((g)[(](h)"), vec![
            None,
            Some("x".to_string()),
            None,
            None,
        ]);
    }
}
