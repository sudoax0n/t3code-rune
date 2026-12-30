//! The assistant quote links shared with the web client and expanded by the server.

use std::sync::Arc;

use percent_encoding::{NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use serde_json::Value;

use crate::ThreadRef;

// Worst-case percent encoding per UTF-16 unit, plus query keys and offsets.
const MAX_LINK: usize = 9 * (8000 * 2 + 4096 * 3 + 32 * 2) + 1024;
pub const START: &str = "[Assistant quote](t3-citation://v1/";

/// Add a quote to the target draft. A side chat can quote its parent.
pub struct Cite {
    pub target: ThreadRef,
    pub quote: Citation,
}

/// Reveal the source in the timeline.
pub struct Reveal(pub Citation);

#[derive(Clone, Debug, PartialEq)]
pub struct Citation {
    pub thread: ThreadRef,
    pub message: Arc<str>,
    pub text: String,
    pub start: usize,
    pub prefix: String,
    pub suffix: String,
    pub comment: String,
}

impl Citation {
    pub fn link(&self) -> String {
        let path = [&*self.thread.environment, &*self.thread.thread, &*self.message]
            .map(|s| utf8_percent_encode(s, NON_ALPHANUMERIC).to_string())
            .join("/");
        let mut query = form_urlencoded::Serializer::new(String::new());
        let end = self.start + self.text.encode_utf16().count();
        query
            .append_pair("text", &self.text)
            .append_pair("start", &self.start.to_string())
            .append_pair("end", &end.to_string())
            .append_pair("prefix", &self.prefix)
            .append_pair("suffix", &self.suffix);
        if !self.comment.is_empty() {
            query.append_pair("comment", &self.comment);
        }
        format!("{START}{path}?{})", query.finish())
    }

    pub fn parse(link: &str) -> Option<Self> {
        let (path, query) = link.strip_prefix(START)?.strip_suffix(')')?.split_once('?')?;
        if link.len() > MAX_LINK || query.contains('#') {
            return None;
        }
        let mut ids = path.split('/');
        let mut id = || {
            let value = percent_decode_str(ids.next()?).decode_utf8().ok()?;
            (!value.trim().is_empty() && value.encode_utf16().count() <= 4096)
                .then(|| Arc::from(&*value))
        };
        let thread = ThreadRef { environment: id()?, thread: id()? };
        let message = id()?;
        if ids.next().is_some() {
            return None;
        }
        let mut fields = Vec::new();
        for pair in form_urlencoded::parse(query.as_bytes()) {
            if fields.len() == 6 {
                return None;
            }
            fields.push(pair);
        }
        let get = |key: &str| {
            fields.iter().find(|(name, _)| name == key).map(|(_, value)| value.as_ref())
        };
        let start = get("start")?.parse::<usize>().ok()?;
        let end = get("end")?.parse::<usize>().ok()?;
        let text = get("text")?;
        let prefix = get("prefix")?;
        let suffix = get("suffix")?;
        let comment = get("comment");
        if fields.len() != 5 + usize::from(comment.is_some())
            || end <= start
            || end > 9_007_199_254_740_991
            || text.trim().is_empty()
            || text.encode_utf16().count() > 8000
            || prefix.encode_utf16().count() > 32
            || suffix.encode_utf16().count() > 32
            || comment.is_some_and(|s| s.encode_utf16().count() > 8000)
        {
            return None;
        }
        Some(Self {
            thread,
            message,
            text: text.into(),
            start,
            prefix: prefix.into(),
            suffix: suffix.into(),
            comment: comment.unwrap_or_default().into(),
        })
    }

    pub fn response(record: &Value) -> Option<Self> {
        let source = &record["citation"];
        Some(Self {
            thread: ThreadRef {
                environment: source["environmentId"].as_str()?.into(),
                thread: source["threadId"].as_str()?.into(),
            },
            message: source["messageId"].as_str()?.into(),
            text: source["text"].as_str()?.to_owned(),
            start: source["start"].as_u64()? as usize,
            prefix: source["prefix"].as_str()?.into(),
            suffix: source["suffix"].as_str()?.into(),
            comment: String::new(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_quote_is_one_markdown_link_even_with_nested_ids_and_a_multiline_comment() {
        let quote = Citation {
            thread: ThreadRef { environment: "a+b".into(), thread: "t/1".into() },
            message: "msg %/()".into(),
            text: "🌳 & +".into(),
            start: 12,
            prefix: "first ".into(),
            suffix: " next".into(),
            comment: "Why?)\n[a]".into(),
        };
        let link = quote.link();
        assert_eq!(link.matches(')').count(), 1);
        assert!(link.contains("&end=18&"));
        assert_eq!(Citation::parse(&link), Some(quote));
        assert!(Citation::parse(&link.replace("end=18", "end=1")).is_none());
        assert!(Citation::parse(&link.replace("end=18", "end=18&end=19")).is_none());
    }
}
