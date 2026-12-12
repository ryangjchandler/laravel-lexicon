//! Marks the words a search matched in a document's text, by the same rules the search matched
//! them: the same words, typos by word length, a prefix for the last word, quoted phrases, and
//! field filters such as `tags:database` left out. The program highlights text it already has,
//! such as the rows a search loaded, so highlighting reads no storage and keeps no text in memory.

use std::ops::Range;

use crate::terms;
use crate::text::typos_allowed;

/// A word of a search's terms.
struct Word {
    letters: Vec<char>,
    /// Matches any word that starts with it, within its typos: the last word, unless quoted.
    prefix: bool,
    /// The quoted phrase it belongs to, whose words match only as spelled and in order.
    phrase: Option<usize>,
}

/// The words of one search's terms, ready to find in text.
///
/// ```
/// use lexicon_engine::Highlighter;
///
/// let highlighter = Highlighter::new("carbonnara gua tags:pasta", &["tags"]);
/// assert_eq!(
///     highlighter.highlight("Carbonara with guanciale", "<mark>", "</mark>"),
///     "<mark>Carbonara</mark> with <mark>guanciale</mark>"
/// );
/// ```
pub struct Highlighter {
    words: Vec<Word>,
    phrases: usize,
}

/// Each word of `text`, lowercased, with its byte range: runs of letters and digits, as the
/// index splits text.
fn split(text: &str) -> Vec<(Range<usize>, Vec<char>)> {
    let mut found = Vec::new();
    let mut start = None;
    for (at, character) in text.char_indices().chain([(text.len(), ' ')]) {
        match (character.is_alphanumeric(), start) {
            (true, None) => start = Some(at),
            (false, Some(from)) => {
                found.push((from..at, text[from..at].to_lowercase().chars().collect()));
                start = None;
            }
            _ => {}
        }
    }
    found
}

/// Whether `word` matches `query` within the typos `query`'s length allows, as a search's word
/// index does: the first letter must match, and a prefix matches if one of the word's starts does.
fn matches(query: &[char], word: &[char], prefix: bool) -> bool {
    let allowed = typos_allowed(query.len());
    if allowed == 0 {
        return if prefix {
            word.starts_with(query)
        } else {
            word == query
        };
    }
    if query.first() != word.first() {
        return false;
    }
    // Optimal string alignment distance, as the index's walk computes it...
    let width = query.len() + 1;
    let mut rows: Vec<u32> = (0..width as u32).collect();
    let mut best = rows[width - 1];
    for depth in 1..=word.len() {
        let above = (depth - 1) * width;
        rows.push(depth as u32);
        for j in 1..width {
            let mut distance = (rows[above + j] + 1)
                .min(rows[above + width + j - 1] + 1)
                .min(rows[above + j - 1] + u32::from(word[depth - 1] != query[j - 1]));
            if depth > 1
                && j > 1
                && word[depth - 1] == query[j - 2]
                && word[depth - 2] == query[j - 1]
            {
                distance = distance.min(rows[above - width + j - 2] + 1);
            }
            rows.push(distance);
        }
        best = best.min(rows[rows.len() - 1]);
    }
    let typos = if prefix { best } else { rows[rows.len() - 1] };
    typos <= allowed
}

/// Escape `text` for HTML.
fn escape(text: &str, out: &mut String) {
    for character in text.chars() {
        match character {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            other => out.push(other),
        }
    }
}

impl Highlighter {
    /// The words of `terms`, leaving out filters typed among them on any of `fields`, such as
    /// `tags:database`, as a search of an index with those fields does.
    #[must_use]
    pub fn new(terms: &str, fields: &[&str]) -> Self {
        let (terms, _) = terms::parse(terms, |name| fields.contains(&name));
        let mut words = Vec::new();
        let mut phrases = 0;
        for (part, piece) in terms.split('"').enumerate() {
            let quoted = part % 2 == 1;
            let start = words.len();
            words.extend(split(piece).into_iter().map(|(_, letters)| Word {
                letters,
                prefix: false,
                phrase: quoted.then_some(phrases),
            }));
            if quoted && words.len() > start {
                phrases += 1;
            }
        }
        if let Some(last) = words.last_mut() {
            last.prefix = last.phrase.is_none();
        }
        Self { words, phrases }
    }

