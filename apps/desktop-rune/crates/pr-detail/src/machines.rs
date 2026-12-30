//! A checkout needs a project on the target machine, even when another machine read the PR.

use t3_core::{App, EnvironmentId};
use t3_store::{Project, Store};
use t3_ui::MenuItem;

#[derive(Clone, Debug, PartialEq)]
pub struct Target {
    pub environment: EnvironmentId,
    project: String,
}

fn same_repository(source: &Project, candidate: &Project) -> bool {
    let (Some(a), Some(b)) = (&source.repository_identity, &candidate.repository_identity) else {
        return false;
    };
    !a.canonical_key.is_empty() && a.canonical_key.eq_ignore_ascii_case(&b.canonical_key)
}

impl Target {
    // A machine can go offline, or its project can change, while the menu is open.
    pub fn project<'a>(
        &self,
        app: &'a App,
        from: &str,
        project: &str,
    ) -> Option<&'a std::sync::Arc<Project>> {
        let store = app.get::<Store>();
        let source = store.project(from, project)?;
        let copy = store.project(&self.environment, &self.project)?;
        (app.environments.contains_key(&self.environment)
            && copy.archived_at.is_none()
            && same_repository(source, copy))
        .then_some(copy)
    }
}

fn choices(app: &App, environment: &EnvironmentId, project: &str) -> Vec<Target> {
    let store = app.get::<Store>();
    let Some(source) = store.project(environment, project) else { return Vec::new() };
    let mut targets = vec![Target { environment: environment.clone(), project: project.into() }];
    for (id, copy) in store.projects() {
        if app.environments.contains_key(id)
            && !targets.iter().any(|target| target.environment == *id)
            && same_repository(source, copy)
        {
            targets.push(Target { environment: id.clone(), project: copy.id.to_string() });
        }
    }
    targets[1..].sort_by(|a, b| a.environment.cmp(&b.environment));
    targets
}

/// Leave the original machine available if a chosen destination disappears.
pub fn picker(
    app: &App,
    environment: &EnvironmentId,
    project: &str,
    chosen: Option<&Target>,
    select: impl Fn(&mut App, Option<Target>) + Clone + 'static,
) -> Vec<MenuItem> {
    let targets = choices(app, environment, project);
    if targets.len() < 2 && chosen.is_none() {
        return Vec::new();
    }
    let current = chosen.or(targets.first());
    targets
        .iter()
        .map(|target| {
            let label =
                t3_store::machine_label(app, &target.environment).unwrap_or(&target.environment);
            let selected = (target.environment != *environment).then(|| target.clone());
            let select = select.clone();
            MenuItem::new(label.to_owned()).radio(Some(target) == current).keep_open().on_select(
                move |app, tx| {
                    select(app, selected.clone());
                    tx.animated();
                },
            )
        })
        .collect()
}

#[test]
fn only_the_same_repository_on_the_same_host_matches() {
    fn project(key: &str) -> Project {
        Project {
            repository_identity: Some(t3_store::RepositoryIdentity {
                canonical_key: key.into(),
                ..Default::default()
            }),
            ..Default::default()
        }
    }
    let source = project("github.com/org/repo");
    assert!(same_repository(&source, &project("github.com/Org/Repo")));
    assert!(!same_repository(&source, &project("elsewhere.com/org/repo")));
    assert!(!same_repository(&source, &project("github.com/fork/repo")));
    assert!(!same_repository(&project(""), &project("")));
}

#[test]
fn a_cached_copy_cannot_receive_a_checkout_after_disconnect() {
    let mut app = App::default();
    t3_store::register(&mut app);
    let copy = serde_json::json!([{
        "id": "atlas",
        "repositoryIdentity": { "canonicalKey": "github.com/acme/atlas" }
    }]);
    t3_store::fixtures::fill_machine(&mut app, "home", copy.clone());
    t3_store::fixtures::fill_machine(&mut app, "studio", copy);
    let target = Target { environment: "studio".into(), project: "atlas".into() };
    let store = app.get::<Store>();
    assert!(same_repository(
        store.project("home", "atlas").unwrap(),
        store.project("studio", "atlas").unwrap()
    ));
    assert!(target.project(&app, "home", "atlas").is_none());
    assert_eq!(choices(&app, &"home".into(), "atlas").len(), 1);
}
