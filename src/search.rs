//! The first search of a research turn, written by the turn's own model. The message's own words were
//! the query before, and found dictionary pages for "what happened nyc yesterday" and the Beatles for
//! "what is the yesterday news" (Nexy Cloud, 8 Dec 2026).

use crate::App;
use crate::agent::{Input, Turn};
use crate::bots::Bot;
use crate::model::{RawCall, Req};
use crate::tools::{self, Tool};
use serde_json::{Value, json};

const WRITE_SEARCH: &str = "You write web searches. Today is {today}.\n\
Read the user's latest message, and the conversation before it when the message refers back to it, and write the one \
web search that best finds what they want: the names, places and topics they mean, in the words a news site or \
reference page would use. Leave out words about time (today, yesterday, latest, a date) when \"recent\" says it.\n\
\"recent\" is how new the results must be: \"day\" for today or right now, \"week\" for yesterday, this week or the \
latest news, \"month\" or \"year\" for longer, \"any\" when age does not matter.\n\
Reply with one JSON object and nothing else: {\"query\": \"...\", \"recent\": \"day\"}";
const WRITE_SEARCH_TURNS: usize = 4;
const WRITE_SEARCH_CHARS: usize = 600;

/// The search to run before the first answer, written by the turn's own model. None when the call fails or
/// its reply is not a search, and the turn searches on the message itself, as it did before.
pub fn write(app: &App, input: &Input, msgs: &[Value], turn: &mut Turn) -> Option<RawCall> {
    let before: Vec<String> = msgs[1..msgs.len().saturating_sub(1)]
        .iter()
        .rev()
        .take(WRITE_SEARCH_TURNS)
        .rev()
        .map(|m| {
            let text: String = m["content"]
                .as_str()
                .unwrap_or("")
                .chars()
                .take(WRITE_SEARCH_CHARS)
                .collect();
            format!("{}: {text}", m["role"].as_str().unwrap_or("user"))
        })
        .collect();
    let mut ask = String::new();
    if !before.is_empty() {
        ask.push_str("Conversation so far:\n");
        ask.push_str(&before.join("\n"));
        ask.push_str("\n\n");
    }
    ask.push_str("Latest message:\n");
    ask.push_str(input.text);
    let messages = [
        json!({"role": "system", "content": WRITE_SEARCH.replace("{today}", &crate::scheduler::today(&input.tz))}),
        json!({"role": "user", "content": ask}),
    ];
    let reply = {
        let _slot = app.gate.acquire(input.owner);
        app.backend.chat(&Req {
            messages: &messages,
            tools: None,
            schema: None,
            max_tokens: 400,
            on_text: None,
            upstream: input.upstream,
        })
    };
    match reply {
        Ok(rep) => {
            turn.prompt_tokens += rep.prompt_tokens;
            turn.completion_tokens += rep.completion_tokens;
            let call = tools::written_search(&rep.content);
            if call.is_none() {
                eprintln!(
                    "search not written by the model: {}",
                    rep.content.chars().take(120).collect::<String>()
                );
            }
            call
        }
        Err(e) => {
            eprintln!("search not written by the model: {e}");
            None
        }
    }
}

/// The calls a turn starts with: the search the model wrote when the turn searches first, else what
/// the message alone gives (its links to read, or itself as the search when the model wrote none).
pub fn first(
    app: &App,
    bot: &Bot,
    input: &Input,
    offered: &[&Tool],
    msgs: &[Value],
    turn: &mut Turn,
) -> Vec<RawCall> {
    let research = input.research.unwrap_or(bot.search_first);
    let written = if tools::searches_first(input.text, offered, research) {
        write(app, input, msgs, turn)
    } else {
        None
    };
    match written {
        Some(c) => vec![c],
        None => tools::plan(input.text, offered, research),
    }
}
