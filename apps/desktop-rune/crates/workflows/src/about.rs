//! Runs about an issue or pull request, including runs older than the live feed.

use std::collections::BTreeMap;

use rune::{El, Tx, col, row, text};
use serde_json::Value;
use t3_core::{App, EnvironmentId};
use t3_prefs::{server, t};
use t3_ui::font;

use crate::marks;
use crate::run::{Node, Runs};

#[derive(Default)]
struct About {
    // An item can be reopened before an earlier request finishes.
    visit: u64,
    shown: BTreeMap<String, Results>,
}

#[derive(Default)]
struct Results {
    visit: u64,
    machines: BTreeMap<EnvironmentId, Vec<Node>>,
}

pub fn register(app: &mut App) {
    app.insert_per_window::<About>();
    app.insert(t3_pr_detail::WorkflowRuns(view));
}

fn view(app: &App, input: Value) -> Option<El> {
    let enabled: Vec<_> = crate::workflows::usable(app)
        .into_iter()
        .filter(|(id, _)| server::confirmed_bool(app, id, "workflowsEnabled") == Some(true))
        .filter_map(|(id, _)| server::connection(app, &id).map(|connection| (id, connection)))
        .collect();
    if enabled.is_empty() {
        return None;
    }
    // Changing the connected machines or Labs switches remounts just this section.
    let key = format!("workflow-runs-{input}-{enabled:?}");
    let (opened, closed) = (key.clone(), key.clone());
    let section = col()
        .key(key.clone())
        .on_mount(move |app: &mut App, _: &mut Tx| {
            let about = app.get_mut::<About>();
            about.visit += 1;
            let visit = about.visit;
            about.shown.insert(opened.clone(), Results { visit, ..Results::default() });
            for (id, _) in &enabled {
                let machine = id.clone();
                let item = opened.clone();
                app.call(id, "workflows.about", input.clone(), move |app, tx, reply| {
                    let Some(results) = app.get_mut::<About>().shown.get_mut(&item) else { return };
                    if results.visit == visit
                        && let Ok(value) = reply
                    {
                        results.add(machine, value);
                        tx.instant();
                    }
                });
            }
        })
        .on_unmount(move |app: &mut App, _: &mut Tx| {
            app.get_mut::<About>().shown.remove(&closed);
        });
    let Some(results) = app.get::<About>().shown.get(&key).filter(|r| !r.machines.is_empty())
    else {
        return Some(section.absolute(0.0, 0.0).size(0.0, 0.0));
    };
    let title =
        text(t(app, "Workflow runs", &[])).font(font::SMALL_MEDIUM).color(app.colors.text_muted);
    let rows = results.machines.iter().flat_map(|(id, roots)| {
        roots.iter().flat_map(Node::all).map(move |node| link(app, id, node))
    });
    Some(section.w_full().gap(3.0).child(title).children(rows))
}

impl Results {
    fn add(&mut self, machine: EnvironmentId, value: Value) {
        if let Some(runs) = Runs::apply(None, value)
            && !runs.runs.is_empty()
        {
            self.machines.insert(machine, runs.tree());
        }
    }
}

fn link(app: &App, machine: &EnvironmentId, node: &Node) -> El {
    let c = &app.colors;
    let environment = machine.clone();
    let id = node.run.run_id.clone();
    let line = |title: String, color| {
        text(title.clone()).font(font::SMALL).color(color).truncate().help_when_truncated(title)
    };
    let question = node.questions.first().map(|q| line(q.view().title, c.text_muted));
    let label =
        col().grow(1.0).min_w(0.0).child(line(node.run.title.clone(), c.text)).children(question);
    row()
        .key(format!("workflow-{machine}-{id}"))
        .w_full()
        .px(4.0)
        .py(4.0)
        .gap(6.0)
        .items_center()
        .radius(4.0)
        .hover_fill(c.hover())
        .role("link")
        .label(node.run.title.clone())
        .focusable(true)
        .press_on_return()
        .focus_ring(1.5, -1.5, c.focus)
        .on_press(move |app: &mut App, tx: &mut Tx| {
            crate::open_run(app, tx, &environment, id.clone())
        })
        .child(marks::chip(app, &node.run.workflow))
        .child(label)
        .child(marks::state_word(app, node))
}

#[test]
fn same_run_id_on_two_machines_keeps_each_question_with_its_run() {
    use serde_json::json;
    let mut results = Results::default();
    let time = "2026-12-23T12:00:00Z";
    for machine in ["desk", "rack"] {
        results.add(machine.into(), json!({
            "runs": [{"runId":"one", "title":"Deploy", "workflow":"release",
                "startedAt":time, "updatedAt":time, "status":"waiting"}],
            "questions": [{"runId":"one", "name":"ship", "request":{"title":machine}, "askedAt":time}]
        }));
    }
    results.add("old".into(), json!({"message":"Unsupported"}));
    results.add("empty".into(), json!({"runs":[], "questions":[]}));
    assert_eq!(results.machines.len(), 2);
    for (machine, nodes) in results.machines {
        assert_eq!(nodes[0].questions[0].view().title, &*machine);
    }
}
