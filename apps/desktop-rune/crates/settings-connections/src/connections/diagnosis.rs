//! Connection details are made from known categories. Addresses, host names and raw errors
//! can contain credentials and must never be included in a clipboard report.

use super::row::disclosure;
use rune::{El, Tx, col, row, text};
use std::time::Duration;
use t3_backend::{Blocked, ConnectionInfo, ConnectionKind, FailureKind, RouteKind};
use t3_core::App;
use t3_prefs::{now_ms, t};
use t3_ui::{Button, ButtonKind, ButtonSize, after, copy_marked, font, is_copied};

struct Diagnosis {
    route: &'static str,
    failed: usize,
    stage: &'static str,
    steps: &'static [&'static str],
    attempt: u32,
}

impl Diagnosis {
    fn new(info: &ConnectionInfo, failure: FailureKind) -> Self {
        let kind = &info.kind;
        let attempt = info.status.attempt;
        let route = match kind {
            ConnectionKind::Ssh(_) => "SSH",
            ConnectionKind::Wsl => "WSL",
            ConnectionKind::Local => "Local server",
            ConnectionKind::Remote => match info.routes.as_slice() {
                [route] => match route.kind {
                    RouteKind::Lan => "LAN",
                    RouteKind::Tailscale => "Tailscale",
                    RouteKind::Vpn => "VPN",
                    RouteKind::Ssh => "SSH",
                    RouteKind::ThisDevice => "Loopback",
                    RouteKind::Public => "Direct connection",
                },
                _ => "Direct connection",
            },
            ConnectionKind::Custom => "Connection",
        };
        let (failed, stage, steps): (_, _, &[_]) = match failure {
            FailureKind::Blocked(Blocked::Permission) => (
                2,
                "Access denied",
                &["Pair this device again with a pairing link that grants the needed permissions."],
            ),
            FailureKind::Blocked(Blocked::Authentication)
                if matches!(kind, ConnectionKind::Ssh(_)) =>
            {
                (1, "SSH sign-in failed", &["Check that you can sign in to this machine with SSH."])
            }
            FailureKind::Blocked(Blocked::Authentication) => (
                2,
                "Sign-in failed",
                &["Pair this device again with a new pairing link from the host."],
            ),
            FailureKind::ApprovalPending => (
                2,
                "Waiting for approval",
                &[
                    "On a device already connected to the host, open Settings > Sharing & access and approve this device.",
                ],
            ),
            FailureKind::Blocked(Blocked::Unsupported) => {
                (2, "Unsupported server version", &["Update T3 Code on the host."])
            }
            FailureKind::Blocked(Blocked::Configuration) => (
                1,
                "Connection setup failed",
                &[
                    "Check the connection settings on this device.",
                    "Make sure T3 Code is running on the host.",
                ],
            ),
            FailureKind::Transient if matches!(kind, ConnectionKind::Ssh(_)) => (
                1,
                "SSH connection failed",
                &[
                    "Make sure the host is awake and online.",
                    "Check that you can sign in to this machine with SSH.",
                ],
            ),
            FailureKind::Transient => (
                1,
                "Could not reach the host",
                &[
                    "Check this device's internet connection.",
                    "Make sure the host is awake and T3 Code is running on it.",
                ],
            ),
        };
        Self { route, failed, stage, steps, attempt }
    }

    fn report(&self) -> String {
        format!(
            "T3 Code Rune\n{}\nThis device > {} > T3 Code on the host\nAttempt: {}\n{}",
            self.stage,
            self.route,
            self.attempt,
            self.steps.join("\n")
        )
    }

