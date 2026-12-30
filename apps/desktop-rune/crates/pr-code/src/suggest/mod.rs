//! Suggestions under a field for a pull request or issue: people after `@`, and issues and pull
//! requests after `#`, or `!` on GitLab.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rune::{El, Key, KeyEvent, TextEdit, Tx, col, el, row, text};
use rune_kit::TextArea;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use t3_composer_menus::fold::fold;
use t3_core::{App, EnvironmentId};
use t3_prefs::t;
use t3_ui::{Icon, Placement, after, font, icon};

use crate::suggest::trigger::Trigger;

mod trigger;

/// The most that are shown.
const LIMIT: usize = 8;
const ROW: f32 = 32.0;
/// The most letters a host is asked for.
const LONGEST: usize = 100;
const TYPING_PAUSE: Duration = Duration::from_millis(200);
/// How long an answer counts as new, and how long a failure keeps us from asking again.
const FRESH: Duration = Duration::from_secs(60);
const FAILED: Duration = Duration::from_secs(5);

/// Where suggestions come from.
#[derive(Clone)]
pub struct Scope {
    environment: EnvironmentId,
    sigils: String,
    origin: Origin,
}

#[derive(Clone)]
enum Origin {
    Project(String),
    /// The people who can work on an issue, asked for with these fields.
    Issue(Value),
}

impl Scope {
    /// What a project's host can complete in a pull request, if it can complete anything.
    pub fn project(
        environment: &EnvironmentId,
        project: &str,
        mentions: bool,
        sigils: &[String],
    ) -> Option<Self> {
        let known = sigils.iter().filter(|sigil| matches!(sigil.as_str(), "#" | "!"));
        let sigils: String =
            mentions.then_some("@").into_iter().chain(known.map(|s| &**s)).collect();
        let origin = Origin::Project(project.to_owned());
        (!sigils.is_empty()).then(|| Self { environment: environment.clone(), sigils, origin })
    }

    /// The people of an issue's tracker. `scope` names it as `issues.candidates` wants it.
    pub fn issue(environment: &EnvironmentId, scope: &impl Serialize) -> Self {
        let origin = Origin::Issue(json!(scope));
        Self { environment: environment.clone(), sigils: "@".to_owned(), origin }
    }

