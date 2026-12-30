//! The line counts for the pull request under the pointer. Hosts can omit the split.
use rune::{Cx, El, Tx, col, el, row, text};
use serde::Deserialize;
use serde_json::Value;
use t3_core::{App, EnvironmentId};
use t3_prefs::{t, tr};
use t3_ui::{Placement, float_beside, font};

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq)]
pub struct Lines {
    pub additions: u64,
    pub deletions: u64,
}

#[derive(Deserialize)]
struct Breakdown {
    code: Lines,
    tests: Lines,
    mocks: Lines,
    generated: Lines,
    #[serde(default)]
    docs: Lines,
}

impl Breakdown {
    fn rows(self) -> impl Iterator<Item = (&'static str, Lines)> {
        [
            ("Code", self.code),
            ("Tests", self.tests),
            ("Mocks", self.mocks),
            ("Generated", self.generated),
            ("Docs", self.docs),
        ]
        .into_iter()
        .filter(|(_, lines)| *lines != Lines::default())
    }
}

#[derive(Default)]
struct Changes {
    anchor: String,
    rows: Vec<(&'static str, Lines)>,
    total: Lines,
    turn: u64,
}

/// Load on demand. Leaving the trigger or moving to a different row invalidates a late reply.
pub fn on_changes(
    trigger: El,
    anchor: String,
    environment: &EnvironmentId,
    reference: Value,
    total: Lines,
) -> El {
    if total == Lines::default() {
        return trigger;
    }
    let trigger = trigger.key(anchor.clone());
    let environment = environment.clone();
    let watch = move |app: &mut App, inside: bool, tx: &mut Tx| {
        let changes = app.get_mut::<Changes>();
        if !inside {
            if changes.anchor == anchor {
                changes.anchor.clear();
                changes.rows.clear();
                tx.animated();
            }
            return;
        }
        changes.turn += 1;
        let turn = changes.turn;
        changes.anchor.clone_from(&anchor);
        changes.rows.clear();
        changes.total = total;
        tx.animated();
        app.call(
            &environment,
            "pullRequests.changeBreakdown",
            reference.clone(),
            move |app, tx, result| {
                let changes = app.get_mut::<Changes>();
                if changes.turn != turn || changes.anchor.is_empty() {
                    return;
                }
                if let Ok(value) = result
                    && let Ok(split) = serde_json::from_value::<Breakdown>(value)
                {
                    changes.rows = split.rows().collect();
                    tx.animated();
                }
            },
        );
    };
    trigger.focusable(true).on_focus_change(watch.clone()).on_hover_change(watch)
}

#[test]
fn old_hosts_omit_docs_and_empty_kinds_are_hidden() {
    let old = serde_json::json!({
        "code": {"additions": 4, "deletions": 0},
        "tests": {"additions": 0, "deletions": 3},
        "mocks": {"additions": 0, "deletions": 0},
        "generated": {"additions": 0, "deletions": 0}
    });
    let split: Breakdown = serde_json::from_value(old).unwrap();
    assert_eq!(split.rows().map(|(name, _)| name).collect::<Vec<_>>(), ["Code", "Tests"]);
}

pub fn register(app: &mut App) {
    if app.try_get::<Changes>().is_none() {
        app.insert_per_window::<Changes>();
        app.fill(t3_core::Slot::Overlay("pr-changes"), overlay);
    }
}

fn overlay(app: &App, cx: &mut Cx<App>) -> El {
    let changes = app.get::<Changes>();
    if changes.rows.is_empty() || cx.layout_with(&changes.anchor, |_| ()).is_none() {
        return el();
    }
    let c = &app.colors;
    let rows = changes.rows.iter().copied().chain([("Total", changes.total)]);
    let mut names = col().gap(4.0);
    let mut added = col().gap(4.0).items_end();
    let mut removed = col().gap(4.0).items_end();
    let count = |sign: char, value: u64, color| {
        text(format!("{sign}{}", tr(app).count(value as i64))).font(font::SMALL.mono()).color(color)
    };
    for (kind, lines) in rows {
        names = names.child(text(t(app, kind, &[])).font(font::SMALL).color(c.text));
        added = added.child(count('+', lines.additions, c.added));
        removed = removed.child(count('-', lines.deletions, c.removed));
    }
    let grid = row().gap(16.0).padding(12.0).child(names).child(added).child(removed);
    float_beside(app, &changes.anchor, Placement::BottomEnd, grid);
    el()
}
