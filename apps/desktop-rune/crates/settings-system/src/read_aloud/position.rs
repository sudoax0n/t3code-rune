//! Estimate word boundaries within a clip from its duration. Neither the system WAVs nor
//! the server's speech streams contain word timestamps.
use super::spoken;
use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Position {
    pub paragraph: Range<usize>,
    pub word: Range<usize>,
}

pub(super) struct Piece {
    pub text: String,
    // End of the word in the clip's text, then its position in the original Markdown.
    pub words: Vec<(usize, Position)>,
}

pub(super) fn plan(
    markdown: &str,
    skip_code: bool,
    from: usize,
) -> (Vec<Piece>, Vec<Range<usize>>) {
    let mut blocks = spoken::blocks(markdown, skip_code);
    let mut targets = Vec::new();
    let mut positions = Vec::new();
    let mut spoken = String::new();
    for block in &mut blocks {
        let mut cursor = block.source.start;
        let mut missing = std::collections::HashSet::new();
        let mut start = (from <= block.source.start).then_some(0);
        for (at, word) in block.text.unicode_word_indices() {
            // Never scan the paragraph again for an absent word such as "Command" for ⌘.
            // The cursor only advances, so a miss stays a miss.
            let range = if missing.contains(word) {
                cursor..cursor
            } else if let Some(offset) = markdown[cursor..block.source.end].find(word) {
                let begin = cursor + offset;
                cursor = begin + word.len();
                targets.push(begin..cursor);
                begin..cursor
            } else {
                missing.insert(word);
                cursor..cursor
            };
            if range.end > from || start.is_some() {
                let first = *start.get_or_insert(at);
                let offset = spoken.len() + at - first;
                let position = Position { paragraph: block.source.clone(), word: range };
                positions.push((offset..offset + word.len(), position));
            }
        }
        block.text.drain(..start.unwrap_or(block.text.len()));
        if !block.text.is_empty() {
            spoken.push_str(&block.text);
            spoken.push('\n');
        }
    }
    blocks.retain(|block| !block.text.is_empty());
    // A long unbroken token can span two clips. Map by offset so it cannot
    // shift every following word by one.
    let mut remaining = spoken.as_str();
    let pieces = spoken::pieces(&blocks, 400, 1500)
        .into_iter()
        .map(|text| {
            remaining = remaining.trim_start();
            let start = spoken.len() - remaining.len();
            let end = start + text.len();
            remaining = &remaining[text.len()..];
            let first = positions.partition_point(|(range, _)| range.end <= start);
            let words = positions[first..]
                .iter()
                .take_while(|(range, _)| range.start < end)
                .map(|(range, position)| (range.end.min(end) - start, position.clone()))
                .collect();
            Piece { text, words }
        })
        .collect();
    (pieces, targets)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_and_long_multibyte_replies_keep_valid_clip_boundaries() {
        assert!(plan("  \n", true, 0).0.is_empty());
        let text = "界 ".repeat(20_000);
        let (pieces, targets) = plan(&text, true, 0);
        assert_eq!(targets.len(), 20_000);
        assert!(pieces.iter().all(|piece| !piece.text.is_empty() && piece.text.len() <= 1500));
        assert_eq!(&text[pieces.last().unwrap().words.last().unwrap().1.word.clone()], "界");
    }

    #[test]
    fn long_tokens_do_not_shift_the_next_clip() {
        let markdown = format!("{} then more.", "a".repeat(420));
        let (pieces, _) = plan(&markdown, true, 0);
        assert_eq!(pieces.len(), 2);
        assert_eq!(&markdown[pieces[1].words[1].1.word.clone()], "then");
    }

    #[test]
    fn reading_from_a_repeated_word_keeps_source_offsets_and_skips_code() {
        let markdown = "First **one** then one.\n\n```rs\nignored\n```\n\nCafé today.";
        let start = markdown.find("one.").unwrap();
        let (pieces, targets) = plan(markdown, true, start);
        assert_eq!(&markdown[targets[0].clone()], "First");
        assert_eq!(pieces[0].text, "one.\nCafé today.");
        let words = &pieces[0].words;
        assert_eq!(words[0].1.word, start..start + 3);
        assert_eq!(&markdown[words[1].1.word.clone()], "Café");
        assert_eq!(&markdown[words[1].1.paragraph.clone()], "Café today.");
    }
}