    fn question(&self, sigil: char, query: &str) -> Question {
        let (method, mut input) = match (&self.origin, sigil) {
            (Origin::Issue(scope), _) => ("issues.candidates", scope.clone()),
            (Origin::Project(project), '@') => {
                ("pullRequests.filterOptions", json!({ "kind": "authors", "projectId": project }))
            }
            (Origin::Project(project), _) => (
                "pullRequests.filterOptions",
                json!({ "kind": "references", "projectId": project, "sigil": sigil }),
            ),
        };
        if !query.is_empty() && matches!(self.origin, Origin::Project(_)) {
            input["query"] = query.into();
        }
        Question { environment: self.environment.clone(), method, input }
    }
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct Question {
    environment: EnvironmentId,
    method: &'static str,
    input: Value,
}

struct Answer {
    offers: Option<Offers>,
    asking: bool,
    at: Instant,
}

impl Answer {
    fn is_due(&self) -> bool {
        let rest = if self.offers.is_some() { FRESH } else { FAILED };
        !self.asking && self.at.elapsed() > rest
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct Offers {
    #[serde(alias = "assignees")]
    authors: Vec<Person>,
    references: Vec<Reference>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Person {
    login: String,
    name: Option<String>,
    avatar_url: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
struct Reference {
    reference: String,
    kind: String,
    number: u64,
    title: String,
    state: String,
}

#[derive(Clone, Debug)]
enum Offer {
    Person(Person),
    Reference(Reference),
}

impl Offer {
    fn token(&self) -> String {
        match self {
            Self::Person(person) => format!("@{}", person.login),
            Self::Reference(reference) => reference.reference.clone(),
        }
    }
}

#[derive(Default)]
pub struct Suggestions {
    answers: RefCell<HashMap<Question, Answer>>,
    /// The active field and its search, including the pause before it is sent.
    wanted: RefCell<Option<(String, Arc<Question>)>>,
    /// The field whose list was put away, and what it held then.
    dismissed: Option<(String, String, usize)>,
    /// The row that is picked next, for as long as what is typed stays the same.
    lit: (String, usize),
}

impl Suggestions {
    fn cancel(&self, field: &str) {
        self.wanted.borrow_mut().take_if(|(key, _)| key == field);
    }

    // Typing, deleting and retyping a letter starts a new pause, even for the same query.
    fn current(&self, search: &Arc<Question>) -> bool {
        self.wanted.borrow().as_ref().is_some_and(|(_, active)| Arc::ptr_eq(active, search))
    }

    fn lit(&self, trigger: &Trigger, count: usize) -> usize {
        if self.lit.0 == trigger.typed() { self.lit.1.min(count.saturating_sub(1)) } else { 0 }
    }
}

/// What the host said about `trigger`, narrowed to what is typed now.
struct Shown {
    offers: Vec<Offer>,
    waiting: bool,
    failed: bool,
}

fn state(app: &App) -> &Suggestions {
    app.get::<Suggestions>()
}

/// What `edit` is asking for, unless its list was put away.
fn open(app: &App, field: &str, scope: &Scope, edit: &TextEdit) -> Option<Trigger> {
    if edit.anchor != edit.focus {
        return None;
    }
    let trigger = trigger::detect(&edit.text, edit.focus, &scope.sigils)?;
    let put_away = state(app).dismissed.as_ref().is_some_and(|(of, text, start)| {
        of == field && *text == edit.text && *start == trigger.range.start
    });
    (!put_away).then_some(trigger)
}

/// The query as hosts take it.
fn search(trigger: &Trigger) -> &str {
    let query = &trigger.query;
    let mut units = 0;
    let end = query
        .find(|c: char| {
            units += c.len_utf16();
            units > LONGEST
        })
        .unwrap_or(query.len());
    if trigger.sigil == '@' { &query[..end] } else { trigger::number(&query[..end]) }
}

/// Asks for the whole list at once, and for what is typed once typing rests.
fn load(app: &App, key: &str, scope: &Scope, trigger: &Trigger) {
    let base = scope.question(trigger.sigil, "");
    ask(app, base);
    let question = scope.question(trigger.sigil, search(trigger));
    let suggestions = state(app);
    let known = suggestions.answers.borrow().get(&question).is_some_and(|it| !it.is_due());
    if known {
        suggestions.cancel(key);
        return;
    }
    if suggestions
        .wanted
        .borrow()
        .as_ref()
        .is_some_and(|(field, active)| field == key && **active == question)
    {
        return;
    }
    let question = Arc::new(question);
    *suggestions.wanted.borrow_mut() = Some((key.to_owned(), question.clone()));
    after(app, TYPING_PAUSE, move |app, _| {
        if state(app).current(&question) {
            request(app, question, true);
        }
    });
}

fn ask(app: &App, question: Question) {
    let mut answers = state(app).answers.borrow_mut();
    let known = answers.get_mut(&question);
    if known.as_ref().is_some_and(|answer| !answer.is_due()) {
        return;
    }
    let offers = known.and_then(|answer| answer.offers.take());
    answers.retain(|_, answer| answer.asking || answer.at.elapsed() < FRESH);
    answers.insert(question.clone(), Answer { offers, asking: true, at: Instant::now() });
    drop(answers);
    request(app, Arc::new(question), false);
}

fn request(app: &App, question: Arc<Question>, filtered: bool) {
    let environment = question.environment.clone();
    app.call(&environment, question.method, question.input.clone(), move |app, _, reply| {
        let suggestions = state(app);
        if filtered {
            if !suggestions.current(&question) {
                return;
            }
            suggestions.wanted.take();
        }
        let offers = reply.ok().and_then(|reply| serde_json::from_value(reply).ok());
        let answer = Answer { offers, asking: false, at: Instant::now() };
        suggestions.answers.borrow_mut().insert(Arc::unwrap_or_clone(question), answer);
    });
}

fn shown(app: &App, scope: &Scope, trigger: &Trigger) -> Shown {
    let answers = state(app).answers.borrow();
    let query = search(trigger);
    let exact = answers.get(&scope.question(trigger.sigil, query));
    let known = exact
        .and_then(|answer| answer.offers.as_ref())
        .or_else(|| answers.get(&scope.question(trigger.sigil, ""))?.offers.as_ref());
    Shown {
        offers: known.map(|offers| narrow(offers, trigger)).unwrap_or_default(),
        waiting: exact.is_none_or(|answer| answer.asking || answer.is_due()),
        failed: exact.is_some_and(|answer| answer.offers.is_none()),
    }
}

fn narrow(offers: &Offers, trigger: &Trigger) -> Vec<Offer> {
    let needle = fold(&trigger.query);
    if trigger.sigil == '@' {
        let found = offers.authors.iter().filter(|person| {
            let name = person.name.as_ref().is_some_and(|name| fold(name).contains(&needle));
            name || fold(&person.login).contains(&needle)
        });
        return found.take(LIMIT).cloned().map(Offer::Person).collect();
    }
    let number = trigger::number(&needle);
    let found = offers.references.iter().filter(|it| {
        it.reference.starts_with(trigger.sigil)
            && (it.number.to_string().starts_with(number) || fold(&it.title).contains(&needle))
    });
    found.take(LIMIT).cloned().map(Offer::Reference).collect()
}

/// A field for Markdown that suggests who and what can be named in it.
pub struct Field<'a> {
    pub key: String,
    pub edit: &'a TextEdit,
    /// Without its `on_edit` and `on_key_preview`, which [`Self::build`] takes.
    pub area: TextArea,
    pub scope: Option<Scope>,
    /// For a field at the bottom of the window.
    pub above: bool,
}

/// Knows its field when someone picks from the list.
struct Picker<Get, Changed> {
    key: String,
    scope: Scope,
    get: Get,
    changed: Changed,
}

/// One in-place edit. Switching views keeps the text, selection and undo history together.
#[derive(Default)]
pub struct Editing {
    pub text: TextEdit,
    pub preview: bool,
    pub saving: bool,
}

impl Editing {
    pub fn new(text: String) -> Self {
        let mut text = TextEdit::new(text);
        text.focused = true;
        Self { text, ..Self::default() }
    }
}

impl Field<'_> {
    /// The same Write and Preview controls for descriptions and comments.
    pub fn editor(
        self,
        app: &App,
        preview: bool,
        saving: bool,
        get: impl Fn(&mut App) -> Option<&mut Editing> + Clone + 'static,
        render: impl FnOnce(&str) -> El,
        keys: impl Fn(&mut App, &KeyEvent, &mut Tx) -> bool + Clone + 'static,
    ) -> El {
        let labels = [
            t3_prefs::t_in(app, "verb, markdown editor mode", "Write", &[]),
            t3_prefs::t_in(app, "markdown editor mode", "Preview", &[]),
        ];
        let field = self.key.clone();
        let select = get.clone();
        let tabs = t3_ui::Segmented::new(format!("{field}-mode"), &labels, preview.into())
            .disabled(saving)
            .on_change(move |app, index, tx| {
                let Some(edit) = select(app) else { return };
                edit.preview = index == 1;
                if !edit.preview {
                    tx.focus(field.clone(), false);
                }
                tx.instant();
            })
            .build(app);
        let body = if preview {
            let words = if self.edit.text.trim().is_empty() {
                text(t(app, "Nothing to preview.", &[]))
                    .font(font::SMALL)
                    .color(app.colors.text_muted)
            } else {
                render(&self.edit.text)
            };
            el().w_full().radius(8.0).border(1.0, app.colors.hairline).px(12.0).py(8.0).child(words)
        } else {
            self.build(app, move |app| Some(&mut get(app)?.text), |_| {}, keys.clone())
        };
        let view = col().w_full().gap(8.0).child(row().child(tabs)).child(body);
        if preview && !saving { view.on_key_preview(keys) } else { view }
    }

    /// `get` finds the text, `changed` runs once a suggestion was put in it, and `keys` gets every
    /// key the list does not take.
    pub fn build(
        self,
        app: &App,
        get: impl Fn(&mut App) -> Option<&mut TextEdit> + Clone + 'static,
        changed: impl Fn(&mut App) + 'static,
        keys: impl Fn(&mut App, &KeyEvent, &mut Tx) -> bool + 'static,
    ) -> El {
        let Self { key, edit, area, scope, above } = self;
        let mut area = area.on_edit_opt(get.clone());
        let Some(scope) = scope else {
            return area.on_key_preview(keys).build(&app.kit).key(key);
        };
        let trigger = open(app, &key, &scope, edit).filter(|_| edit.focused);
        let picker = Rc::new(Picker { key: key.clone(), scope, get, changed });
        if let Some(trigger) = trigger {
            load(app, &key, &picker.scope, &trigger);
            let shown = shown(app, &picker.scope, &trigger);
            let lit = state(app).lit(&trigger, shown.offers.len());
            area = area.active_descendant(shown.offers.get(lit).map(|offer| option(&key, offer)));
            let list = picker.list(app, &trigger, &shown, lit);
            let place = if above { Placement::TopStart } else { Placement::BottomStart };
            t3_ui::float_beside(app, &key, place, list);
        } else {
            state(app).cancel(&key);
        }
        area.on_key_preview(move |app: &mut App, event: &KeyEvent, tx: &mut Tx| {
            picker.on_key(app, event, tx) || keys(app, event, tx)
        })
        .build(&app.kit)
        .key(key.clone())
        .on_unmount(move |app: &mut App, _: &mut Tx| state(app).cancel(&key))
    }
}

/// The key of a row, for screen readers to follow.
fn option(field: &str, offer: &Offer) -> String {
    format!("{field}-suggestion-{}", offer.token())
}

impl<Get, Changed> Picker<Get, Changed>
where
    Get: Fn(&mut App) -> Option<&mut TextEdit> + 'static,
    Changed: Fn(&mut App) + 'static,
{
    fn trigger(&self, app: &mut App) -> Option<Trigger> {
        let edit = (self.get)(app)?.clone();
        open(app, &self.key, &self.scope, &edit)
    }

    fn on_key(&self, app: &mut App, event: &KeyEvent, tx: &mut Tx) -> bool {
        if !matches!(event.key, Key::Escape | Key::Up | Key::Down | Key::Enter | Key::Tab) {
            return false;
        }
        let Some(trigger) = self.trigger(app) else { return false };
        if event.key == Key::Escape {
            self.put_away(app, trigger.range.start);
            tx.animated();
            return true;
        }
        let offers = shown(app, &self.scope, &trigger).offers;
        let mods = event.mods;
        if offers.is_empty() || mods.shift || mods.cmd || mods.ctrl || mods.alt {
            return false;
        }
        let (lit, count) = (state(app).lit(&trigger, offers.len()), offers.len());
        match event.key {
            Key::Up => self.light(app, &trigger, (lit + count - 1) % count),
            Key::Down => self.light(app, &trigger, (lit + 1) % count),
            _ => self.take(app, &trigger, &offers[lit].token()),
        }
        tx.instant();
        true
    }

    fn light(&self, app: &mut App, trigger: &Trigger, row: usize) {
        app.get_mut::<Suggestions>().lit = (trigger.typed(), row);
    }

    fn put_away(&self, app: &mut App, start: usize) {
        let Some(text) = (self.get)(app).map(|edit| edit.text.clone()) else { return };
        app.get_mut::<Suggestions>().dismissed = Some((self.key.clone(), text, start));
    }

    fn take(&self, app: &mut App, trigger: &Trigger, token: &str) {
        if self.trigger(app).as_ref() != Some(trigger) {
            return;
        }
        let Some(edit) = (self.get)(app) else { return };
        let (words, past) = trigger::insertion(&edit.text, trigger, token);
        edit.set_selection(trigger.range.start, trigger.range.end);
        edit.insert(&words);
        edit.set_caret(trigger.range.start + words.len() + past);
        // Before a closing mark the caret stays at the name, which would open the list again.
        self.put_away(app, trigger.range.start);
        (self.changed)(app);
    }

    fn list(self: &Rc<Self>, app: &App, trigger: &Trigger, shown: &Shown, lit: usize) -> El {
        let person = trigger.sigil == '@';
        let say = |of_person: &str, of_reference: &str| {
            t(app, if person { of_person } else { of_reference }, &[])
        };
        let list = col()
            .key(format!("{}-suggestions", self.key))
            .w(if person { 256.0 } else { 320.0 })
            .padding(4.0)
            .preserve_focus_on_press(true);
        if shown.offers.is_empty() {
            let words = if shown.waiting {
                say("Searching users...", "Searching...")
            } else if shown.failed {
                say("Couldn't search users on the host", "Couldn't search the host")
            } else {
                say("No matching users", "No matching issues or change requests")
            };
            let words = text(words).font(font::SMALL).color(app.colors.text_muted).truncate();
            return list.child(row().w_full().h(ROW).px(8.0).items_center().child(words.shrink()));
        }
        let rows = shown.offers.iter().enumerate().map(|(index, offer)| {
            let (picker, of) = (self.clone(), trigger.clone());
            let (pointed, token) = (self.clone(), offer.token());
            let over = trigger.clone();
            let is_lit = index == lit;
            el().key(option(&self.key, offer))
                .w_full()
                .h(ROW)
                .px(8.0)
                .radius(8.0)
                .fill(if is_lit { app.colors.accent_soft() } else { rune::Color::TRANSPARENT })
                .role("option")
                .label(token.clone())
                .a11y_selected(is_lit)
                .child(line(app, offer))
                // Moving, not hovering: a list that opens under a still pointer keeps its first row.
                .on_pointer_move(move |app: &mut App, _| pointed.light(app, &over, index))
                .on_press(move |app: &mut App, tx: &mut Tx| {
                    picker.take(app, &of, &token);
                    tx.instant();
                })
                .focusable(false)
        });
        list.role("listbox")
            .label(say("Mention a user", "Reference an issue or change request"))
            .children(rows)
    }
}

fn line(app: &App, offer: &Offer) -> El {
    let c = &app.colors;
    let name = |words: &str| text(words.to_owned()).font(font::SMALL_MEDIUM).color(c.text);
    let about = |words: &str| {
        text(words.to_owned()).font(font::SMALL).color(c.text_muted).truncate().shrink().min_w(0.0)
    };
    let line = row().w_full().h_full().gap(8.0).items_center();
    match offer {
        Offer::Person(person) => {
            let face = t3_images::person(app, &person.login, person.avatar_url.as_deref(), 20.0);
            let full =
                person.name.as_deref().filter(|name| !name.is_empty() && *name != person.login);
            line.child(face)
                .child(name(&person.login).truncate().max_w_frac(0.7))
                .children(full.map(about))
        }
        Offer::Reference(reference) => {
            let (mark, color) = match (&*reference.kind, &*reference.state) {
                ("change-request", state) => t3_ui::pull_request_mark(app, state),
                (_, "open") => (Icon::CircleDot, t3_ui::open_color(c)),
                _ => (Icon::CircleCheck, t3_ui::pull_request_mark(app, "merged").1),
            };
            line.child(icon(mark, 16.0).color(color))
                .child(name(&reference.reference).nowrap())
                .child(about(&reference.title))
        }
    }
}

#[cfg(test)]
mod tests;
