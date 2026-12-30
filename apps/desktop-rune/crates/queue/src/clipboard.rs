//! Retain the records behind copied chips. Native clipboards do not all return custom types,
//! so include the same fragment in HTML, as the web client does.

use std::collections::HashMap;
use std::fmt::Write;

use rune::ClipboardContent;
use serde_json::{Value, json};
use t3_core::ThreadRef;

use crate::chips::{chips, decode};

const MIME: &str = "application/x-t3-context-fragment+json";
const ATTRIBUTE: &str = "data-t3-context-fragment=\"";
const LIMIT: usize = 16_000_000;

fn portable(record: &Value) -> bool {
    if record["version"] != 1 || !record["label"].is_string() {
        return false;
    }
    match record["kind"].as_str() {
        Some("thread") => record["environmentId"].is_string() && record["threadId"].is_string(),
        Some("terminal" | "review-comment") => record["text"].is_string(),
        Some("note") => record["payload"]["text"].is_string(),
        Some("response") => record["citation"]["text"].is_string(),
        Some("skill") => record["name"].is_string(),
        Some("mention") => record["path"].is_string(),
        Some("element") => record["pageUrl"].is_string(),
        Some("preview-annotation") => record["comment"].is_string(),
        _ => false,
    }
}

/// Only copy what the selection names. Attachment IDs belong to the source thread.
pub fn copy<'a>(
    thread: &ThreadRef,
    text: &str,
    records: impl IntoIterator<Item = &'a Value>,
) -> Option<ClipboardContent> {
    let ids: Vec<_> = chips(text).into_iter().filter_map(|chip| chip.context).collect();
    if ids.is_empty() {
        return None;
    }
    let records: Vec<_> = records
        .into_iter()
        .filter(|record| {
            portable(record)
                && record["contextId"].as_str().is_some_and(|id| ids.iter().any(|name| name == id))
        })
        .collect();
    if records.is_empty() || records.len() > 200 {
        return None;
    }
    let fragment = json!({
        "version": 1,
        "source": {"environmentId": thread.environment, "threadId": thread.thread},
        "records": records,
    });
    let bytes = serde_json::to_vec(&fragment).ok()?;
    if bytes.len() > LIMIT {
        return None;
    }
    let mut html = format!("<pre {ATTRIBUTE}");
    for byte in &bytes {
        if byte.is_ascii_alphanumeric() || b"-_.~".contains(byte) {
            html.push(*byte as char);
        } else {
            write!(html, "%{byte:02X}").ok()?;
        }
    }
    let escaped = text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    write!(html, "\">{escaped}</pre>").ok()?;
    Some(ClipboardContent::new(text).with_type(MIME, bytes).with_html(html))
}

fn fragment(content: &ClipboardContent) -> Option<Value> {
    let html;
    let bytes = if let Some(bytes) = content.custom_type(MIME) {
        bytes
    } else {
        let raw = content.html()?.split_once(ATTRIBUTE)?.1.split_once('"')?.0;
        if raw.len() > 3 * LIMIT {
            return None;
        }
        html = decode(raw, false);
        html.as_bytes()
    };
    if bytes.len() > LIMIT {
        return None;
    }
    let fragment: Value = serde_json::from_slice(bytes).ok()?;
    (fragment["version"] == 1).then_some(fragment)
}

/// Treat clipboard data as untrusted. The visible text determines what gets pasted, and a
/// fresh ID prevents another draft's chip from replacing one that is already here.
pub fn paste(content: &ClipboardContent) -> Option<(String, Vec<Value>)> {
    if !content.text().contains("t3-context://v1/") {
        return None;
    }
    let fragment = fragment(content)?;
    let records = fragment["records"].as_array()?;
    if records.len() > 200 {
        return None;
    }
    let mut text = content.text().to_owned();
    let mut imported = Vec::new();
    let mut ids = HashMap::new();
    for chip in chips(&text).into_iter().rev() {
        let Some(id) = chip.context else { continue };
        let Some(record) =
            records.iter().find(|record| record["contextId"] == id && portable(record))
        else {
            continue;
        };
        let kind = record["kind"].as_str()?;
        let suffix = format!("(t3-context://v1/{kind}/{id})");
        if !text[chip.range.clone()].ends_with(&suffix) {
            continue;
        }
        let end = chip.range.end - 1;
        let range = end - id.len()..end;
        let fresh = ids.entry(id).or_insert_with(|| {
            let mut record = record.clone();
            let fresh = t3_store::new_id();
            record["contextId"] = json!(fresh);
            if let Some(fields) = record.as_object_mut() {
                fields.remove("screenshotContextId");
            }
            imported.push(record);
            fresh
        });
        text.replace_range(range, fresh);
    }
    (!imported.is_empty()).then_some((text, imported))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mismatched_or_unreferenced_records_stay_out_of_the_paste() {
        let record = json!({
            "version": 1, "kind": "note", "label": "Note", "contextId": "a",
            "payload": {"text": "not shown"},
        });
        let fragment = json!({"version": 1, "records": [record]});
        for text in ["[Note](t3-context://v1/note/b)", "[Thread](t3-context://v1/thread/a)"] {
            let content =
                ClipboardContent::new(text).with_type(MIME, fragment.to_string().into_bytes());
            assert!(paste(&content).is_none());
        }
    }
}
