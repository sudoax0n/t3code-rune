//! Places named by pull request links, following shared/pullRequestAnchor.ts.

use std::sync::LazyLock;

use md5::Md5;
use regex::Regex;
use rune_kit::diff::{FileDiff, LineRef, Side};
use sha1::Sha1;
use sha2::{Digest, Sha256};

use crate::{model::Position, patch};

#[derive(Debug, PartialEq)]
pub enum Anchor {
    Checks,
    Timeline,
    Artifacts,
    Comment(String),
    Code { commit: Option<String>, file: Option<FileAnchor> },
}

#[derive(Clone, Debug, PartialEq)]
pub struct FileAnchor {
    digest: String,
    lines: Option<(LineRef, LineRef)>,
    old_line: Option<u32>,
}

impl FileAnchor {
    pub(crate) fn lines(&self, file: &FileDiff, unified: bool) -> Option<(LineRef, LineRef)> {
        let (start, end) = self.lines?;
        // GitLab sends both counters even on a deletion.
        if let Some(n) = self.old_line {
            let old = LineRef::new(Side::Old, n);
            if matches!(patch::position(file, old), Some(Position::Deleted { .. })) {
                return Some((old, old));
            }
        }
        let shown = |at: LineRef| patch::place(file, at.side, at.line, unified).unwrap_or(at);
        Some((shown(start), shown(end)))
    }

    pub(crate) fn matches(&self, path: &str) -> bool {
        // GitHub once named files with MD5. GitLab also uses nine-digit SHA-1 prefixes.
        let matches = |bytes: &[u8]| {
            use std::fmt::Write;
            let mut hex = String::with_capacity(bytes.len() * 2);
            for byte in bytes {
                write!(hex, "{byte:02x}").unwrap();
            }
            hex.starts_with(&self.digest)
        };
        match self.digest.len() {
            64 => matches(&Sha256::digest(path)),
            32 => matches(&Md5::digest(path)),
            _ => matches(&Sha1::digest(path)),
        }
    }
}

/// All destinations in one pull request share its panel, cached data and drafts.
pub fn base(url: &str) -> &str {
    static BASE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^https?://[^/?#]+/[^?#]+?/(?:pulls?|pull-requests|merge_requests|pullrequest)/[0-9]+(?:[/?#]|$)").unwrap()
    });
    BASE.find(url).map_or(url, |m| m.as_str().trim_end_matches(['/', '?', '#']))
}

fn fragment(url: &str) -> String {
    let hash = url.split_once('#').map_or("", |(_, hash)| hash);
    percent_encoding::percent_decode_str(hash).decode_utf8_lossy().to_ascii_lowercase()
}

fn comment(hash: &str) -> Option<String> {
    static SHORT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(?:r|discussion-diff-)([0-9]+)(?:[lr][0-9]+(?:-[lr][0-9]+)?)?$").unwrap()
    });
    static FULL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(?:issuecomment-|pullrequestreview-|discussion_r|commitcomment-|event-|comment-|note_)[0-9]+$").unwrap()
    });
    if let Some(id) = SHORT.captures(hash) {
        return Some(format!("discussion_r{}", &id[1]));
    }
    FULL.is_match(hash).then(|| hash.to_owned())
}

pub fn matches_comment(url: &str, anchor: &str) -> bool {
    comment(&fragment(url)).as_deref() == Some(anchor)
}

fn line(side: &str, number: &str) -> Option<LineRef> {
    let n = number.parse().ok().filter(|n| *n > 0)?;
    Some(LineRef::new(if side == "l" { Side::Old } else { Side::New }, n))
}

fn diff(hash: &str) -> Option<FileAnchor> {
    static DIFF: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^diff-([a-f0-9]{64}|[a-f0-9]{40}|[a-f0-9]{32}|[a-f0-9]{9})(?:([lr])([0-9]+)(?:-([lr])([0-9]+))?)?$").unwrap()
    });
    let parts = DIFF.captures(hash)?;
    let lines = if parts.get(2).is_some() {
        let start = line(&parts[2], &parts[3])?;
        let end = if parts.get(4).is_some() { line(&parts[4], &parts[5])? } else { start };
        Some((start, end))
    } else {
        None
    };
    Some(FileAnchor { digest: parts[1].into(), lines, old_line: None })
}

