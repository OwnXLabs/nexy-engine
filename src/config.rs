use std::path::PathBuf;

#[derive(Clone, Debug)]
pub struct Config {
    pub host: String,
    pub port: u16,
    pub model_url: String,
    pub model: String,
    pub model_key: Option<String>,
    /// other model names a turn may ask for (NEXY_ENGINE_MODEL_ALT, comma separated), e.g. a route
    /// the owner opted into; anything else is refused
    pub model_alt: Vec<String>,
    pub searxng_url: Option<String>,
    pub data_dir: PathBuf,
    pub packs_dir: PathBuf,
    pub slots: usize,
    pub api_key: Option<String>,
    pub caps_file: Option<PathBuf>,
    /// NEXY_ENGINE_PROBE=off: never send the model test requests (a metered model counts each one);
    /// its abilities come from NEXY_ENGINE_CAPS_FILE, or NEXY_ENGINE_THINK_OFF and NEXY_ENGINE_TOOLS
    pub probe: bool,
    pub think_off: Option<String>,
    pub tools: Option<String>,
    /// extra Host names a keyless engine answers to, from NEXY_ENGINE_HOSTS (comma separated)
    pub hosts: Vec<String>,
    /// NEXY_ENGINE_CLOCK=off: scheduled routines are started by the host (POST /api/jobs/{id}/run with
    /// {"due": true}), never by this engine's own clock
    pub clock: bool,
    /// routines one person may keep, and the fewest minutes between runs of a new one
    pub max_routines: Option<i64>,
    pub routine_gap_mins: Option<i64>,
}

fn var(k: &str) -> Option<String> {
    std::env::var(k).ok().filter(|v| !v.trim().is_empty())
}

fn off(k: &str) -> bool {
    var(k).is_some_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "off" | "0" | "false" | "no"
        )
    })
}

fn number(k: &str) -> Option<i64> {
    let v = var(k)?;
    let n = v.trim().parse().ok().filter(|n| *n >= 0);
    if n.is_none() {
        eprintln!("{k}={v}: not a number, ignored");
    }
    n
}

impl Config {
    pub fn from_env() -> Self {
        Config {
            host: var("NEXY_ENGINE_HOST").unwrap_or_else(|| "127.0.0.1".into()),
            port: var("NEXY_ENGINE_PORT")
                .and_then(|v| v.parse().ok())
                .unwrap_or(8650),
            model_url: var("NEXY_ENGINE_MODEL_URL")
                .unwrap_or_else(|| "http://127.0.0.1:11434".into())
                .trim_end_matches('/')
                .to_string(),
            model: var("NEXY_ENGINE_MODEL").unwrap_or_else(|| "qwen3.6:35b-a3b".into()),
            model_key: var("NEXY_ENGINE_MODEL_KEY"),
            model_alt: var("NEXY_ENGINE_MODEL_ALT")
                .map(|v| {
                    v.split(',')
                        .map(|m| m.trim().to_string())
                        .filter(|m| !m.is_empty())
                        .collect()
                })
                .unwrap_or_default(),
            searxng_url: var("NEXY_ENGINE_SEARXNG_URL")
                .map(|u| u.trim_end_matches('/').to_string()),
            data_dir: var("NEXY_ENGINE_DATA")
                .unwrap_or_else(|| "data".into())
                .into(),
            packs_dir: var("NEXY_ENGINE_PACKS")
                .unwrap_or_else(|| "packs".into())
                .into(),
            slots: var("NEXY_ENGINE_SLOTS")
                .and_then(|v| v.parse().ok())
                .unwrap_or(2)
                .max(1),
            api_key: var("NEXY_ENGINE_KEY"),
            caps_file: var("NEXY_ENGINE_CAPS_FILE").map(PathBuf::from),
            probe: !off("NEXY_ENGINE_PROBE"),
            clock: !off("NEXY_ENGINE_CLOCK"),
            max_routines: number("NEXY_ENGINE_MAX_ROUTINES"),
            routine_gap_mins: number("NEXY_ENGINE_ROUTINE_GAP_MINS"),
            think_off: var("NEXY_ENGINE_THINK_OFF"),
            tools: var("NEXY_ENGINE_TOOLS"),
            hosts: var("NEXY_ENGINE_HOSTS")
                .map(|v| {
                    v.split(',')
                        .map(|h| h.trim().to_ascii_lowercase())
                        .filter(|h| !h.is_empty())
                        .collect()
                })
                .unwrap_or_default(),
        }
    }
}
