//! A single secret may come from a provider on the thread's server.
use rune::{El, TextEdit, Tx, col, el, row, text};
use serde_json::{Value, json};
use t3_core::{App, ThreadRef};
use t3_prefs::{
    server::{self, one_password},
    t, t_in,
};
use t3_ui::{FieldSize, Select, font};

pub type Sources = Vec<(String, String)>;

pub fn sources(app: &App, thread: &ThreadRef, feature: &str) -> Sources {
    let env = &thread.environment;
    let reads = server::config(app, env).is_some_and(|config| {
        config.get(feature).is_some_and(|flag| flag == true)
            && config.get("featureFlags").is_some_and(|flags| flags["secretProviders"] == true)
    });
    if !reads || t3_settings_connections::permission(app, env, "providers:manage") != Some(true) {
        return Vec::new();
    }
    server::settings(app, env)
        .secret_providers
        .iter()
        .filter_map(|(id, provider)| {
            let account = provider["config"]["account"].as_str()?;
            if provider["kind"] != "one_password"
                || one_password::account_problem(account).is_some()
            {
                return None;
            }
            Some((id.clone(), provider["label"].as_str().unwrap_or(id).to_owned()))
        })
        .collect()
}

#[derive(Default)]
pub struct Source {
    provider: Option<String>,
    // A typed key must never appear in the unmasked reference input.
    reference: TextEdit,
}

impl Source {
    pub fn selected(&self) -> bool {
        self.provider.is_some()
    }

    pub fn reference(&self, sources: &Sources) -> Option<Value> {
        let provider = self.provider.as_ref()?;
        let reference = self.reference.text.trim();
        let available = sources.iter().any(|(id, _)| id == provider);
        (available && one_password::is_reference(reference))
            .then(|| json!({ "provider": provider, "reference": reference }))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn field(
        &self,
        app: &App,
        key: &str,
        sources: &Sources,
        typed: El,
        disabled: bool,
        access: impl Fn(&mut App) -> Option<&mut Source> + Clone + Send + 'static,
        submit: impl Fn(&mut App, &mut Tx) + Send + 'static,
    ) -> El {
        if sources.is_empty() && !self.selected() {
            return typed;
        }
        let mut select = Select::new(format!("{key}-source"), t(app, "Value source", &[]))
            .width(112.0)
            .size(FieldSize::Lg)
            .disabled(disabled)
            .option("", t_in(app, "secret source: a value typed in directly", "Value", &[]))
            .current(self.provider.as_deref().unwrap_or(""));
        for (id, label) in sources {
            select = select.option(id, label);
        }
        let gone =
            self.provider.as_ref().filter(|id| !sources.iter().any(|(source, _)| source == *id));
        if let Some(id) = gone {
            select = select.option(id, id);
        }
        let change = access.clone();
        let select = select.on_change(move |app, chosen, _| {
            if let Some(source) = change(app) {
                source.provider = (!chosen.is_empty()).then(|| chosen.to_owned());
                source.reference = TextEdit::default();
            }
        });
        let field = if self.selected() {
            t3_ui::input(&self.reference, t(app, "1Password reference", &[]), FieldSize::Lg)
                .placeholder("op://vault/item/field")
                .disabled(disabled)
                .on_edit_opt(move |app: &mut App| access(app).map(|it| &mut it.reference))
                .on_submit(submit)
                .build(&app.kit)
                .key(format!("{key}-reference"))
        } else {
            typed
        };
        let line = row()
            .w_full()
            .gap(6.0)
            .child(select.build(app))
            .child(el().w(0.0).grow(1.0).child(field));
        let error = if gone.is_some() {
            Some("This secret provider is unavailable.")
        } else if self.selected()
            && !self.reference.text.trim().is_empty()
            && self.reference(sources).is_none()
        {
            Some("Use a 1Password reference like op://vault/item/field.")
        } else {
            None
        };
        col().w_full().gap(4.0).child(line).children(
            error.map(|words| {
                text(t(app, words, &[])).font(font::SMALL).color(app.colors.error).wrap()
            }),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reference_requires_a_valid_path_and_the_selected_provider() {
        let sources = vec![("work".into(), "Work".into())];
        let mut source =
            Source { provider: Some("work".into()), reference: TextEdit::new("op://vault/item") };
        assert!(source.reference(&sources).is_none());
        source.reference = TextEdit::new(" op://vault/item/field ");
        assert!(source.reference(&Vec::new()).is_none());
        assert_eq!(
            source.reference(&sources),
            Some(json!({"provider":"work", "reference":"op://vault/item/field"}))
        );
    }
}
