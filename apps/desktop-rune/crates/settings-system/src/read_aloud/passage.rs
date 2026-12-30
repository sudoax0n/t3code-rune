//! Where words selected on screen stand in a reply's markdown.

use pulldown_cmark::{Event, Options, Parser, TagEnd};

/// Words selected in one paragraph of a reply, as it shows them.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Passage {
    pub words: String,
    /// Where the words begin in the paragraph, and how long all of it is, in bytes.
    pub at: usize,
    pub len: usize,
}

impl Passage {
    /// Locate a selection in the source, giving priority to the paragraph where it
    /// appears at the same rendered offset. A formatted span can add source bytes.
    pub fn find(&self, markdown: &str) -> Option<usize> {
        let options = Options::ENABLE_TABLES
            | Options::ENABLE_STRIKETHROUGH
            | Options::ENABLE_TASKLISTS
            | Options::ENABLE_FOOTNOTES
            | Options::ENABLE_GFM;
        let words = self.words.trim_end();
        let mut similar = None;
        let mut shown = String::new();
        let mut spans = Vec::new();
        for (event, at) in Parser::new_ext(markdown, options).into_offset_iter() {
            match event {
                Event::Text(text) | Event::Code(text) => {
                    let offset = markdown[at.clone()].find(text.as_ref()).unwrap_or(0);
                    spans.push((shown.len(), at.start + offset, at.end));
                    shown.push_str(&text);
                }
                Event::SoftBreak => shown.push(' '),
                Event::HardBreak => shown.push('\n'),
                Event::Start(tag) if is_inline(&tag.to_end()) => {}
                Event::End(tag) if is_inline(&tag) => {}
                Event::Start(_) | Event::End(_) => {
                    let original = |offset: usize| {
                        let &(rendered, source, end) =
                            spans.iter().rev().find(|(at, ..)| *at <= offset)?;
                        Some(markdown.floor_char_boundary((source + offset - rendered).min(end)))
                    };
                    let same = shown.get(self.at..).is_some_and(|rest| rest.starts_with(words));
                    if same && shown.trim_end().len() == self.len {
                        return original(self.at);
                    }
                    if similar.is_none() {
                        similar = shown.find(words).and_then(original);
                    }
                    shown.clear();
                    spans.clear();
                }
                _ => {}
            }
        }
        similar
    }
}

fn is_inline(tag: &TagEnd) -> bool {
    matches!(
        tag,
        TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough | TagEnd::Link | TagEnd::Image
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const REPLY: &str = "The index is slow.\n\n- Load the **index** once.\n- Keep `index.rs`\n  as it is.\n\n| index | size |\n|---|---|\n| a | 2 |\n\n```\nload(index)\n```\n";

    /// The markdown from where `words` of the shown paragraph are found.
    fn found(paragraph: &str, words: &str) -> Option<&'static str> {
        let at = paragraph.find(words).unwrap();
        let passage = Passage { words: words.into(), at, len: paragraph.len() };
        passage.find(REPLY).map(|at| &REPLY[at..])
    }

    #[test]
    fn a_word_is_found_in_the_paragraph_it_was_selected_in() {
        assert!(found("The index is slow.", "index").unwrap().starts_with("index is slow"));
        assert!(found("Load the index once.", "index").unwrap().starts_with("index** once"));
        assert!(found("Keep index.rs as it is.", "index").unwrap().starts_with("index.rs"));
        assert!(found("index", "index").unwrap().starts_with("index | size"));
        assert!(found("load(index)", "index").unwrap().starts_with("index)"));
    }

    #[test]
    fn words_shown_another_way_fall_back_to_what_has_them() {
        // A file is shown by a chip, so the paragraph is longer here than on screen.
        assert!(found("Keep chip as it is.", "as it is").unwrap().starts_with("as it is"));
        assert_eq!(found("Something else", "else"), None);
    }
}
