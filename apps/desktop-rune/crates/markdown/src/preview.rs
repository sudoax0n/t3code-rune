//! A Markdown link can wrap across lines. Rune supplies the rectangle under the pointer.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use rune::{Tx, col, row, text};
use rune_kit::{Placement, popover};
use serde_json::Value;
use t3_core::{App, EnvironmentId, ThreadRef};
use t3_prefs::{now_ms, parse_time, t, tr};
use t3_store::Store;
use t3_ui::{Icon, font, icon};

use crate::links::{self, Change, Target};

/// The panels own the rules for choosing a project on this machine.
pub struct PullRequestInput(pub fn(&App, &EnvironmentId, &str) -> Option<Value>);
pub struct IssueInput(pub fn(&App, &EnvironmentId, &str) -> Option<Value>);

#[derive(Clone, PartialEq, Eq, Hash)]
enum Link {
    Thread(ThreadRef),
    Web(EnvironmentId, String),
}

#[derive(Default)]
pub(crate) struct Hover {
    generation: u64,
    shown: Option<(Link, [f32; 4])>,
}

#[derive(Default)]
pub(crate) struct Cache(HashMap<Link, (Instant, Option<Card>)>);

impl Cache {
    pub fn forget(&mut self, environment: &EnvironmentId) {
        self.0.retain(|link, _| !matches!(link, Link::Web(id, _) if id == environment));
    }

    fn finish(&mut self, link: &Link, started: Instant, card: Option<Card>) {
        // A reconnect or a newer read may have replaced this request.
        if let Some(entry) = self.0.get_mut(link)
            && entry.0 == started
        {
            *entry = (Instant::now(), card);
        }
    }
}

struct Card {
    scope: String,
    title: String,
    state: String,
    issue: bool,
    author: String,
    created: Option<i64>,
}

impl Card {
    fn read(value: &Value, kind: Change) -> Option<Self> {
        let issue = kind == Change::Issue;
        let (scope, state) = if issue {
            (
                format!("{} {}", value["scope"].as_str()?, value["displayKey"].as_str()?),
                value["state"]["name"].as_str()?,
            )
        } else {
            let state = if value["isDraft"] == true { "draft" } else { value["state"].as_str()? };
            (format!("{} #{}", value["repository"].as_str()?, value["number"].as_u64()?), state)
        };
        let author = &value["author"];
        let author = author["name"]
            .as_str()
            .filter(|name| !name.is_empty())
            .or_else(|| author["login"].as_str())
            .unwrap_or("ghost");
        Some(Self {
            scope,
            title: value["title"].as_str()?.into(),
            state: state.into(),
            issue,
            author: author.into(),
            created: value["createdAt"].as_str().and_then(parse_time),
        })
    }
}

pub fn clear(app: &mut App) {
    let hover = app.get_mut::<Hover>();
    hover.generation += 1;
    hover.shown = None;
}

pub fn over(
    app: &mut App,
    tx: &mut Tx,
    thread: Option<&ThreadRef>,
    url: Option<&str>,
    rect: Option<[f32; 4]>,
) {
    clear(app);
    tx.animated();
    let Some((url, rect)) = url.zip(rect) else { return };
    let link = match links::target(url) {
        Target::Thread(target) => Link::Thread(target),
        Target::Web(url) if links::change(&url).is_some() => {
            let Some(thread) = thread else { return };
            Link::Web(thread.environment.clone(), url)
        }
        _ => return,
    };
    let generation = app.get::<Hover>().generation;
    t3_ui::after(app, Duration::from_millis(350), move |app, tx| {
        if app.get::<Hover>().generation != generation {
            return;
        }
        app.get_mut::<Hover>().shown = Some((link.clone(), rect));
        tx.animated();
        let Link::Web(environment, url) = &link else { return };
        let cache = &mut app.get_mut::<Cache>().0;
        cache.retain(|_, (at, _)| at.elapsed() < Duration::from_secs(60));
        if cache.contains_key(&link) {
            return;
        }
        let Some(kind) = links::change(url) else { return };
        let (method, input) = match kind {
            Change::PullRequest => (
                "pullRequests.preview",
                app.try_get::<PullRequestInput>()
                    .and_then(|resolve| (resolve.0)(app, environment, url)),
            ),
            Change::Issue => (
                "issues.detail",
                app.try_get::<IssueInput>().and_then(|resolve| (resolve.0)(app, environment, url)),
            ),
        };
        let Some(input) = input else { return };
        let environment = environment.clone();
        let started = Instant::now();
        app.get_mut::<Cache>().0.insert(link.clone(), (started, None));
        app.call(&environment, method, input, move |app, tx, answer| {
            let card = answer.ok().and_then(|value| Card::read(&value, kind));
            app.get_mut::<Cache>().finish(&link, started, card);
            tx.animated();
        });
    });
}