    /// The byte ranges of `text` the search matched, in order: each matching word, and each
    /// quoted phrase's words where they follow each other.
    #[must_use]
    pub fn matches(&self, text: &str) -> Vec<Range<usize>> {
        let found = split(text);
        let mut marked = vec![false; found.len()];
        for word in self.words.iter().filter(|word| word.phrase.is_none()) {
            for (at, (_, letters)) in found.iter().enumerate() {
                marked[at] |= matches(&word.letters, letters, word.prefix);
            }
        }
        for phrase in 0..self.phrases {
            let words: Vec<&[char]> = self
                .words
                .iter()
                .filter(|word| word.phrase == Some(phrase))
                .map(|word| word.letters.as_slice())
                .collect();
            for start in 0..found.len().saturating_sub(words.len() - 1) {
                let run = &found[start..start + words.len()];
                if run
                    .iter()
                    .zip(&words)
                    .all(|((_, letters), word)| letters == word)
                {
                    marked[start..start + words.len()].fill(true);
                }
            }
        }
        found
            .into_iter()
            .zip(marked)
            .filter_map(|((range, _), marked)| marked.then_some(range))
            .collect()
    }

    /// `text` escaped for HTML, with each match between `pre` and `post`, such as `<mark>` and
    /// `</mark>`.
    #[must_use]
    pub fn highlight(&self, text: &str, pre: &str, post: &str) -> String {
        self.mark(text, 0..text.len(), &self.matches(text), pre, post)
    }

    /// The `words` words of `text` around the most distinct matches, as [`highlight`] marks them,
    /// with `…` where text was cut. Text without a match gives its first `words` words.
    ///
    /// [`highlight`]: Self::highlight
    #[must_use]
    pub fn snippet(&self, text: &str, words: usize, pre: &str, post: &str) -> String {
        let found = split(text);
        let matched = self.matches(text);
        if found.len() <= words.max(1) {
            return self.mark(text, 0..text.len(), &matched, pre, post);
        }
        let words = words.max(1);
        let is_match = |range: &Range<usize>| {
            matched
                .binary_search_by_key(&range.start, |m| m.start)
                .is_ok()
        };
        // The window with the most distinct matched words, the earliest of equals...
        let mut best = (0, 0);
        for start in 0..=found.len() - words {
            let mut seen: Vec<&[char]> = Vec::new();
            for (range, letters) in &found[start..start + words] {
                if is_match(range) && !seen.contains(&letters.as_slice()) {
                    seen.push(letters);
                }
            }
            if seen.len() > best.1 {
                best = (start, seen.len());
            }
        }
        let first = best.0;
        let last = first + words - 1;
        let from = if first == 0 { 0 } else { found[first].0.start };
        let to = if last == found.len() - 1 {
            text.len()
        } else {
            found[last].0.end
        };
        let mut out = String::new();
        if from > 0 {
            out.push('…');
        }
        out.push_str(&self.mark(text, from..to, &matched, pre, post));
        if to < text.len() {
            out.push('…');
        }
        out
    }

    fn mark(
        &self,
        text: &str,
        within: Range<usize>,
        matched: &[Range<usize>],
        pre: &str,
        post: &str,
    ) -> String {
        let mut out = String::with_capacity(within.len() + 16);
        let mut at = within.start;
        for range in matched
            .iter()
            .filter(|range| range.start >= within.start && range.end <= within.end)
        {
            escape(&text[at..range.start], &mut out);
            out.push_str(pre);
            escape(&text[range.clone()], &mut out);
            out.push_str(post);
            at = range.end;
        }
        escape(&text[at..within.end], &mut out);
        out
    }
}
