use serde_json::Value;
use ureq::http::Uri;

use crate::wire::{Id, Timestamp, names, records};

records! {
    /// Which model runs, on which configured provider.
    #[derive(Eq)]
    pub struct ModelSelection {
        pub instance_id: Id,
        pub model: Id,
        /// Traits such as reasoning effort. Null when the model runs with its defaults.
        #[serde(skip_serializing_if = "Value::is_null")]
        pub options: Value,
    }

    pub struct Project {
        pub id: Id,
        pub title: String,
        /// Someone renamed the project, so its title is not the folder's name.
        pub has_custom_title: Option<bool>,
        pub workspace_root: String,
        /// Absent until the server has looked at the folder's Git remotes.
        pub repository_identity: Option<RepositoryIdentity>,
        pub default_model_selection: Option<ModelSelection>,
        /// `local` or `worktree`.
        pub default_thread_env_mode: Option<Id>,
        pub auto_pull: Option<bool>,
        pub favicon_path: Option<String>,
        pub project_icon: Option<ProjectIcon>,
        pub scripts: Vec<ProjectScript>,
        pub tracked_folders: Vec<TrackedFolder>,
        pub pinned_at: Option<Timestamp>,
        pub archived_at: Option<Timestamp>,
        pub created_at: Timestamp,
        pub updated_at: Timestamp,
        /// Changes whenever anything above does. Unique across the store.
        #[serde(skip)]
        pub revision: u64,
    }

    pub struct RepositoryIdentity {
        /// Projects that share it are checkouts of one repository.
        pub canonical_key: Id,
        pub web_url: Option<String>,
        pub root_path: Option<String>,
        pub display_name: Option<String>,
        /// `github`, `gitlab` and so on.
        pub provider: Option<Id>,
        pub owner: Option<String>,
        pub name: Option<String>,
        /// The repository a fork came from.
        pub origin: Option<Value>,
        pub locator: Value,
    }

    /// `emoji` has `emoji`; `lucide` has `name` and `color`; `monogram` has `text` and `color`.
    pub struct ProjectIcon {
        pub kind: Id,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub emoji: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub name: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub text: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub color: Option<Id>,
    }

    pub struct ProjectScript {
        pub id: Id,
        pub name: String,
        pub command: String,
        pub icon: ScriptIcon,
        pub run_on_worktree_create: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub run_on_settle: Option<bool>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub stop_on_settle: Option<bool>,
        #[serde(rename = "async", skip_serializing_if = "Option::is_none")]
        pub in_background: Option<bool>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub preview_url: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub auto_open_preview: Option<bool>,
    }

    /// A folder the project works in besides its own.
    pub struct TrackedFolder {
        pub path: String,
        pub name: String,
        /// The server found this repository itself. Never sent back.
        #[serde(skip_serializing)]
        pub discovered: bool,
    }
}

impl Project {
    /// The address its repository is cloned from, the original's when this one is a fork's copy.
    pub fn remote_url(&self) -> Option<&str> {
        let identity = self.repository_identity.as_ref()?;
        let origin = identity.origin.as_ref().and_then(|it| it["remoteUrl"].as_str());
        origin.or_else(|| identity.locator["remoteUrl"].as_str()).filter(|url| !url.is_empty())
    }
}

names! {
    pub enum ScriptIcon {
        Play = "play", Test = "test", Lint = "lint", Configure = "configure", Build = "build",
        Debug = "debug",
    }
}

impl RepositoryIdentity {
    fn commit_route(&self) -> Option<&str> {
        match self.provider.as_deref()? {
            "github" | "forgejo" | "azure-devops" | "gitcafe" | "tanstack-source" => Some("commit"),
            "gitlab" => Some("-/commit"),
            "bitbucket" | "bitbucket-data-center" => Some("commits"),
            _ => None,
        }
    }

