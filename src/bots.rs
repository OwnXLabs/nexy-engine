use serde::Deserialize;
use std::collections::HashMap;
use std::path::Path;

#[derive(Deserialize, Clone, Debug)]
pub struct Bot {
    pub name: String,
    #[serde(default)]
    pub persona: String,
    #[serde(default)]
    pub persona_file: Option<String>,
    #[serde(default)]
    pub tools: Vec<String>,
    #[serde(default = "default_steps")]
    pub max_steps: usize,
    #[serde(default = "default_tokens")]
    pub max_tokens: u32,
    #[serde(default = "default_secs")]
    pub max_secs: u64,
    #[serde(default)]
    pub search_first: bool,
    /// The tool whose success ends the turn, with no model call after it. The builder's job is done when its page
    /// is saved; asked again, it wrote the whole page a second time in 12 of 15 builds and then one more call
    /// only to say so: twice the paid output and twice the wait (Nexy Cloud, 9 Dec 2026).
    #[serde(default)]
    pub done_after: Option<String>,
    /// How many times that tool is run before the turn ends there (1 unless set). The builder's second write
    /// corrects its first: ending after the first left two games in six throwing an error when run, where
    /// none had in the three days before (Nexy Cloud, 9 Dec 2026). With 2, only the closing call is saved.
    #[serde(default = "one")]
    pub done_after_times: usize,
}

fn one() -> usize {
    1
}

/// The turn's last words when the tool named in `done_after` has just succeeded; None to go on.
pub fn done(bot: &Bot, ran: &[String], results: &[(String, &crate::model::RawCall, String)]) -> Option<String> {
    let t = bot.done_after.as_deref()?;
    if ran.iter().filter(|n| n.as_str() == t).count() < bot.done_after_times {
        return None;
    }
    results
        .iter()
        .find(|(_, c, out)| c.name == t && out.starts_with("wrote "))
        .map(|(_, _, out)| format!("Done: {out}."))
}

fn default_secs() -> u64 {
    600
}

fn default_steps() -> usize {
    6
}
fn default_tokens() -> u32 {
    1024
}

/// End the turn here with these words: kept in the session, sent to whoever is listening, and returned.
pub fn end(
    store: &crate::store::Store,
    stream: &crate::protocol::Stream,
    session: &str,
    text: String,
    mut turn: crate::agent::Turn,
) -> Result<crate::agent::Turn, String> {
    store.append(session, "assistant", &text, None).map_err(|e| e.to_string())?;
    stream.answer(&text);
    turn.reply = text;
    Ok(turn)
}

#[derive(Clone, Copy, Debug)]
#[repr(C)]
pub struct IdleRec {
    pub id: u32,
    pub flags: u32,
    pub wake_at: u64,
    pub cursor: u64,
}

pub fn load(dir: &Path) -> Result<HashMap<String, Bot>, String> {
    let mut bots = HashMap::new();
    let rd = std::fs::read_dir(dir)
        .map_err(|e| format!("cannot read packs at {}: {e}", dir.display()))?;
    for e in rd.flatten() {
        let p = e.path();
        if p.extension().and_then(|x| x.to_str()) != Some("toml")
            || p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with('.'))
        {
            continue;
        }
        let text = std::fs::read_to_string(&p).map_err(|e| format!("{}: {e}", p.display()))?;
        let mut b: Bot = toml::from_str(&text).map_err(|e| format!("{}: {e}", p.display()))?;
        if let Some(f) = &b.persona_file {
            b.persona = std::fs::read_to_string(dir.join(f))
                .map_err(|e| format!("{}: {e}", dir.join(f).display()))?;
        }
        for t in &b.tools {
            if crate::tools::find(t).is_none() {
                return Err(format!("{}: unknown tool \"{t}\"", p.display()));
            }
        }
        if b.tools.len() > 8 {
            return Err(format!("{}: at most 8 tools per bot", p.display()));
        }
        bots.insert(b.name.clone(), b);
    }
    if bots.is_empty() {
        return Err(format!("no bots in {}", dir.display()));
    }
    Ok(bots)
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_bot_is_done_when_its_named_tool_has_succeeded_and_only_then() {
        let call = |name: &str| crate::model::RawCall { name: name.into(), args: serde_json::json!({}) };
        let mut b: Bot = toml::from_str("name = \"builder\"\ntools = [\"write_file\"]\ndone_after = \"write_file\"").unwrap();
        let (w, r) = (call("write_file"), call("read_page"));
        let (once, twice): (Vec<String>, Vec<String>) = (vec!["write_file".into()], vec!["write_file".into(), "write_file".into()]);
        assert_eq!(done(&b, &once, &[("s0c0".into(), &w, "wrote index.html".into())]).as_deref(), Some("Done: wrote index.html."));
        assert_eq!(done(&b, &once, &[("s0c0".into(), &w, "could not write: path outside the workspace".into())]), None);
        assert_eq!(done(&b, &once, &[("s0c0".into(), &r, "wrote nothing".into())]), None);
        // the builder's second write is its correction: the turn ends after that one
        b.done_after_times = 2;
        assert_eq!(done(&b, &once, &[("s0c0".into(), &w, "wrote index.html".into())]), None);
        assert_eq!(done(&b, &twice, &[("s1c0".into(), &w, "wrote index.html".into())]).as_deref(), Some("Done: wrote index.html."));
        b.done_after = None;
        assert_eq!(done(&b, &twice, &[("s0c0".into(), &w, "wrote index.html".into())]), None);
    }

    use super::*;

    #[test]
    fn idle_record_fits_the_budget() {
        assert!(std::mem::size_of::<IdleRec>() <= 256);
        assert_eq!(std::mem::size_of::<IdleRec>(), 24);
    }
}