fn gitlab(hash: &str) -> Option<FileAnchor> {
    static RAPID: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^line_([a-f0-9]{9})_(a?)([0-9]+)$").unwrap());
    static DIFF: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(?:diff-content-)?([a-f0-9]{40})(?:_([0-9]+)_([0-9]+))?$").unwrap()
    });
    if let Some(parts) = RAPID.captures(hash) {
        let at = line(if parts[2].is_empty() { "l" } else { "r" }, &parts[3])?;
        return Some(FileAnchor { digest: parts[1].into(), lines: Some((at, at)), old_line: None });
    }
    let parts = DIFF.captures(hash)?;
    let old = parts.get(2).and_then(|n| line("l", n.as_str()));
    let new = parts.get(3).and_then(|n| line("r", n.as_str()));
    Some(FileAnchor {
        digest: parts[1].into(),
        lines: new.or(old).map(|at| (at, at)),
        old_line: old.map(|at| at.line),
    })
}

pub fn parse(url: &str) -> Option<Anchor> {
    let root = base(url);
    let suffix = url.strip_prefix(root)?;
    if suffix.is_empty() {
        return None;
    }
    let path = suffix.split(['?', '#']).next()?.trim_matches('/').to_ascii_lowercase();
    let (tab, rest) = path.split_once('/').unwrap_or((&path, ""));
    let hash = fragment(url);
    if let Some(id) = comment(&hash) {
        return Some(Anchor::Comment(id));
    }
    let query = suffix.split('#').next()?.split_once('?').map_or("", |(_, query)| query);
    let param = |key| {
        url::form_urlencoded::parse(query.as_bytes())
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.to_ascii_lowercase())
    };
    let lab = root.contains("/-/merge_requests/");
    let file = diff(&hash).or_else(|| {
        if !lab {
            return None;
        }
        if hash.is_empty() && tab == "diffs" { gitlab(&param("file")?) } else { gitlab(&hash) }
    });
    let commit = match tab {
        "changes" | "commits" => Some(rest.to_ascii_lowercase()),
        "diffs" if lab => param("commit_id"),
        _ => None,
    }
    .filter(|id| matches!(id.len(), 40 | 64) && id.bytes().all(|b| b.is_ascii_hexdigit()));
    let azure = root.contains("/pullrequest/") && param("_a").as_deref() == Some("files");
    if file.is_some()
        || commit.is_some()
        || azure
        || matches!(tab, "files" | "changes" | "diff" | "diffs")
    {
        return Some(Anchor::Code { commit, file });
    }
    match tab {
        "commits" if rest.is_empty() => Some(Anchor::Timeline),
        "checks" | "pipelines" if rest.is_empty() => Some(Anchor::Checks),
        "artifacts" => Some(Anchor::Artifacts),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{self, Key};
    use rune::Tx;
    use rune_kit::diff::LineRange;
    use t3_core::App;

    const PR: &str = "https://github.com/a/b/pull/4";
    const MR: &str = "https://gitlab.com/a/b/-/merge_requests/7";
    const SHA: &str = "216381173f187cf4c2baf119193855699f4bc616";

    #[test]
    fn a_comment_takes_precedence_over_the_tab() {
        let url = format!("{PR}/files#discussion-diff-42L7-R9");
        assert_eq!(base(&url), PR);
        assert_eq!(parse(&url), Some(Anchor::Comment("discussion_r42".into())));
        assert!(matches_comment("https://github.com/a/b/pull/4#r42", "discussion_r42"));
        assert_eq!(parse(&format!("{MR}/diffs#note_13")), Some(Anchor::Comment("note_13".into())));
        assert_eq!(parse(&format!("{PR}/checks")), Some(Anchor::Checks));
        assert_eq!(parse(&format!("{MR}/pipelines")), Some(Anchor::Checks));
        assert_eq!(parse(&format!("{PR}/commits")), Some(Anchor::Timeline));
        assert_eq!(parse(&format!("{PR}/commits/invalid")), None);
        assert_eq!(
            parse(&format!("{PR}/files#diff-x")),
            Some(Anchor::Code { commit: None, file: None })
        );
        assert_eq!(parse(&format!("{PR}#other")), None);
        assert_eq!(parse(&format!("{PR}#%ff%é")), None);
        assert_eq!(parse(&format!("{PR}#diff-{SHA}R4294967296")), None);
        assert_eq!(parse(&format!("{PR}/commits/{}", "é".repeat(20))), None);
    }

    #[test]
    fn a_commit_and_file_can_arrive_together() {
        for url in [
            format!("{PR}/commits/{SHA}#diff-f98485da1849ae631ba5c04e5cec07ddR2"),
            format!("{MR}/diffs?commit_id={SHA}#{SHA}_0_2"),
            format!("{MR}/diffs?commit_id={SHA}#line_216381173_A2"),
        ] {
            let Some(Anchor::Code { commit, file: Some(file) }) = parse(&url) else {
                panic!("{url}")
            };
            assert_eq!(commit.as_deref(), Some(SHA));
            assert!(file.matches("src/app.ts"));
            assert!(!file.matches("app.ts"));
            assert_eq!(file.lines.unwrap().0, LineRef::new(Side::New, 2));
        }
    }

    #[test]
    fn a_file_link_waits_for_the_patch_then_selects_both_sides() {
        let mut app = App::default();
        let mut tx = Tx::default();
        crate::register(&mut app);
        let env = "local".into();
        let key = Key::new(&env, PR);
        let url = format!(
            "{PR}/files#diff-841254fe75488c1bd4cd7f68f00b4be0e48dcfbc4a16b45847b68295e0e3b27bL1-R2"
        );
        let Some(Anchor::Code { commit, file }) = parse(&url) else { panic!() };
        crate::follow(&mut app, &mut tx, &env, PR, commit, file);
        let patch = "diff --git a/src/app.ts b/src/app.ts\n--- a/src/app.ts\n+++ b/src/app.ts\n@@ -1 +1,2 @@\n-a\n+b\n+c\n";
        crate::feed(
            &mut app,
            &mut tx,
            &env,
            PR,
            "diff",
            serde_json::json!({"patch": patch, "truncated": false, "nextCursor": null}),
        );
        let code = &state::find(&app, &key).unwrap().code;
        assert_eq!(
            code.state.selection(),
            Some(LineRange {
                file: 0,
                start: LineRef::new(Side::Old, 1),
                end: LineRef::new(Side::New, 2)
            })
        );
        assert!(code.wanted.is_none());

        // The old counter identifies a deletion even though a new line has the same number.
        let Some(Anchor::Code { file: Some(file), .. }) = parse(&format!("{MR}/diffs#{SHA}_1_1"))
        else {
            panic!()
        };
        let old = LineRef::new(Side::Old, 1);
        assert_eq!(file.lines(&code.state.files()[0], true), Some((old, old)));
    }

    #[test]
    fn scrolling_while_waiting_for_a_file_cancels_the_reveal() {
        let mut app = App::default();
        let mut tx = Tx::default();
        crate::register(&mut app);
        let env = "local".into();
        let key = Key::new(&env, PR);
        let url = format!("{PR}/files#diff-{SHA}R1");
        let Some(Anchor::Code { commit, file }) = parse(&url) else { panic!() };
        crate::follow(&mut app, &mut tx, &env, PR, commit, file);
        let code = &state::find(&app, &key).unwrap().code;
        let Some(state::Wanted::Link { scrolled, .. }) = &code.wanted else { panic!() };
        scrolled.set(true);
        let patch = "diff --git a/src/app.ts b/src/app.ts\n--- a/src/app.ts\n+++ b/src/app.ts\n@@ -1 +1 @@\n-a\n+b\n";
        crate::feed(
            &mut app,
            &mut tx,
            &env,
            PR,
            "diff",
            serde_json::json!({"patch": patch, "truncated": false}),
        );
        let code = &state::find(&app, &key).unwrap().code;
        assert!(code.state.selection().is_none());
        assert!(code.wanted.is_none());
    }

    #[test]
    fn opening_a_commit_retains_the_unsent_comment_on_the_whole_diff() {
        let mut app = App::default();
        let mut tx = Tx::default();
        crate::register(&mut app);
        let env = "local".into();
        let key = Key::new(&env, PR);
        let patch = "diff --git a/app b/app\n--- a/app\n+++ b/app\n@@ -1 +1 @@\n-a\n+b\n";
        crate::feed(
            &mut app,
            &mut tx,
            &env,
            PR,
            "diff",
            serde_json::json!({"patch": patch, "truncated": false}),
        );
        let at = LineRef::new(Side::New, 1);
        let mut text = rune::TextEdit::default();
        text.insert("Keep this");
        state::find_mut(&mut app, &key).unwrap().notes.draft = Some(state::LineDraft {
            recording: t3_store::new_id(),
            place: crate::act::Place::Code,
            path: "app".into(),
            old_path: None,
            at,
            range: LineRange { file: 0, start: at, end: at },
            position: Position::Added { new_line: 1 },
            start: None,
            text,
        });
        crate::follow(&mut app, &mut tx, &env, PR, Some(SHA.to_owned()), None);
        crate::feed(
            &mut app,
            &mut tx,
            &env,
            PR,
            "pullRequests.activity",
            serde_json::json!({"commits":[{"oid":SHA}], "reviewThreads":[]}),
        );
        assert_eq!(state::find(&app, &key).unwrap().selected_commit().unwrap().oid, SHA);
        crate::follow(&mut app, &mut tx, &env, PR, None, None);
        let review = state::find(&app, &key).unwrap();
        assert_eq!(review.notes.draft.as_ref().unwrap().text.text, "Keep this");
    }
}