pub fn draw(app: &App) {
    let Some((link, rect)) = &app.get::<Hover>().shown else { return };
    let c = &app.colors;
    let muted =
        |words: String| text(words).font(font::SMALL).color(c.text_muted).truncate().shrink();
    let title = |words: String| {
        text(words).font(font::ROW).color(c.text).wrap_anywhere().max_lines(3).w_full()
    };
    let panel = col().w(310.0).padding(12.0).gap(6.0);
    let panel = match link {
        Link::Thread(thread) => {
            let Some(store) = app.try_get::<Store>() else { return };
            let Some(entry) = store.thread(thread) else { return };
            let project = store
                .project(&thread.environment, &entry.project_id)
                .map(|p| p.title.clone())
                .unwrap_or_default();
            let ago = tr(app).ago(entry.updated_at.0, now_ms());
            let head = row()
                .items_center()
                .gap(6.0)
                .child(icon(Icon::MessageSquare, 14.0).color(c.text_muted))
                .child(muted(project))
                .child(muted(ago));
            panel.child(head).child(title(entry.title.clone())).children(
                entry
                    .latest_visible_message
                    .as_ref()
                    .map(|m| muted(m.text.lines().next().unwrap_or_default().into())),
            )
        }
        Link::Web(_, url) => {
            match app.get::<Cache>().0.get(link).and_then(|(_, card)| card.as_ref()) {
                None => panel.child(muted(url.clone())),
                Some(card) => {
                    let (mark, color) = if card.issue {
                        (Icon::CircleDot, c.text_muted)
                    } else {
                        t3_ui::pull_request_mark(app, &card.state)
                    };
                    let state = match card.state.as_str() {
                        "open" => t(app, "Open", &[]),
                        "draft" => t(app, "Draft", &[]),
                        "closed" => t(app, "Closed", &[]),
                        "merged" => t(app, "Merged", &[]),
                        other => other.into(),
                    };
                    let head = row()
                        .w_full()
                        .items_center()
                        .gap(6.0)
                        .child(muted(card.scope.clone()))
                        .child(icon(mark, 14.0).color(color))
                        .child(muted(state));
                    let ago = card
                        .created
                        .map(|at| t(app, "opened {0}", &[("0", tr(app).ago(at, now_ms()).into())]));
                    let foot = row()
                        .w_full()
                        .gap(6.0)
                        .items_center()
                        .child(muted(card.author.clone()))
                        .children(ago.map(muted));
                    panel.child(head).child(title(card.title.clone())).child(foot)
                }
            }
        }
    };
    let card = popover::raised(&app.kit, panel, app.kit.radius.md)
        .key("link-preview")
        .hover_passes_below();
    let card = popover::anchored_rect(&app.kit, card, *rect, Placement::BottomStart, 6.0);
    app.popups(|popups| popups.push(card));
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_late_answer_cannot_replace_a_newer_read_or_another_machines_card() {
        let mut cache = Cache::default();
        let link = |id: &str| Link::Web(id.into(), "https://github.com/team/app/pull/12".into());
        let (a, b) = (link("a"), link("b"));
        let started = Instant::now();
        cache.0.insert(a.clone(), (started, None));
        cache.0.insert(b.clone(), (started, None));
        cache.forget(&"a".into());
        assert!(!cache.0.contains_key(&a));
        assert!(cache.0.contains_key(&b));
        cache.0.insert(a.clone(), (started + Duration::from_secs(1), None));
        let value = json!({"repository":"team/app","number":12,"title":"Old","state":"open"});
        cache.finish(&a, started, Card::read(&value, Change::PullRequest));
        assert!(cache.0[&a].1.is_none());
        cache.finish(&b, started, Card::read(&value, Change::PullRequest));
        assert_eq!(cache.0[&b].1.as_ref().unwrap().title, "Old");
    }

    #[test]
    fn issue_and_pull_request_previews_read_their_own_tracker_fields() {
        let issue = json!({"scope":"team/app","displayKey":"#3","title":"Title","state":{"name":"In progress"},"author":{"name":"Casey","login":"c"}});
        let card = Card::read(&issue, Change::Issue).unwrap();
        assert_eq!(card.scope, "team/app #3");
        assert_eq!(card.state, "In progress");
        assert_eq!(card.author, "Casey");
        let pull = json!({"repository":"team/app","number":12,"title":"Fix","state":"open","isDraft":true,"author":{"login":"c"}});
        let card = Card::read(&pull, Change::PullRequest).unwrap();
        assert_eq!(card.scope, "team/app #12");
        assert_eq!(card.state, "draft");
        assert_eq!(card.author, "c");
        assert!(
            Card::read(&json!({"url":"https://github.com/team/app/pull/12"}), Change::PullRequest)
                .is_none()
        );
    }
}