    fn web_root(&self) -> Option<String> {
        let url = match self.web_url.as_deref().filter(|url| !url.is_empty()) {
            Some(url) => url.parse::<Uri>().ok()?,
            None => {
                let (host, repository) = self.canonical_key.split_once('/')?;
                let path = match self.provider.as_deref()? {
                    "tanstack-source" => format!("@{}", repository.trim_start_matches('@')),
                    "bitbucket-data-center" => return None,
                    _ => repository.to_owned(),
                };
                format!("https://{host}/{path}").parse().ok()?
            }
        };
        let scheme = url.scheme_str()?;
        let host = url.authority()?.as_str().rsplit('@').next()?;
        let path = url.path().trim_end_matches('/');
        if !matches!(scheme, "http" | "https") || host.is_empty() || path.is_empty() {
            return None;
        }
        Some(format!("{scheme}://{host}{path}"))
    }

    pub fn commit_url(&self, sha: &str) -> Option<String> {
        if !full_sha(sha) {
            return None;
        }
        Some(format!("{}/{}/{}", self.web_root()?, self.commit_route()?, sha.to_ascii_lowercase()))
    }

    /// Only plain commit links for this checkout. Leave PR file and line anchors to the PR.
    pub fn commit_sha(&self, url: &str) -> Option<String> {
        let (scheme, rest) = url.split_once("://")?;
        if !matches!(scheme, "http" | "https") {
            return None;
        }
        let path = rest.split(['?', '#']).next()?.trim_end_matches('/');
        let (prefix, sha) = path.rsplit_once('/')?;
        if !full_sha(sha) {
            return None;
        }
        let root = self.web_root()?;
        let repo = root.split_once("://")?.1;
        if !prefix.get(..repo.len())?.eq_ignore_ascii_case(repo) {
            return None;
        }
        let route = prefix[repo.len()..].strip_prefix('/')?;
        if route != self.commit_route()? {
            let mut parts = route.split('/');
            let page = parts.next()?;
            let number = parts.next()?.parse::<u64>().ok()?;
            let tab = parts.next()?;
            if number == 0
                || parts.next().is_some()
                || url.contains('#')
                || !matches!(
                    (self.provider.as_deref()?, page, tab),
                    ("github", "pull", "commits" | "changes")
                        | ("forgejo", "pulls", "commits")
                        | ("bitbucket", "pull-requests", "commits")
                )
            {
                return None;
            }
        }
        Some(sha.to_ascii_lowercase())
    }
}

fn full_sha(sha: &str) -> bool {
    matches!(sha.len(), 40 | 64) && sha.bytes().all(|byte| byte.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commit_links_stay_in_the_repository_and_keep_pr_anchors() {
        let sha = "a".repeat(40);
        let mut repo = RepositoryIdentity {
            provider: Some("github".into()),
            canonical_key: "github.com/acme/shop".into(),
            ..Default::default()
        };
        let url = repo.commit_url(&sha).unwrap();
        assert_eq!(url, format!("https://github.com/acme/shop/commit/{sha}"));
        assert_eq!(repo.commit_sha(&url.replace("acme", "ACME")), Some(sha.clone()));
        assert_eq!(repo.commit_sha(&url.replace("shop", "shopper")), None);
        assert_eq!(repo.commit_sha(&url.replace("github.com", "other.dev")), None);
        assert_eq!(repo.commit_sha(&url[..url.len() - 1]), None);
        assert_eq!(repo.commit_sha(&url.replace("shop", "shoé")), None);
        assert_eq!(repo.commit_sha(&url.replace(&sha, &"z".repeat(40))), None);
        assert_eq!(repo.commit_sha(&url.replace(&sha, &"é".repeat(20))), None);
        let pr = url.replace("/commit/", "/pull/42/commits/");
        assert_eq!(repo.commit_sha(&pr), Some(sha.clone()));
        assert_eq!(repo.commit_sha(&format!("{pr}#diff-file")), None);
        repo.provider = Some("gitlab".into());
        repo.web_url = Some("http://user@git.test:99/group/sub/project/".into());
        let url = format!("http://git.test:99/group/sub/project/-/commit/{sha}");
        assert_eq!(repo.commit_url(&sha), Some(url.clone()));
        assert_eq!(repo.commit_sha(&url), Some(sha));
    }
}
