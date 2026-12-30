//! Text from a pull request or an issue, which its host reads in its own way.

/// The pull request or issue a text was written in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Page<'a> {
    /// The kind of host, as the server names it: `github`, `gitlab` and so on.
    pub provider: &'a str,
    pub url: &'a str,
    /// The server that reads it, which has the person's sign-in to the host.
    pub environment: &'a str,
    /// The checkout it is read through.
    pub folder: Option<&'a str>,
    /// `owner/name`, which can differ from the checkout.
    pub repository: Option<&'a str>,
    /// Whether a single line break starts a new line.
    pub breaks: bool,
}

impl<'a> Page<'a> {
    pub fn new(provider: &'a str, url: &'a str, environment: &'a str) -> Self {
        let breaks =
            matches!(provider, "github" | "forgejo" | "azure-devops" | "bitbucket-data-center");
        Self { provider, url, environment, folder: None, repository: None, breaks }
    }

    /// Where the repository is, read off an address below it.
    pub fn repository_url(&self) -> Option<&'a str> {
        let start = self.url.find("://")? + 3;
        let end = match self.provider {
            "gitlab" => self.url.find("/-/")?,
            _ => self.url[start..].match_indices('/').nth(2)?.0 + start,
        };
        self.url.get(..end).filter(|url| url.len() > start)
    }

    pub(crate) fn picture_prefix(&self) -> String {
        format!("page {} ", crate::view::hash(self))
    }

    /// Fetch the version in the review, through the same signed URLs as private uploads.
    pub fn image_at(
        &self,
        app: &t3_core::App,
        path: &str,
        sha: &str,
    ) -> Option<crate::ImagePreview> {
        let url = self.raw_image_url(path, sha)?;
        let key = format!("{}{url}", self.picture_prefix());
        crate::media::want(app, key.clone(), &url, None, None, Some(self));
        Some(app.get::<crate::State>().media.preview(&key))
    }

    fn raw_image_url(&self, path: &str, sha: &str) -> Option<String> {
        let repo = self.repository_url()?;
        if self.provider != "github"
            || !(repo.starts_with("https://github.com/")
                || repo.starts_with("https://www.github.com/"))
            || sha.len() != 40
            || !sha.bytes().all(|b| b.is_ascii_hexdigit())
            || path.split('/').any(|part| matches!(part, "" | "." | ".."))
        {
            return None;
        }
        Some(format!("{repo}/raw/{sha}/{}", crate::paths::percent_encode(path)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_images_are_pinned_to_a_commit_on_the_review_host() {
        let page = Page::new("github", "https://github.com/acme/shop/pull/1", "local");
        let sha = "b".repeat(40);
        assert_eq!(
            page.raw_image_url("new/#1 %.png", &sha),
            Some(format!("https://github.com/acme/shop/raw/{sha}/new/%231%20%25.png"))
        );
        let private = Page { folder: Some("/work"), repository: Some("acme/shop"), ..page };
        let url = private.raw_image_url("a.png", &sha).unwrap();
        let (resource, _) = crate::attached::asked(&private, &url).unwrap();
        assert_eq!(
            resource["url"],
            format!("https://raw.githubusercontent.com/acme/shop/{sha}/a.png")
        );
        assert_eq!(resource["repository"], "acme/shop");
        assert_eq!(resource["cwd"], "/work");
        assert_eq!(page.raw_image_url("a.png", "main"), None);
        assert_eq!(page.raw_image_url("../a.png", &sha), None);
        let other = Page::new("github", "https://github.com.example/acme/shop/pull/1", "local");
        assert_eq!(other.raw_image_url("a.png", &sha), None);
    }
}
