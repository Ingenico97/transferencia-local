//! Minimal Markdown, for display only: the stored, sent and copied text is always the original.
//!
//! `android/.../Markdown.kt` implements the same rules; both are tested against
//! `testdata/markdown.txt`. Labelled links stay as plain text so a label can never hide where a
//! link goes.

use std::ops::Range;

use crate::links::{extract_segments, TextSegment};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BlockKind {
    Heading(u8),
    Paragraph,
    Bullet { indent: u8 },
    Numbered { indent: u8, label: String },
    Quote,
    Code,
    Gap,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Style {
    pub bold: bool,
    pub italic: bool,
    pub code: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Span {
    /// Byte range inside [`Block::text`].
    pub range: Range<usize>,
    pub style: Style,
    /// Validated `http`/`https` address.
    pub link: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Block {
    pub kind: BlockKind,
    /// Visible text, without the formatting marks.
    pub text: String,
    pub spans: Vec<Span>,
}

impl Block {
    fn empty(kind: BlockKind) -> Self {
        Self {
            kind,
            text: String::new(),
            spans: Vec::new(),
        }
    }

    fn inline(kind: BlockKind, source: &str) -> Self {
        let mut block = Self::empty(kind);
        push_code(&mut block, source);
        block
    }

    fn push(&mut self, text: &str, style: Style, link: Option<String>) {
        if text.is_empty() {
            return;
        }
        let start = self.text.len();
        self.text.push_str(text);
        let end = self.text.len();
        if let Some(last) = self.spans.last_mut() {
            if link.is_none() && last.link.is_none() && last.style == style {
                last.range.end = end;
                return;
            }
        }
        self.spans.push(Span {
            range: start..end,
            style,
            link,
        });
    }

    pub fn has_links(&self) -> bool {
        self.spans.iter().any(|s| s.link.is_some())
    }
}

pub fn parse(source: &str) -> Vec<Block> {
    let mut blocks = Vec::new();
    let mut code: Option<Vec<&str>> = None;

    for raw in source.split('\n') {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        if let Some(lines) = code.as_mut() {
            if line.trim() == "```" {
                blocks.push(code_block(lines));
                code = None;
            } else {
                lines.push(line);
            }
            continue;
        }
        if let Some(info) = line.trim_start().strip_prefix("```") {
            if !info.contains('`') {
                code = Some(Vec::new());
                continue;
            }
        }
        blocks.push(parse_line(line));
    }
    if let Some(lines) = code {
        blocks.push(code_block(&lines));
    }
    blocks
}

fn code_block(lines: &[&str]) -> Block {
    let mut block = Block::empty(BlockKind::Code);
    block.push(
        &lines.join("\n"),
        Style {
            code: true,
            ..Style::default()
        },
        None,
    );
    block
}

fn parse_line(line: &str) -> Block {
    if line.trim().is_empty() {
        return Block::empty(BlockKind::Gap);
    }

    let hashes = line.bytes().take_while(|b| *b == b'#').count();
    if (1..=6).contains(&hashes) && line[hashes..].starts_with(' ') {
        return Block::inline(BlockKind::Heading(hashes as u8), line[hashes..].trim());
    }
    if let Some(rest) = line.strip_prefix("> ") {
        return Block::inline(BlockKind::Quote, rest);
    }

    let content = line.trim_start_matches(' ');
    let indent = ((line.len() - content.len()) / 2).min(4) as u8;
    if let Some(rest) = content
        .strip_prefix("- ")
        .or_else(|| content.strip_prefix("* "))
    {
        return Block::inline(BlockKind::Bullet { indent }, rest);
    }
    let digits = content.bytes().take_while(u8::is_ascii_digit).count();
    if (1..=3).contains(&digits) {
        let after = &content[digits..];
        if let Some(rest) = after.strip_prefix(". ").or_else(|| after.strip_prefix(") ")) {
            let label = format!("{}.", &content[..digits]);
            return Block::inline(BlockKind::Numbered { indent, label }, rest);
        }
    }
    Block::inline(BlockKind::Paragraph, line)
}

fn push_code(block: &mut Block, source: &str) {
    let mut rest = source;
    while let Some(open) = rest.find('`') {
        let after = &rest[open + 1..];
        match after.find('`') {
            Some(len) if len > 0 => {
                push_bold(block, &rest[..open]);
                block.push(
                    &after[..len],
                    Style {
                        code: true,
                        ..Style::default()
                    },
                    None,
                );
                rest = &after[len + 1..];
            }
            _ => break,
        }
    }
    push_bold(block, rest);
}

fn char_before(text: &str, at: usize) -> Option<char> {
    text[..at].chars().next_back()
}

fn char_at(text: &str, at: usize) -> Option<char> {
    text[at..].chars().next()
}

fn is_word(c: Option<char>) -> bool {
    c.is_some_and(char::is_alphanumeric)
}

/// Byte range of the text between `mark` pairs, looking for the opening one from `from`.
/// `mark` counts only at the edge of words, so `5*3*2` or `snake_case` stay untouched.
fn find_emphasis(text: &str, mark: &str, from: usize) -> Option<(usize, Range<usize>)> {
    let symbol = mark.chars().next()?;
    let mut search = from;
    while let Some(found) = text[search..].find(mark) {
        let open = search + found;
        let inner = open + mark.len();
        search = inner;
        let before = char_before(text, open);
        let next = char_at(text, inner);
        let opens = !is_word(before)
            && before != Some(symbol)
            && next.is_some_and(|c| !c.is_whitespace())
            && (mark.len() == 2 || next != Some(symbol));
        if !opens {
            continue;
        }
        let mut close_from = inner;
        while let Some(found) = text[close_from..].find(mark) {
            let mut close = close_from + found;
            // `***both***`: the outer pair is the last one.
            while mark.len() == 2 && text[close + 1..].starts_with(mark) {
                close += 1;
            }
            let last = char_before(text, close);
            let after = char_at(text, close + mark.len());
            if close > inner
                && last.is_some_and(|c| !c.is_whitespace())
                && (mark.len() == 2 || last != Some(symbol))
                && !is_word(after)
                && after != Some(symbol)
            {
                return Some((open, inner..close));
            }
            close_from = close + mark.len();
        }
        // What cannot close this one cannot close a later one either. Trying them all would take
        // seconds with a long text full of marks.
        return None;
    }
    None
}

fn push_bold(block: &mut Block, source: &str) {
    let mut from = 0;
    while let Some((open, inner)) = find_emphasis(source, "**", from) {
        push_links(block, &source[from..open], Style::default());
        push_links(
            block,
            &source[inner.clone()],
            Style {
                bold: true,
                ..Style::default()
            },
        );
        from = inner.end + 2;
    }
    push_links(block, &source[from..], Style::default());
}

fn push_links(block: &mut Block, source: &str, style: Style) {
    if source.is_empty() {
        return;
    }
    for segment in split_links(source) {
        match segment {
            TextSegment::Plain(text) => push_italic(block, text, style),
            TextSegment::Link { display, href } => block.push(display, style, Some(href)),
        }
    }
}

/// `extract_segments` only sees links at the start of a word. In `[label](https://…)` the
/// address must be clickable too, and visible.
fn split_links(source: &str) -> Vec<TextSegment<'_>> {
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(found) = source[from..].find("](http") {
        let cut = from + found + 1;
        out.extend(extract_segments(&source[from..cut]));
        from = cut;
    }
    out.extend(extract_segments(&source[from..]));
    out
}

fn push_italic(block: &mut Block, source: &str, style: Style) {
    let mut from = 0;
    let mut star = find_emphasis(source, "*", from);
    let mut low = find_emphasis(source, "_", from);
    loop {
        // Only looked for again once passed.
        if star.as_ref().is_some_and(|(open, _)| *open < from) {
            star = find_emphasis(source, "*", from);
        }
        if low.as_ref().is_some_and(|(open, _)| *open < from) {
            low = find_emphasis(source, "_", from);
        }
        let next = match (star.clone(), low.clone()) {
            (Some(a), Some(b)) => Some(if a.0 <= b.0 { a } else { b }),
            (a, b) => a.or(b),
        };
        let Some((open, inner)) = next else { break };
        block.push(&source[from..open], style, None);
        block.push(
            &source[inner.clone()],
            Style {
                italic: true,
                ..style
            },
            None,
        );
        from = inner.end + 1;
    }
    block.push(&source[from..], style, None);
}

/// First blocks of a long message, or `None` if it is short enough to show whole.
pub fn preview(blocks: &[Block]) -> Option<Vec<Block>> {
    const MAX_LINES: usize = 14;
    const MAX_CHARS: usize = 900;

    let cost = |b: &Block| b.text.split('\n').count().max(b.text.chars().count() / 70);
    let lines: usize = blocks.iter().map(cost).sum();
    let chars: usize = blocks.iter().map(|b| b.text.chars().count()).sum();
    // A little slack: hiding two lines behind a button would be silly.
    if lines <= MAX_LINES + 4 && chars <= MAX_CHARS + 300 {
        return None;
    }

    let mut out = Vec::new();
    let (mut lines_left, mut chars_left) = (MAX_LINES, MAX_CHARS);
    for block in blocks {
        let count = block.text.chars().count();
        if cost(block) <= lines_left && count <= chars_left {
            lines_left -= cost(block);
            chars_left -= count;
            out.push(block.clone());
            if lines_left == 0 {
                break;
            }
            continue;
        }
        let max_chars = chars_left.min(lines_left * 70);
        let by_lines: usize = block
            .text
            .split_inclusive('\n')
            .take(lines_left)
            .map(|l| l.chars().count())
            .sum();
        out.push(truncate(block, max_chars.min(by_lines)));
        break;
    }
    Some(out)
}

fn truncate(block: &Block, max_chars: usize) -> Block {
    let end = block
        .text
        .char_indices()
        .nth(max_chars)
        .map_or(block.text.len(), |(i, _)| i);
    let mut cut = Block::empty(block.kind.clone());
    for span in &block.spans {
        // A half address would look like a different link, so it goes out whole.
        if span.range.start >= end || (span.link.is_some() && span.range.end > end) {
            break;
        }
        let range = span.range.start..span.range.end.min(end);
        cut.push(&block.text[range], span.style, span.link.clone());
    }
    cut.push("…", Style::default(), None);
    cut
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dump(blocks: &[Block]) -> String {
        let mut out = Vec::new();
        for b in blocks {
            let prefix = match &b.kind {
                BlockKind::Heading(n) => format!("h{n} "),
                BlockKind::Paragraph => "p ".into(),
                BlockKind::Bullet { indent } => format!("b{indent} "),
                BlockKind::Numbered { indent, label } => format!("n{indent} {label} "),
                BlockKind::Quote => "q ".into(),
                BlockKind::Code => {
                    out.push(format!("c {}", b.text.replace('\n', "⏎")));
                    continue;
                }
                BlockKind::Gap => {
                    out.push("gap".into());
                    continue;
                }
            };
            let mut line = prefix;
            for s in &b.spans {
                let mut tag = String::new();
                for (on, c) in [
                    (s.style.bold, 'b'),
                    (s.style.italic, 'i'),
                    (s.style.code, 'c'),
                    (s.link.is_some(), 'l'),
                ] {
                    if on {
                        tag.push(c);
                    }
                }
                let text = &b.text[s.range.clone()];
                if tag.is_empty() {
                    line.push_str(text);
                } else {
                    line.push_str(&format!("⟦{tag}:{text}⟧"));
                }
            }
            out.push(line);
        }
        out.join("\n")
    }

    #[test]
    fn shared_cases() {
        let data = include_str!("../../../testdata/markdown.txt").replace("\r\n", "\n");
        let mut count = 0;
        for case in data.split("\n=== ").skip(1) {
            let (name, body) = case.split_once('\n').expect("name");
            let (input, expected) = body.split_once("\n---\n").expect("separator");
            assert_eq!(dump(&parse(input)), expected.trim_end(), "caso: {name}");
            count += 1;
        }
        assert!(count >= 14);
    }

    #[test]
    fn odd_input_never_panics() {
        for text in ["", "`", "``", "***", "****", "**a*b**c*", "_é_", "```", "* ", "1. ", "ñ**ñ**", "](http"] {
            let blocks = parse(text);
            assert!(!blocks.is_empty());
            for b in &blocks {
                for s in &b.spans {
                    let _ = &b.text[s.range.clone()];
                }
            }
        }
    }

    #[test]
    fn preview_only_cuts_long_messages() {
        assert!(preview(&parse("corto")).is_none());
        let long = "línea\n".repeat(60);
        let cut = preview(&parse(&long)).expect("long");
        assert!(cut.len() <= 15);
        let wide = "palabra ".repeat(400);
        let cut = preview(&parse(&wide)).expect("wide");
        assert!(cut[0].text.ends_with('…') && cut[0].text.chars().count() <= 901);
    }

    #[test]
    fn a_long_text_full_of_marks_does_not_freeze_the_app() {
        let start = std::time::Instant::now();
        for part in ["*a ", "**a ", "_a ", "*a* ", "***a ", "*a_ ", "`a ", ")"] {
            assert!(!parse(&part.repeat(65_536 / part.len())).is_empty());
        }
        assert!(start.elapsed() < std::time::Duration::from_secs(10), "{:?}", start.elapsed());
    }
}
