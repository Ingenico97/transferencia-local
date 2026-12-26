//! Search inside the chat, ignoring case and accents (but not `ñ`).
//! `android/.../ChatSearch.kt` follows the same rules; both are tested with `testdata/busqueda.txt`.

use std::ops::Range;

/// One folded character per original character, so positions match.
fn fold_char(c: char) -> char {
    let lower = c.to_lowercase().next().unwrap_or(c);
    match lower {
        'á' | 'à' | 'ä' | 'â' | 'ã' | 'å' => 'a',
        'é' | 'è' | 'ë' | 'ê' => 'e',
        'í' | 'ì' | 'ï' | 'î' => 'i',
        'ó' | 'ò' | 'ö' | 'ô' | 'õ' => 'o',
        'ú' | 'ù' | 'ü' | 'û' => 'u',
        'ç' => 'c',
        other => other,
    }
}

pub fn fold(text: &str) -> Vec<char> {
    text.chars().map(fold_char).collect()
}

/// Byte ranges of `needle` (already folded) in `text`, without overlaps.
pub fn find(text: &str, needle: &[char]) -> Vec<Range<usize>> {
    if needle.is_empty() {
        return Vec::new();
    }
    let chars: Vec<(usize, char)> = text
        .char_indices()
        .map(|(i, c)| (i, fold_char(c)))
        .collect();
    let mut out = Vec::new();
    let mut at = 0;
    while at + needle.len() <= chars.len() {
        if chars[at..at + needle.len()]
            .iter()
            .zip(needle)
            .all(|((_, c), n)| c == n)
        {
            let end = chars
                .get(at + needle.len())
                .map_or(text.len(), |(i, _)| *i);
            out.push(chars[at].0..end);
            at += needle.len();
        } else {
            at += 1;
        }
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Filter {
    #[default]
    All,
    Links,
    Files,
}

/// The `occurrence`-th match inside a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hit {
    pub msg_id: [u8; 16],
    pub occurrence: usize,
}

#[derive(Default)]
pub struct SearchState {
    pub open: bool,
    pub query: String,
    pub filter: Filter,
    /// Folded query in use.
    pub needle: Vec<char>,
    /// From oldest to newest.
    pub hits: Vec<Hit>,
    pub current: Option<Hit>,
    /// Positions in the message list that pass the filter; `None` shows them all.
    pub visible: Option<Vec<usize>>,
    /// What the results above were computed for.
    pub stamp: Option<(String, Filter, u64)>,
    pub focus_input: bool,
}

impl SearchState {
    pub fn is_filtering(&self) -> bool {
        self.open && self.filter != Filter::All
    }

    /// Position counted from the newest match, as shown: "1 de 7" is the most recent.
    pub fn position(&self) -> Option<usize> {
        let current = self.current?;
        let index = self.hits.iter().position(|h| *h == current)?;
        Some(self.hits.len() - index)
    }

    /// New results: keeps the selected match if it still exists, or takes the most recent.
    /// Returns `true` if the selection changed.
    pub fn set_hits(&mut self, hits: Vec<Hit>) -> bool {
        self.hits = hits;
        let before = self.current;
        if !before.is_some_and(|c| self.hits.contains(&c)) {
            self.current = self.hits.last().copied();
        }
        self.current != before
    }

    /// Moves to an older (`-1`) or newer (`1`) match, wrapping around.
    pub fn step(&mut self, delta: isize) {
        if self.hits.is_empty() {
            return;
        }
        let len = self.hits.len() as isize;
        let index = self
            .current
            .and_then(|c| self.hits.iter().position(|h| *h == c))
            .map_or(len - 1, |i| (i as isize + delta).rem_euclid(len));
        self.current = Some(self.hits[index as usize]);
    }

    pub fn close(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_cases() {
        let data = include_str!("../../../testdata/busqueda.txt").replace("\r\n", "\n");
        for line in data.lines().filter(|l| !l.starts_with('#')) {
            let parts: Vec<&str> = line.split('|').collect();
            let found: Vec<String> = find(parts[1], &fold(parts[0]))
                .into_iter()
                .map(|r| parts[1][..r.start].chars().count().to_string())
                .collect();
            assert_eq!(found.join(","), parts[2], "{line}");
        }
    }

    #[test]
    fn navigation_starts_at_newest_and_wraps() {
        let hit = |n: u8| Hit {
            msg_id: [n; 16],
            occurrence: 0,
        };
        let mut s = SearchState::default();
        assert!(s.set_hits(vec![hit(1), hit(2), hit(3)]));
        assert_eq!((s.current, s.position()), (Some(hit(3)), Some(1)));
        s.step(-1);
        assert_eq!((s.current, s.position()), (Some(hit(2)), Some(2)));
        // Older history arrives: the selected match stays.
        assert!(!s.set_hits(vec![hit(0), hit(1), hit(2), hit(3)]));
        assert_eq!(s.current, Some(hit(2)));
        s.step(1);
        s.step(1);
        assert_eq!(s.current, Some(hit(0)));
        assert!(s.set_hits(vec![]));
        s.step(1);
        assert_eq!(s.position(), None);
    }
}
