//! Tagging a bot with `@` in a thread. The bot hears of it from its own call; the message itself
//! only ever reaches the thread's agent.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use rune::Tx;
use serde_json::{Value, json};
use t3_core::{App, EnvironmentId, ThreadRef};
use t3_prefs::t;
use t3_ui::{Toast, toast};

use super::Sent;
use crate::{Composer, tokens};

/// What a message asks of the bots it names.
struct Plan<'a> {
    /// It starts with a bot, so it is for the bots alone.
    bots_only: bool,
    /// The message as the bots read it, each chip as `@Name`.
    text: String,
    /// Their records, one for each.
    bots: Vec<&'a Value>,
}

fn plan<'a>(prompt: &str, context: Option<&'a Value>) -> Option<Plan<'a>> {
    let records = context?["records"].as_array()?;
    let mut plan = Plan { bots_only: false, text: String::new(), bots: Vec::new() };
    for (index, line) in prompt.split('\n').enumerate() {
        if index > 0 {
            plan.text.push('\n');
        }
        let mut copied = 0;
        for token in tokens::find(line, false) {
            let id = tokens::context_id(&line[token.range.clone()]);
            let bot =
                records.iter().find(|it| it["kind"] == "bot" && it["contextId"].as_str() == id);
            let Some(bot) = bot else { continue };
            plan.bots_only |= index == 0 && token.range.start == 0;
            plan.text.push_str(&line[copied..token.range.start]);
            plan.text.push('@');
            plan.text.push_str(&token.label);
            copied = token.range.end;
            if !plan.bots.contains(&bot) {
                plan.bots.push(bot);
            }
        }
        plan.text.push_str(&line[copied..]);
    }
    (!plan.bots.is_empty()).then_some(plan)
}

/// Where a tag goes and what it says: the thread's machine for a bot there or one it links to,
/// else the bot's own machine, which reaches the thread over its link.
fn request(bot: &Value, thread: &ThreadRef, text: &str) -> (EnvironmentId, Value) {
    let home = bot["environmentId"].as_str().unwrap_or(&thread.environment);
    let mut named = json!({ "name": bot["label"], "id": bot["botId"] });
    let mut input = json!({ "threadId": thread.thread, "text": text });
    let mut to = thread.environment.clone();
    if home != &*thread.environment {
        if bot["viaLink"] == true {
            named["environmentId"] = home.into();
        } else {
            input["threadEnvironmentId"] = json!(thread.environment);
            to = home.into();
        }
    }
    input["bot"] = named;
    (to, input)
}

/// Tells the bots a message names. True when it is for them alone and the agent must not get it:
/// then it comes back to the composer if no bot could be reached.
pub(super) fn tag(app: &mut App, tx: &mut Tx, thread: &ThreadRef, sent: &Sent) -> bool {
    let Some(plan) = plan(&sent.prompt, sent.context.as_deref()) else { return false };
    // A saved draft may name a bot that this session can no longer reach.
    let can_tag = |bot: &&Value| {
        let home = bot["environmentId"].as_str().unwrap_or(&thread.environment);
        t3_composer_menus::can_tag_bot(app, home, bot["viaLink"] == true)
    };
    if !t3_composer_menus::can_tag_bot(app, &thread.environment, false)
        || !plan.bots.iter().all(can_tag)
    {
        sent.clone().give_back(app, tx, thread, t(app, "Could not reach your bot", &[]));
        return true;
    }
    let records = sent.context.iter().filter_map(|it| it["records"].as_array()).flatten();
    // Files and other context are for the agent, who has to see them.
    let only_text = sent.attachments.is_empty()
        && records.into_iter().all(|it| it["kind"] == "bot" || it["kind"] == "environment");
    let bots_only = plan.bots_only && only_text;
    if bots_only {
        // The agent's fresh start waits for the next message to it.
        app.get_mut::<Composer>().draft_mut(thread).fresh = sent.fresh;
        tx.animated();
    }
    let unreached = Arc::new(AtomicUsize::new(0));
    let count = plan.bots.len();
    for bot in &plan.bots {
        let (environment, input) = request(bot, thread, &plan.text);
        let unreached = unreached.clone();
        let back = bots_only.then(|| (sent.clone(), thread.clone()));
        app.call(&environment, "bots.tag", input, move |app, tx, result| {
            let Err(error) = result else { return };
            let title = t(app, "Could not reach your bot", &[]);
            toast(app, tx, Toast::error(title.clone()).description(error.to_string()));
            let none = unreached.fetch_add(1, Ordering::Relaxed) + 1 == count;
            if let Some((sent, thread)) = back.filter(|_| none) {
                sent.give_back(app, tx, &thread, title);
            }
        });
    }
    bots_only
}

#[cfg(test)]
mod tests {
    use super::*;

    const CHIP: &str = "[Pixel](t3-context://v1/bot/bot_1)";

    fn context(fields: Value) -> Value {
        let mut record = json!({
            "kind": "bot", "contextId": "bot_1", "label": "Pixel",
            "environmentId": "desktop", "botId": "pixel",
        });
        record.as_object_mut().unwrap().extend(fields.as_object().unwrap().clone());
        json!({ "version": 1, "records": [record] })
    }

    #[test]
    fn a_message_that_starts_with_a_bot_is_the_bots_alone() {
        let context = context(json!({}));
        let read = |prompt: &str| {
            plan(prompt, Some(&context)).map(|it| (it.bots_only, it.text, it.bots.len()))
        };
        assert_eq!(
            read(&format!("{CHIP} why?\nAsk {CHIP}, too")),
            Some((true, "@Pixel why?\nAsk @Pixel, too".into(), 1))
        );
        let later = Some((false, "Fix it, and\n@Pixel watch".into(), 1));
        assert_eq!(read(&format!("Fix it, and\n{CHIP} watch")), later);
        assert_eq!(read("@Pixel plain text"), None);
        assert!(plan(CHIP, None).is_none());
    }

    #[test]
    fn a_tag_goes_to_the_machine_that_reaches_both() {
        let thread = ThreadRef { environment: "desktop".into(), thread: "t".into() };
        let ask = |fields: Value| {
            let context = context(fields);
            request(&context["records"][0], &thread, "hi")
        };
        let (to, input) = ask(json!({}));
        let named = json!({ "name": "Pixel", "id": "pixel" });
        assert_eq!(
            (&*to, input),
            ("desktop", json!({ "threadId": "t", "text": "hi", "bot": named }))
        );
        let (to, input) = ask(json!({ "environmentId": "vps", "viaLink": true }));
        assert_eq!((&*to, &input["bot"]["environmentId"]), ("desktop", &json!("vps")));
        let (to, input) = ask(json!({ "environmentId": "vps" }));
        assert_eq!((&*to, &input["threadEnvironmentId"]), ("vps", &json!("desktop")));
        assert_eq!(input["bot"], named);
    }
}
