//! Pictures and videos people upload to a host. A private repository gives them only to someone
//! signed in, so they are fetched through the server.

use std::borrow::Cow;

use serde_json::{Value, json};
use t3_core::{App, EnvironmentId};
use ureq::http::Uri;

use crate::inline::{Read, read_link};
use crate::links;
use crate::page::Page;

/// A video in the text of a page.
pub struct Video<'a> {
    pub name: &'a str,
    /// Where anyone could find it.
    pub url: &'a str,
    /// The server that can sign an address for it, and what to ask with `assets.createUrl`.
    pub signed: Option<(EnvironmentId, Value)>,
}

/// Draws a video that can be played. Without one, a video is a link.
pub struct VideoPlayer(pub fn(&App, &Video<'_>) -> rune::El);

/// A picture or video with a line of its own.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attached {
    pub url: String,
    pub label: String,
    pub is_video: bool,
}

/// What a line shows when all it holds is the address of a picture or video.
pub enum Line {
    Picture,
    Other(Attached),
}

/// `written` as an address of its own. Hosts write uploads without their origin, and GitLab
/// without the repository.
pub fn placed<'t>(page: &Page<'_>, written: &'t str) -> Cow<'t, str> {
    let below =
        |base: &str, path: &str| Cow::Owned(format!("{}{path}", base.trim_end_matches('/')));
    let Some(start) = page.url.find("://").map(|at| at + 3) else { return written.into() };
    let origin = page.url[start..].find('/').map_or(page.url, |end| &page.url[..start + end]);
    if written.starts_with('/') && !written.starts_with("//") && !written.starts_with("/\\") {
        let of_project = page.provider == "gitlab"
            && written
                .strip_prefix("/uploads/")
                .is_some_and(|rest| is_secret(rest.split('/').next()));
        let base = page.repository_url().filter(|_| of_project);
        return below(base.unwrap_or(origin), written);
    }
    if page.provider != "github" || !written.starts_with("../") {
        return written.into();
    }
    let (mut path, _) = page.url.rsplit_once('/').unwrap_or((page.url, ""));
    let mut rest = written;
    while let Some(up) = rest.strip_prefix("../") {
        path = path.rsplit_once('/').map_or(path, |(parent, _)| parent);
        rest = up;
    }
    let path = if path.len() < origin.len() { origin } else { path };
    below(path, &format!("/{rest}"))
}

fn is_secret(part: Option<&str>) -> bool {
    part.is_some_and(|part| part.len() == 32 && part.bytes().all(|byte| byte.is_ascii_hexdigit()))
}

fn numeric(part: &str) -> bool {
    !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit())
}

