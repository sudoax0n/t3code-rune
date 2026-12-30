//! The list is virtual, so the open panel lives on the page and points at the row by key.

use rune::{El, ScrollSpec, Tx, col, row, text};
use t3_core::App;
use t3_pr_detail::{Check, Stack};
use t3_prefs::t;
use t3_ui::{Placement, Popover, font, icon};

use crate::{actions, model::Row};

const PANEL: &str = "pr-row-details";

#[derive(Clone, Copy)]
pub enum Kind {
    Checks,
    Stack,
}

impl Kind {
    fn method(self) -> &'static str {
        match self {
            Self::Checks => "pullRequests.detail",
            Self::Stack => "pullRequests.stack",
        }
    }
}

enum Content {
    Message(&'static str),
    Checks(Vec<Check>),
    Stack(Stack),
}

#[derive(Default)]
pub struct Peek {
    turn: u64,
    current: Option<(Row, String, Content)>,
}

pub fn trigger(app: &App, entry: &Row, kind: Kind, words: String, part: El) -> El {
    let key = format!("{}-{}", kind.method(), entry.key());
    let entry = entry.clone();
    part.key(key.clone())
        .label(words)
        .role("button")
        .focusable(true)
        .press_on_return()
        .focus_ring(1.5, 2.0, app.colors.focus)
        .cursor(rune::Cursor::Pointer)
        .on_press(move |app: &mut App, tx: &mut Tx| {
            let peek = app.get_mut::<Peek>();
            peek.turn += 1;
            let turn = peek.turn;
            let loading = match kind {
                Kind::Checks => "Loading checks…",
                Kind::Stack => "Loading stack…",
            };
            peek.current = Some((entry.clone(), key.clone(), Content::Message(loading)));
            t3_ui::open(app, tx, PANEL);
            let mut reference = actions::reference(&entry);
            if matches!(kind, Kind::Checks) {
                // A held detail can predate the failing status that opened this popover.
                reference["allowStale"] = false.into();
            }
            app.call(&entry.environment, kind.method(), reference, move |app, tx, result| {
                let peek = app.get_mut::<Peek>();
                if turn != peek.turn {
                    return;
                }
                if let Some((_, _, content)) = &mut peek.current {
                    *content = match result {
                        Ok(value) => read(kind, value),
                        Err(_) => Content::Message(match kind {
                            Kind::Checks => "Could not load checks.",
                            Kind::Stack => "Could not load the stack.",
                        }),
                    };
                    tx.animated();
                }
            });
        })
}

fn read(kind: Kind, value: serde_json::Value) -> Content {
    match kind {
        Kind::Checks => {
            #[derive(serde::Deserialize)]
            struct Detail {
                checks: Vec<Check>,
            }
            match serde_json::from_value::<Detail>(value) {
                Ok(detail) if !detail.checks.is_empty() => Content::Checks(detail.checks),
                _ => Content::Message("No checks reported"),
            }
        }
        Kind::Stack => match serde_json::from_value::<Stack>(value) {
            Ok(stack) if !stack.layers.is_empty() => Content::Stack(stack),
            _ => Content::Message("This pull request is no longer in a stack."),
        },
    }
}

pub fn show(app: &App) {
    let Some((entry, key, content)) = &app.get::<Peek>().current else { return };
    if !t3_ui::is_open(app, PANEL) {
        return;
    }
    let label = match content {
        Content::Message(words) => t(app, words, &[]),
        Content::Checks(_) => t(app, "Checks", &[]),
        Content::Stack(stack) => {
            t(app, "Stack #{number}", &[("number", (stack.number as i64).into())])
        }
    };
    Popover::new(PANEL)
        .width(340.0)
        .padding(12.0)
        .placement(Placement::BottomEnd)
        .label(label.clone())
        .build_beside(app, key, || {
            let title = text(label).font(font::ROW_MEDIUM).color(app.colors.text).wrap();
            let scroll =
                col().key("pr-row-scroll").w_full().max_h(256.0).scroll(ScrollSpec::default());
            let rows = match content {
                Content::Message(_) => return title,
                Content::Checks(checks) => scroll.children(t3_pr_detail::check_rows(app, checks)),
                Content::Stack(stack) => scroll
                    .children(stack.layers.iter().rev().map(|layer| layer_row(app, entry, layer))),
            };
            col().w_full().gap(6.0).child(title).child(rows)
        });
}

fn layer_row(app: &App, entry: &Row, layer: &t3_pr_detail::Layer) -> El {
    let number = layer.number;
    let current = entry.number as u64 == number;
    let url = layer_url(&entry.url, entry.number, number);
    let environment = entry.environment.clone();
    let name = layer.title.as_ref().filter(|it| !it.is_empty()).unwrap_or(&layer.head_branch);
    let (glyph, ink) = t3_pr_detail::layer_mark(app, layer);
    let line = row()
        .key(format!("pr-layer-{number}"))
        .w_full()
        .min_h(32.0)
        .items_center()
        .gap(6.0)
        .role("button")
        .label(format!("#{number} {name}"))
        .child(icon(glyph, 14.0).color(ink))
        .child(
            text(name.clone())
                .font(font::ROW)
                .color(app.colors.text)
                .grow(1.0)
                .min_w(0.0)
                .truncate()
                .help_when_truncated(name.clone()),
        )
        .child(text(format!("#{number}")).font(font::SMALL).color(app.colors.text_muted));
    let line = if current { line.fill(app.colors.hover()) } else { line };
    let Some(url) = url else { return line };
    line.focusable(true)
        .press_on_return()
        .focus_ring(1.5, -1.5, app.colors.focus)
        .cursor(rune::Cursor::Pointer)
        .hover_fill(app.colors.hover())
        .on_press(move |app: &mut App, tx: &mut Tx| {
            t3_ui::close(app, tx, PANEL);
            actions::select(app, tx, &environment, &url);
        })
}

fn layer_url(url: &str, current: i64, target: u64) -> Option<String> {
    let (base, number) = url.split(['?', '#']).next()?.trim_end_matches('/').rsplit_once('/')?;
    (number.parse::<i64>().ok()? == current && target > 0).then(|| format!("{base}/{target}"))
}

#[test]
fn layers_stay_in_the_same_host_and_repository() {
    assert_eq!(
        layer_url("https://host/org/repo/pull/12/?a=1", 12, 9).as_deref(),
        Some("https://host/org/repo/pull/9")
    );
    assert_eq!(layer_url("https://host/org/repo/pull/112", 12, 9), None);
}