    fn panel(&self, app: &App, info: &ConnectionInfo) -> El {
        let c = &app.colors;
        let mut panel = col().w_full().gap(4.0).pt(6.0);
        for (index, word) in
            ["This device", self.route, "T3 Code on the host"].into_iter().enumerate()
        {
            let label = t(app, word, &[]);
            let (line, color) = if index < self.failed {
                (format!("✓  {label}"), c.text)
            } else if index == self.failed {
                (format!("×  {label} · {}", t(app, self.stage, &[])), c.error)
            } else {
                (format!("·  {label} · {}", t(app, "Not checked", &[])), c.text_muted)
            };
            panel = panel.child(text(line).font(font::SMALL).color(color).wrap());
        }
        panel = panel.child(
            col()
                .pt(6.0)
                .child(text(t(app, "What to try", &[])).font(font::BODY_MEDIUM).color(c.text)),
        );
        for (index, step) in self.steps.iter().enumerate() {
            let step = format!("{}. {}", index + 1, t(app, step, &[]));
            panel = panel.child(text(step).font(font::SMALL).color(c.text_muted).wrap());
        }
        let key = format!("copy-diagnostics-{}", info.id);
        let label = if is_copied(app, &key) { "Copied" } else { "Copy diagnostics" };
        let report = self.report();
        let copy = Button::new(t(app, label, &[]))
            .key(key.clone())
            .kind(ButtonKind::Outline)
            .size(ButtonSize::Xs)
            .on_press(move |app, tx| copy_marked(app, tx, &key, report.clone()));
        panel.child(row().pt(4.0).child(copy.build(app)))
    }
}

fn countdown(app: &App, retry: i64) -> El {
    let left = retry.saturating_sub(now_ms());
    if left <= 0 {
        return text(t(app, "retrying", &[]));
    }
    let seconds = (left - 1) / 1000 + 1;
    let words = t(app, "retrying in {seconds}s", &[("seconds", seconds.to_string().into())]);
    let delay = Duration::from_millis(((left - 1) % 1000 + 1) as u64);
    text(words).key(format!("retry-{retry}-{seconds}")).on_mount(
        move |app: &mut App, _: &mut Tx| {
            after(app, delay, |_, tx| tx.animated());
        },
    )
}

pub(super) fn view(app: &App, info: &ConnectionInfo, words: String, failure: FailureKind) -> El {
    let c = &app.colors;
    let status = &info.status;
    let expanded = app.get::<super::Connections>().diagnostics.contains(&*info.id);
    let toggle = disclosure(app, info, "diagnosis", t(app, "Details", &[]), expanded, |state| {
        &mut state.diagnostics
    });
    let attempt = (status.attempt > 0).then(|| {
        text(t(app, "attempt {attempt}", &[("attempt", status.attempt.to_string().into())]))
            .font(font::SMALL)
            .color(c.text_muted)
    });
    let retry =
        status.retry_at_ms.map(|at| countdown(app, at).font(font::SMALL).color(c.text_muted));
    let dot = || text("·").font(font::SMALL).color(c.text_muted).a11y_hidden();
    let summary = row()
        .w_full()
        .flex_wrap()
        .items_center()
        .gap(5.0)
        .children(retry)
        .children(status.retry_at_ms.map(|_| dot()))
        .children(attempt)
        .children((status.attempt > 0).then(dot))
        .child(toggle);
    let color = if failure == FailureKind::ApprovalPending { c.text_muted } else { c.error };
    let headline = text(words).font(font::SMALL).color(color).wrap().selectable(true);
    col()
        .w_full()
        .gap(4.0)
        .pt(6.0)
        .child(headline)
        .child(summary)
        .children(expanded.then(|| Diagnosis::new(info, failure).panel(app, info)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnosis_identifies_the_failed_step_and_only_copies_known_fields() {
        use t3_backend::{ConnectionStatus, Failure, Phase};
        let failure = Failure::blocked(Blocked::Permission, "Bearer secret-in-message")
            .with_detail("secret-in-detail");
        let info = ConnectionInfo {
            id: "secret-id".into(),
            environment: None,
            kind: ConnectionKind::Remote,
            label: "secret-label".into(),
            address: Some("https://user:secret@host/?token=secret".into()),
            routes: vec![],
            enabled: true,
            status: ConnectionStatus {
                phase: Phase::Blocked,
                attempt: 3,
                failure: Some(failure),
                retry_at_ms: None,
            },
        };
        let denied = Diagnosis::new(&info, info.status.failure.as_ref().unwrap().kind);
        assert_eq!(denied.failed, 2);
        assert!(!denied.report().contains("secret"));
        assert!(denied.report().contains("Access denied"));
        assert!(denied.report().contains("Attempt: 3"));
        let away = Diagnosis::new(&info, FailureKind::Transient);
        assert_eq!(away.failed, 1);
        assert_ne!(away.steps, denied.steps);
    }
}