fn github_upload(parts: &[&str]) -> bool {
    let id = match parts {
        ["user-attachments", "assets", id] => id,
        [owner, name, "assets", number, id]
            if !owner.is_empty() && !name.is_empty() && numeric(number) =>
        {
            id
        }
        _ => return false,
    };
    !id.is_empty()
        && id.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

/// The address the server fetches an upload from, when it is on a host that may want a sign-in.
/// Ported from `gitHubMediaUrl`, `gitLabMediaUrl` and `tanStackSourceMediaUrl`.
fn on_host(url: &str) -> Option<String> {
    let url = url.split('#').next()?;
    let rest = url.strip_prefix("https://")?;
    let (authority, path) = rest.split_once('/')?;
    let (path, _) = path.split_once('?').unwrap_or((path, ""));
    let host = authority.to_ascii_lowercase();
    let parts: Vec<&str> = path.split('/').collect();
    let named = |part: &str| !part.is_empty() && !matches!(part, "." | "..");
    let file = parts.last().is_some_and(|name| named(name));
    match host.as_str() {
        "raw.githubusercontent.com" | "media.githubusercontent.com" => Some(url.to_owned()),
        "github.com" | "www.github.com" => match parts.as_slice() {
            [_, _, "releases", "download", _, _] if file => {
                Some(format!("https://github.com/{path}"))
            }
            parts if github_upload(parts) => Some(format!("https://github.com/{path}")),
            [owner, name, "raw" | "blob", rest @ ..] if rest.len() > 1 && file => {
                Some(format!("https://raw.githubusercontent.com/{owner}/{name}/{}", rest.join("/")))
            }
            _ => None,
        },
        "source.tanstack.com" => match parts.as_slice() {
            [owner, name, "assets", ..] if parts.len() > 3 && file => {
                let owner = owner.trim_start_matches('@').trim_start_matches("%40");
                (named(owner) && named(name)).then(|| {
                    let suffix = &rest[authority.len() + 1 + parts[0].len()..];
                    format!("https://source.tanstack.com/{owner}{suffix}")
                })
            }
            _ => None,
        },
        _ => match parts.as_slice() {
            [.., "uploads", secret, _] if is_secret(Some(secret)) && file => {
                let project = &parts[..parts.len() - 3];
                let by_id = matches!(project, ["-", "project", id] if numeric(id));
                let by_path =
                    !project.is_empty() && project.iter().all(|part| named(part) && *part != "-");
                (by_id || by_path).then(|| format!("https://{authority}/{path}"))
            }
            _ => None,
        },
    }
}

/// What to ask the server for, and the address to fall back on when it cannot help.
pub fn asked(page: &Page<'_>, url: &str) -> Option<(Value, String)> {
    let (folder, address) = (page.folder?, on_host(url)?);
    // A matching upload path alone says nothing about who owns the host. Compare the
    // destination after rewriting blob links, including any non-default port.
    let repo = page.url.parse::<Uri>().ok()?;
    let media = address.parse::<Uri>().ok()?;
    let origin = repo.authority()?.as_str().to_ascii_lowercase();
    let target = media.authority()?.as_str().to_ascii_lowercase();
    if repo.scheme_str()? != "https" || origin.contains('@') || target.contains('@') {
        return None;
    }
    match page.provider {
        "github"
            if matches!(origin.as_str(), "github.com" | "www.github.com")
                && matches!(
                    target.as_str(),
                    "github.com" | "raw.githubusercontent.com" | "media.githubusercontent.com"
                ) => {}
        "gitlab" if origin == target => {}
        "tanstack-source" if origin == "source.tanstack.com" && origin == target => {}
        _ => return None,
    }
    let mut resource = json!({ "_tag": "github-media", "cwd": folder, "url": address });
    if let Some(repository) = page.repository {
        resource["repository"] = repository.into();
    }
    Some((resource, address))
}

/// Reads a line that is nothing but the address of a picture or video, on its own or in a link.
pub fn line(page: &Page<'_>, line: &str) -> Option<Line> {
    let line = line.trim();
    let as_image = line.starts_with("![");
    let link = if as_image { &line[1..] } else { line };
    let (label, written) = if link.starts_with('[') {
        match read_link(link) {
            Read::Link { label, href, end } if end == link.len() => (label, href),
            _ => return None,
        }
    } else if line.contains(char::is_whitespace) {
        return None;
    } else {
        ("", line.trim_start_matches('<').trim_end_matches('>').to_owned())
    };
    let url = placed(page, &written);
    links::web_host(&url)?;
    let path = url.split(['?', '#']).next()?.to_ascii_lowercase();
    let is_picture = [".png", ".jpg", ".jpeg", ".gif", ".webp", ".avif", ".heic", ".heif", ".svg"]
        .iter()
        .any(|ending| path.ends_with(ending));
    let is_video = links::is_video(&url) || path.ends_with(".ogv");
    // GitHub names an upload without saying what it is.
    let is_unnamed = path
        .strip_prefix("https://github.com/")
        .or_else(|| path.strip_prefix("https://www.github.com/"))
        .is_some_and(|path| github_upload(&path.split('/').collect::<Vec<_>>()));
    if as_image && !is_video {
        return None;
    }
    if is_picture {
        return Some(Line::Picture);
    }
    let attached = Attached { url: url.into_owned(), label: label.trim().to_owned(), is_video };
    (is_video || is_unnamed).then_some(Line::Other(attached))
}

#[cfg(test)]
mod tests {
    use super::*;

    const GITHUB: &str = "https://github.com/acme/web/pull/8";
    const GITLAB: &str = "https://git.acme.dev/team/apps/web/-/merge_requests/8";
    const SECRET: &str = "0123456789abcdef0123456789abcdef";

    #[test]
    fn uploads_are_asked_for_by_one_address() {
        let is = |url: &str, expected: Option<&str>| {
            assert_eq!(on_host(url).as_deref(), expected, "{url}");
        };
        let upload = "https://github.com/user-attachments/assets/6f-1a";
        is(&format!("{upload}?x=1#t=2"), Some(upload));
        is(
            "https://www.github.com/acme/web/assets/12/6f",
            Some("https://github.com/acme/web/assets/12/6f"),
        );
        is(
            "https://github.com/acme/web/blob/main/docs/a%20b.png?raw=true",
            Some("https://raw.githubusercontent.com/acme/web/main/docs/a%20b.png"),
        );
        is("https://github.com/acme/web/pull/8", None);
        is("https://github.com/acme/web/assets/docs/diagram.png", None);
        is(&format!("https://git.acme.dev/-/project/abc/uploads/{SECRET}/a.png"), None);
        is("http://github.com/user-attachments/assets/6f", None);
        // Signed already, so a sign-in does nothing for it.
        is("https://private-user-images.githubusercontent.com/1/2.png?jwt=x", None);
        let upload = format!("https://git.acme.dev/team/web/uploads/{SECRET}/a.png");
        is(&upload, Some(&upload));
        is(&format!("https://git.acme.dev/team/-/uploads/{SECRET}/a.png"), None);
        is("https://git.acme.dev/team/web/uploads/short/a.png", None);
        is(
            "https://source.tanstack.com/@acme/web/assets/demo/a.png?v=2",
            Some("https://source.tanstack.com/acme/web/assets/demo/a.png?v=2"),
        );
    }

    #[test]
    fn signing_is_bound_to_the_repository_host() {
        let page =
            |provider, url| Page { folder: Some("/work/web"), ..Page::new(provider, url, "e") };
        let github = page("github", GITHUB);
        let gitlab = page("gitlab", GITLAB);
        let upload = format!("https://git.acme.dev/team/web/uploads/{SECRET}/shot.png");
        assert!(asked(&gitlab, &upload).is_some());
        assert!(asked(&github, &upload).is_none());
        for host in [
            "other.dev",
            "git.acme.dev.evil.test",
            "git.acme.dev:444",
            "git.acme.dev@evil.test",
            "evil.test@git.acme.dev",
        ] {
            assert!(asked(&gitlab, &upload.replace("git.acme.dev", host)).is_none());
        }
        let blob = "https://github.com/acme/web/blob/main/shot.png";
        assert_eq!(
            asked(&github, blob).unwrap().1,
            "https://raw.githubusercontent.com/acme/web/main/shot.png"
        );
        assert!(asked(&gitlab, blob).is_none());
        assert!(asked(&page("github", "https://git.acme.dev/acme/web/pull/8"), blob).is_none());
        let asset = "https://source.tanstack.com/@source/web/assets/a.png";
        assert!(asked(&github, asset).is_none());
        let source = page("tanstack-source", "https://source.tanstack.com/@source/web/pull/1");
        assert_eq!(
            asked(&source, asset).unwrap().1,
            "https://source.tanstack.com/source/web/assets/a.png"
        );
    }

    #[test]
    fn addresses_start_where_their_host_starts_them() {
        let (github, gitlab) = (Page::new("github", GITHUB, "e"), Page::new("gitlab", GITLAB, "e"));
        let upload = format!("/uploads/{SECRET}/a.png");
        assert_eq!(placed(&gitlab, &upload), format!("https://git.acme.dev/team/apps/web{upload}"));
        assert_eq!(placed(&gitlab, "/help"), "https://git.acme.dev/help");
        assert_eq!(
            placed(&github, "../blob/main/a.png"),
            "https://github.com/acme/web/blob/main/a.png"
        );
        assert_eq!(placed(&github, "../../../../../x"), "https://github.com/x");
        for own in ["//cdn.dev/a.png", "https://a.dev/b", "docs/a.md", "#top"] {
            assert_eq!(placed(&github, own), own);
        }
    }

    #[test]
    fn a_line_of_its_own_is_media() {
        let page = Page::new("github", GITHUB, "e");
        let other = |text: &str| match line(&page, text) {
            Some(Line::Other(it)) => Some((it.label, it.is_video)),
            _ => None,
        };
        assert_eq!(
            other("https://github.com/user-attachments/assets/6f-1a"),
            Some(("".into(), false))
        );
        assert_eq!(other("[Before](https://a.dev/demo.MP4?x=1)"), Some(("Before".into(), true)));
        assert_eq!(other("![Demo](https://a.dev/demo.webm)"), Some(("Demo".into(), true)));
        for text in [
            "See https://a.dev/demo.mp4",
            "https://a.dev/report?file=demo.mp4",
            "demo.mp4",
            "[a](https://a.dev/a.mp4) [b](https://a.dev/b.mp4)",
        ] {
            assert_eq!(other(text), None, "{text}");
        }
        assert!(matches!(line(&page, "<https://a.dev/shot.png>"), Some(Line::Picture)));
        assert!(line(&page, "![Shot](https://a.dev/shot.png)").is_none());
    }
}
