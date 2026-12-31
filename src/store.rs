use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use std::path::Path;
use std::sync::Mutex;

pub struct Store {
    db: Mutex<Connection>,
    /// routines one person may keep, waiting ones included
    pub max_routines: i64,
    /// minutes between two runs of a new routine, at least
    pub routine_gap_mins: i64,
}

#[derive(Serialize, Clone, Debug)]
pub struct Msg {
    pub role: String,
    pub content: String,
    pub tool_name: Option<String>,
    pub timestamp: i64,
}

#[derive(Serialize, Clone, Debug)]
pub struct SessionMeta {
    pub id: String,
    pub user: String,
    pub bot: String,
    pub title: String,
    pub source: String,
    pub started_at: i64,
    pub message_count: i64,
}

#[derive(Serialize, Clone, Debug)]
pub struct Job {
    pub id: i64,
    pub user: String,
    pub bot: String,
    pub name: String,
    pub schedule: String,
    pub prompt: String,
    pub enabled: bool,
    pub next_run_at: Option<i64>,
    pub last_run_at: Option<i64>,
    pub last_status: Option<String>,
    /// "active", or "pending" until the owner confirms it
    pub status: String,
    /// outside content that was in context when it was made, if any
    pub origin: Option<String>,
    /// the owner's zone (IANA name) its clock times are read in; "UTC" for jobs made before zones
    pub tz: String,
    /// runs when this event arrives instead of on a schedule, such as "mail from=a@example.com"
    pub trigger: Option<String>,
}

/// What an event may do with one routine.
#[derive(Debug, PartialEq)]
pub enum Claim {
    Run,
    /// this event already ran this routine
    Duplicate,
    /// over a limit: seconds until it would run
    Limited(i64),
}

/// How long event ids are kept to catch repeats.
const EVENTS_KEPT_SECS: i64 = 30 * 86_400;

pub const PENDING: &str = "pending";

/// Routines one user may keep, pending ones included.
pub const MAX_JOBS_PER_USER: i64 = 50;
/// Routines one bot may hold across all users: user ids are the caller's to choose.
pub const MAX_JOBS_PER_BOT: i64 = 200;

#[derive(Debug)]
pub enum JobError {
    Full(String),
    Db(rusqlite::Error),
}

impl std::fmt::Display for JobError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            JobError::Full(m) => f.write_str(m),
            JobError::Db(e) => write!(f, "{e}"),
        }
    }
}

impl From<rusqlite::Error> for JobError {
    fn from(e: rusqlite::Error) -> Self {
        JobError::Db(e)
    }
}

/// The source of a conversation that is forgotten as soon as its turn ends (x-nexy-keep: no).
pub const ONCE: &str = "once";
pub const DEFAULT_USER: &str = "owner";
const USER_COL: &str = "TEXT NOT NULL DEFAULT 'owner'";

pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub fn utc_at(s: i64) -> String {
    let (days, rem) = (s.div_euclid(86_400), s.rem_euclid(86_400));
    let (y, m, d) = civil(days);
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02} UTC",
        rem / 3600,
        rem % 3600 / 60
    )
}

pub fn civil(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

impl Store {
    pub fn open(path: &Path) -> rusqlite::Result<Self> {
        let db = Connection::open(path)?;
        db.execute_batch(
            "PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA cache_size=-2000; PRAGMA secure_delete=ON;
             CREATE TABLE IF NOT EXISTS sessions(id TEXT PRIMARY KEY, bot TEXT NOT NULL, title TEXT NOT NULL,
               source TEXT NOT NULL, started_at INTEGER NOT NULL);
             CREATE TABLE IF NOT EXISTS messages(session_id TEXT NOT NULL, seq INTEGER NOT NULL, role TEXT NOT NULL,
               content TEXT NOT NULL, tool_name TEXT, ts INTEGER NOT NULL, PRIMARY KEY(session_id, seq)) WITHOUT ROWID;
             CREATE TABLE IF NOT EXISTS memory(id INTEGER PRIMARY KEY, bot TEXT NOT NULL, text TEXT NOT NULL, ts INTEGER NOT NULL);
             CREATE TABLE IF NOT EXISTS jobs(id INTEGER PRIMARY KEY, bot TEXT NOT NULL, name TEXT NOT NULL, schedule TEXT NOT NULL,
               prompt TEXT NOT NULL, enabled INTEGER NOT NULL DEFAULT 1, next_run_at INTEGER, last_run_at INTEGER, last_status TEXT);
             CREATE TABLE IF NOT EXISTS event_runs(job_id INTEGER NOT NULL, user TEXT NOT NULL, source TEXT NOT NULL,
               event_id TEXT NOT NULL, at INTEGER NOT NULL, PRIMARY KEY(job_id, source, event_id)) WITHOUT ROWID;
             CREATE INDEX IF NOT EXISTS event_runs_user ON event_runs(user, at);",
        )?;
        for (table, column, ddl) in [
            ("sessions", "user", USER_COL),
            ("memory", "user", USER_COL),
            ("jobs", "user", USER_COL),
            ("jobs", "status", "TEXT NOT NULL DEFAULT 'active'"),
            ("jobs", "origin", "TEXT"),
            ("jobs", "tz", "TEXT NOT NULL DEFAULT 'UTC'"),
            ("jobs", "trigger", "TEXT"),
            // when it was made; NULL for jobs made before this column
            ("jobs", "created_at", "INTEGER"),
        ] {
            let has: bool = db
                .prepare(&format!(
                    "SELECT 1 FROM pragma_table_info('{table}') WHERE name = '{column}'"
                ))?
                .exists([])?;
            if !has {
                db.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {column} {ddl}"))?;
            }
        }
        // turns not to be kept that a crash cut short (see ONCE)
        db.execute(
            "DELETE FROM messages WHERE session_id IN (SELECT id FROM sessions WHERE source = ?1)",
            params![ONCE],
        )?;
        db.execute("DELETE FROM sessions WHERE source = ?1", params![ONCE])?;
        Ok(Store {
            db: Mutex::new(db),
            max_routines: MAX_JOBS_PER_USER,
            routine_gap_mins: crate::scheduler::MIN_GAP_MINS,
        })
    }

    pub fn ensure_session(
        &self,
        user: &str,
        id: &str,
        bot: &str,
        title: &str,
        source: &str,
    ) -> rusqlite::Result<()> {
        self.db.lock().unwrap().execute(
            "INSERT OR IGNORE INTO sessions(id, user, bot, title, source, started_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![id, user, bot, title, source, now()],
        )?;
        Ok(())
    }

    pub fn session_user(&self, id: &str) -> rusqlite::Result<Option<String>> {
        self.db
            .lock()
            .unwrap()
            .query_row(
                "SELECT user FROM sessions WHERE id = ?1",
                params![id],
                |r| r.get(0),
            )
            .optional()
    }

    /// Adds to a conversation that is there: one forgotten while its turn still ran stays forgotten.
    pub fn append(
        &self,
        session: &str,
        role: &str,
        content: &str,
        tool_name: Option<&str>,
    ) -> rusqlite::Result<()> {
        self.db.lock().unwrap().execute(
            "INSERT INTO messages(session_id, seq, role, content, tool_name, ts)
             SELECT ?1, (SELECT COALESCE(MAX(seq), 0) + 1 FROM messages WHERE session_id = ?1), ?2, ?3, ?4, ?5
             WHERE EXISTS (SELECT 1 FROM sessions WHERE id = ?1)",
            params![session, role, content, tool_name, now()],
        )?;
        Ok(())
    }

    pub fn messages(&self, session: &str, limit: usize) -> rusqlite::Result<Vec<Msg>> {
        let db = self.db.lock().unwrap();
        let mut st = db.prepare(
            "SELECT role, content, tool_name, ts FROM
               (SELECT * FROM messages WHERE session_id = ?1 ORDER BY seq DESC LIMIT ?2) ORDER BY seq",
        )?;
        let rows = st.query_map(params![session, limit as i64], |r| {
            Ok(Msg {
                role: r.get(0)?,
                content: r.get(1)?,
                tool_name: r.get(2)?,
                timestamp: r.get(3)?,
            })
        })?;
        rows.collect()
    }

    pub fn sessions(&self, user: &str, limit: usize) -> rusqlite::Result<Vec<SessionMeta>> {
        let db = self.db.lock().unwrap();
        let mut st = db.prepare(
            "SELECT s.id, s.user, s.bot, s.title, s.source, s.started_at, (SELECT COUNT(*) FROM messages m WHERE m.session_id = s.id)
             FROM sessions s WHERE s.user = ?1 ORDER BY s.started_at DESC LIMIT ?2",
        )?;
        let rows = st.query_map(params![user, limit as i64], |r| {
            Ok(SessionMeta {
                id: r.get(0)?,
                user: r.get(1)?,
                bot: r.get(2)?,
                title: r.get(3)?,
                source: r.get(4)?,
                started_at: r.get(5)?,
                message_count: r.get(6)?,
            })
        })?;
        rows.collect()
    }

    pub fn delete_session(&self, user: &str, id: &str) -> rusqlite::Result<usize> {
        let db = self.db.lock().unwrap();
        let n = db.execute(
            "DELETE FROM sessions WHERE id = ?1 AND user = ?2",
            params![id, user],
        )?;
        if n > 0 {
            db.execute("DELETE FROM messages WHERE session_id = ?1", params![id])?;
            // the write-ahead file still holds the words until it is emptied
            db.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))?;
        }
        Ok(n)
    }

    pub fn remember(&self, user: &str, bot: &str, text: &str) -> rusqlite::Result<()> {
        self.db.lock().unwrap().execute(
            "INSERT INTO memory(user, bot, text, ts) VALUES (?1, ?2, ?3, ?4)",
            params![user, bot, text, now()],
        )?;
        Ok(())
    }

    pub fn recall(
        &self,
        user: &str,
        bot: &str,
        query: &str,
        limit: usize,
    ) -> rusqlite::Result<Vec<String>> {
        let db = self.db.lock().unwrap();
        let words: Vec<String> = query
            .split_whitespace()
            .filter(|w| w.len() > 2)
            .map(|w| format!("%{}%", w.to_lowercase()))
            .collect();
        let mut out = Vec::new();
        let mut st = db.prepare(
            "SELECT text FROM memory WHERE user = ?1 AND bot = ?2 ORDER BY id DESC LIMIT 500",
        )?;
        for t in st.query_map(params![user, bot], |r| r.get::<_, String>(0))? {
            let t = t?;
            let low = t.to_lowercase();
            if words.is_empty() || words.iter().any(|w| low.contains(w.trim_matches('%'))) {
                out.push(t);
                if out.len() >= limit {
                    break;
                }
            }
        }
        Ok(out)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn add_job(
        &self,
        user: &str,
        bot: &str,
        name: &str,
        schedule: &str,
        tz: &str,
        prompt: &str,
        next: Option<i64>,
    ) -> Result<i64, JobError> {
        self.insert_job(user, bot, name, schedule, tz, prompt, next, None, None)
    }

    /// Saved but not scheduled: no next run until the owner confirms it.
    #[allow(clippy::too_many_arguments)]
    pub fn add_pending_job(
        &self,
        user: &str,
        bot: &str,
        name: &str,
        schedule: &str,
        tz: &str,
        prompt: &str,
        origin: &str,
    ) -> Result<i64, JobError> {
        self.insert_job(
            user,
            bot,
            name,
            schedule,
            tz,
            prompt,
            None,
            Some(origin),
            None,
        )
    }

    /// A routine an event starts. Never has a next run; pending until confirmed when `origin` is set.
    #[allow(clippy::too_many_arguments)]
    pub fn add_trigger_job(
        &self,
        user: &str,
        bot: &str,
        name: &str,
        trigger: &str,
        tz: &str,
        prompt: &str,
        origin: Option<&str>,
    ) -> Result<i64, JobError> {
        self.insert_job(user, bot, name, "", tz, prompt, None, origin, Some(trigger))
    }

    /// Counts and inserts under one lock, so parallel requests cannot pass the caps together.
    #[allow(clippy::too_many_arguments)]
    fn insert_job(
        &self,
        user: &str,
        bot: &str,
        name: &str,
        schedule: &str,
        tz: &str,
        prompt: &str,
        next: Option<i64>,
        origin: Option<&str>,
        trigger: Option<&str>,
    ) -> Result<i64, JobError> {
        let db = self.db.lock().unwrap();
        let count = |sql: &str, v: &str| db.query_row(sql, params![v], |r| r.get::<_, i64>(0));
        if count("SELECT COUNT(*) FROM jobs WHERE user = ?1", user)? >= self.max_routines {
            return Err(JobError::Full(format!(
                "routine limit reached ({}, waiting ones included): delete one first",
                self.max_routines
            )));
        }
        if count("SELECT COUNT(*) FROM jobs WHERE bot = ?1", bot)? >= MAX_JOBS_PER_BOT {
            return Err(JobError::Full(format!(
                "this bot holds its limit of {MAX_JOBS_PER_BOT} routines: delete one first"
            )));
        }
        let status = if origin.is_some() { PENDING } else { "active" };
        db.execute(
            "INSERT INTO jobs(user, bot, name, schedule, prompt, next_run_at, status, origin, tz, trigger, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![user, bot, name, schedule, prompt, next, status, origin, tz, trigger, now()],
        )?;
        Ok(db.last_insert_rowid())
    }

    /// This user's jobs made at or after `since` (unix seconds), oldest first.
    pub fn jobs_made_since(&self, user: &str, since: i64) -> rusqlite::Result<Vec<Job>> {
        let ids: Vec<i64> = {
            let db = self.db.lock().unwrap();
            let mut st = db.prepare("SELECT id FROM jobs WHERE user = ?1 AND created_at >= ?2")?;
            st.query_map(params![user, since], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?
        };
        Ok(self
            .jobs(Some(user))?
            .into_iter()
            .filter(|j| ids.contains(&j.id))
            .collect())
    }

    pub fn job(&self, user: &str, id: i64) -> rusqlite::Result<Option<Job>> {
        Ok(self.jobs(Some(user))?.into_iter().find(|j| j.id == id))
    }

    /// Owner only, through the API: a pending job becomes active with its first run, in the owner's zone.
    pub fn confirm_job(
        &self,
        user: &str,
        id: i64,
        next: Option<i64>,
        tz: &str,
    ) -> rusqlite::Result<usize> {
        self.db.lock().unwrap().execute(
            "UPDATE jobs SET status = 'active', next_run_at = ?3, tz = ?5 WHERE id = ?1 AND user = ?2 AND status = ?4",
            params![id, user, next, PENDING, tz],
        )
    }

    /// Owner only, through the API: pausing clears the next run; resuming sets the one given, so
    /// runs missed while paused are never made up. Pending routines are neither.
    pub fn set_enabled(
        &self,
        user: &str,
        id: i64,
        enabled: bool,
        next: Option<i64>,
    ) -> rusqlite::Result<usize> {
        self.db.lock().unwrap().execute(
            "UPDATE jobs SET enabled = ?3, next_run_at = ?4 WHERE id = ?1 AND user = ?2 AND status = 'active'",
            params![id, user, enabled as i64, next],
        )
    }

    /// Marks a run started, only while the routine is active and not paused: 0 means do not run it.
    pub fn start_job(&self, id: i64, next: Option<i64>) -> rusqlite::Result<usize> {
        self.db.lock().unwrap().execute(
            "UPDATE jobs SET last_run_at = ?2, last_status = 'running', next_run_at = ?3 WHERE id = ?1 AND status = 'active' AND enabled = 1",
            params![id, now(), next],
        )
    }

    /// Starts a run only if it is due, and moves the routine on to its next one in the same step: of two
    /// callers asking at once, one gets it.
    pub fn start_due(&self, id: i64, at: i64, next: Option<i64>) -> rusqlite::Result<usize> {
        self.db.lock().unwrap().execute(
            "UPDATE jobs SET last_run_at = ?2, last_status = 'running', next_run_at = ?3
             WHERE id = ?1 AND status = 'active' AND enabled = 1 AND next_run_at <= ?2",
            params![id, at, next],
        )
    }

    pub fn discard_job(&self, user: &str, id: i64) -> rusqlite::Result<usize> {
        let db = self.db.lock().unwrap();
        let n = db.execute(
            "DELETE FROM jobs WHERE id = ?1 AND user = ?2 AND status = ?3",
            params![id, user, PENDING],
        )?;
        forget_events(&db, id, n)
    }

    /// Checks the limits and records the run under one lock, so parallel deliveries cannot both pass.
    pub fn claim_event(
        &self,
        user: &str,
        job: i64,
        source: &str,
        event: &str,
        at: i64,
    ) -> rusqlite::Result<Claim> {
        use crate::triggers::{ROUTINE_GAP_SECS, RUNS_PER_USER_HOUR};
        let db = self.db.lock().unwrap();
        db.execute(
            "DELETE FROM event_runs WHERE at < ?1",
            params![at - EVENTS_KEPT_SECS],
        )?;
        let seen = db
            .prepare(
                "SELECT 1 FROM event_runs WHERE job_id = ?1 AND source = ?2 AND event_id = ?3",
            )?
            .exists(params![job, source, event])?;
        if seen {
            return Ok(Claim::Duplicate);
        }
        let last: Option<i64> = db.query_row(
            "SELECT MAX(at) FROM event_runs WHERE job_id = ?1",
            params![job],
            |r| r.get(0),
        )?;
        if let Some(l) = last.filter(|l| at - l < ROUTINE_GAP_SECS) {
            return Ok(Claim::Limited(l + ROUTINE_GAP_SECS - at));
        }
        let (n, oldest): (i64, Option<i64>) = db.query_row(
            "SELECT COUNT(*), MIN(at) FROM event_runs WHERE user = ?1 AND at > ?2",
            params![user, at - 3600],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        if n >= RUNS_PER_USER_HOUR {
            return Ok(Claim::Limited(
                oldest.map_or(3600, |o| o + 3600 - at).max(1),
            ));
        }
        db.execute(
            "INSERT INTO event_runs(job_id, user, source, event_id, at) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![job, user, source, event, at],
        )?;
        Ok(Claim::Run)
    }

    /// Names of the tools that ran in a session, oldest turns included.
    pub fn tools_used(&self, session: &str) -> rusqlite::Result<Vec<String>> {
        let db = self.db.lock().unwrap();
        let mut st = db.prepare(
            "SELECT DISTINCT COALESCE(tool_name, '') FROM messages WHERE session_id = ?1 AND role = 'tool'",
        )?;
        let rows = st.query_map(params![session], |r| r.get(0))?;
        rows.collect()
    }

    pub fn jobs(&self, user: Option<&str>) -> rusqlite::Result<Vec<Job>> {
        let db = self.db.lock().unwrap();
        let mut st = db.prepare(
            "SELECT id, user, bot, name, schedule, prompt, enabled, next_run_at, last_run_at, last_status, status, origin, tz, trigger FROM jobs
             WHERE ?1 IS NULL OR user = ?1 ORDER BY id",
        )?;
        let rows = st.query_map(params![user], |r| {
            Ok(Job {
                id: r.get(0)?,
                user: r.get(1)?,
                bot: r.get(2)?,
                name: r.get(3)?,
                schedule: r.get(4)?,
                prompt: r.get(5)?,
                enabled: r.get::<_, i64>(6)? != 0,
                next_run_at: r.get(7)?,
                last_run_at: r.get(8)?,
                last_status: r.get(9)?,
                status: r.get(10)?,
                origin: r.get(11)?,
                tz: r.get(12)?,
                trigger: r.get(13)?,
            })
        })?;
        rows.collect()
    }

    pub fn finish_job(&self, id: i64, status: &str, next: Option<i64>) -> rusqlite::Result<()> {
        self.db.lock().unwrap().execute(
            "UPDATE jobs SET last_run_at = ?2, last_status = ?3, next_run_at = ?4 WHERE id = ?1 AND status = 'active'",
            params![id, now(), status, next],
        )?;
        Ok(())
    }

    pub fn delete_job(&self, user: &str, id: i64) -> rusqlite::Result<usize> {
        let db = self.db.lock().unwrap();
        let n = db.execute(
            "DELETE FROM jobs WHERE id = ?1 AND user = ?2",
            params![id, user],
        )?;
        forget_events(&db, id, n)
    }
}

/// A deleted routine's id can be handed out again; its event history must not carry over.
fn forget_events(db: &Connection, id: i64, deleted: usize) -> rusqlite::Result<usize> {
    if deleted > 0 {
        db.execute("DELETE FROM event_runs WHERE job_id = ?1", params![id])?;
    }
    Ok(deleted)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_forgotten_conversation_stays_forgotten() {
        let path = std::env::temp_dir().join(format!("nexy-once-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let s = Store::open(&path).unwrap();
        s.ensure_session("a", "s1", "nexy", "t", "api").unwrap();
        s.append("s1", "user", "hello", None).unwrap();
        s.delete_session("a", "s1").unwrap();
        s.append("s1", "assistant", "late", None).unwrap();
        assert!(s.messages("s1", 9).unwrap().is_empty(), "a turn still running writes nothing back");
        s.ensure_session("a", "s2", "nexy", "t", "api").unwrap();
        s.append("s2", "user", &"heliotrope ".repeat(900), None).unwrap();
        s.delete_session("a", "s2").unwrap();
        for ext in ["", "-wal"] {
            let raw = std::fs::read(format!("{}{ext}", path.display())).unwrap();
            assert!(!raw.windows(10).any(|w| w == b"heliotrope"), "its words are still in the file{ext}");
        }
        s.ensure_session("a", "kept", "nexy", "t", "api").unwrap();
        s.append("kept", "user", "hello", None).unwrap();
        s.ensure_session("a", "cut", "nexy", "t", super::ONCE).unwrap();
        s.append("cut", "user", "hello", None).unwrap();
        drop(s);
        let s = Store::open(&path).unwrap();
        assert!(s.messages("cut", 9).unwrap().is_empty(), "a crash leaves none behind");
        assert_eq!(s.messages("kept", 9).unwrap().len(), 1);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn civil_dates() {
        assert_eq!(civil(0), (1970, 1, 1));
        assert_eq!(civil(20_761), (2026, 11, 4));
    }

    #[test]
    fn users_cannot_see_each_other() {
        let s = Store::open(Path::new(":memory:")).unwrap();
        s.ensure_session("a", "s1", "nexy", "t", "api").unwrap();
        s.append("s1", "user", "hello", None).unwrap();
        s.remember("a", "nexy", "secret plan").unwrap();
        s.add_job("a", "nexy", "j", "every 1h", "UTC", "p", None)
            .unwrap();
        assert_eq!(s.session_user("s1").unwrap().as_deref(), Some("a"));
        assert!(s.sessions("b", 50).unwrap().is_empty());
        assert!(s.recall("b", "nexy", "secret", 5).unwrap().is_empty());
        assert_eq!(s.recall("a", "nexy", "secret", 5).unwrap().len(), 1);
        assert!(s.jobs(Some("b")).unwrap().is_empty());
        assert_eq!(s.delete_session("b", "s1").unwrap(), 0);
        assert_eq!(s.delete_job("b", 1).unwrap(), 0);
        assert_eq!(s.messages("s1", 10).unwrap().len(), 1);
        assert_eq!(s.delete_session("a", "s1").unwrap(), 1);
        assert!(s.messages("s1", 10).unwrap().is_empty());
    }

    #[test]
    fn pending_jobs_wait_for_confirm_or_discard() {
        let s = Store::open(Path::new(":memory:")).unwrap();
        let id = s
            .add_pending_job("a", "nexy", "j", "every 1h", "UTC", "p", "read_page")
            .unwrap();
        let j = s.job("a", id).unwrap().unwrap();
        assert_eq!((j.status.as_str(), j.next_run_at), (PENDING, None));
        assert_eq!(j.origin.as_deref(), Some("read_page"));
        s.finish_job(id, "ok", Some(5)).unwrap();
        assert_eq!(s.job("a", id).unwrap().unwrap().next_run_at, None);
        assert_eq!(s.confirm_job("b", id, Some(99), "UTC").unwrap(), 0);
        assert_eq!(s.confirm_job("a", id, Some(99), "UTC").unwrap(), 1);
        let j = s.job("a", id).unwrap().unwrap();
        assert_eq!((j.status.as_str(), j.next_run_at), ("active", Some(99)));
        assert_eq!(
            s.confirm_job("a", id, Some(5), "UTC").unwrap(),
            0,
            "confirms once"
        );
        assert_eq!(
            s.discard_job("a", id).unwrap(),
            0,
            "discard is for pending only"
        );
        let p = s
            .add_pending_job("a", "nexy", "k", "every 1h", "UTC", "p", "x")
            .unwrap();
        assert_eq!(s.discard_job("b", p).unwrap(), 0);
        assert_eq!(s.discard_job("a", p).unwrap(), 1);
        assert!(s.job("a", p).unwrap().is_none());
    }

    #[test]
    fn routines_are_capped_per_user_and_per_bot() {
        let s = Store::open(Path::new(":memory:")).unwrap();
        for i in 0..MAX_JOBS_PER_USER - 1 {
            s.add_job(
                "a",
                "nexy",
                &format!("j{i}"),
                "every 1h",
                "UTC",
                "p",
                Some(1),
            )
            .unwrap();
        }
        s.add_pending_job("a", "nexy", "last", "every 1h", "UTC", "p", "read_page")
            .unwrap();
        let full = s.add_job("a", "nexy", "x", "every 1h", "UTC", "p", Some(1));
        assert!(matches!(full, Err(JobError::Full(_))), "{full:?}");
        let full = s.add_pending_job("a", "other", "x", "every 1h", "UTC", "p", "o");
        assert!(matches!(full, Err(JobError::Full(_))), "pending count too");
        s.add_job("b", "nexy", "x", "every 1h", "UTC", "p", Some(1))
            .unwrap();
        for u in 0..MAX_JOBS_PER_BOT - MAX_JOBS_PER_USER - 1 {
            s.add_job(
                &format!("u{u}"),
                "nexy",
                "x",
                "every 1h",
                "UTC",
                "p",
                Some(1),
            )
            .unwrap();
        }
        let full = s.add_job("fresh", "nexy", "x", "every 1h", "UTC", "p", Some(1));
        assert!(
            full.as_ref()
                .is_err_and(|e| e.to_string().contains("this bot")),
            "{full:?}"
        );
        assert!(
            s.add_job("fresh", "coder", "x", "every 1h", "UTC", "p", Some(1))
                .is_ok()
        );
        assert_eq!(s.delete_job("a", 1).unwrap(), 1);
        assert!(
            s.add_job("a", "coder", "x", "every 1h", "UTC", "p", Some(1))
                .is_ok()
        );
    }

    #[test]
    fn old_database_gains_status_and_zone_and_keeps_its_jobs() {
        let path = std::env::temp_dir().join(format!("nexy-old-{}.db", std::process::id()));
        if path.exists() {
            std::fs::remove_file(&path).unwrap();
        }
        {
            let old = Connection::open(&path).unwrap();
            old.execute_batch(
                "CREATE TABLE jobs(id INTEGER PRIMARY KEY, bot TEXT NOT NULL, name TEXT NOT NULL, schedule TEXT NOT NULL,
                   prompt TEXT NOT NULL, enabled INTEGER NOT NULL DEFAULT 1, next_run_at INTEGER, last_run_at INTEGER, last_status TEXT);
                 INSERT INTO jobs(bot, name, schedule, prompt, next_run_at) VALUES ('nexy', 'brief', 'every 1h', 'p', 42);",
            )
            .unwrap();
        }
        let s = Store::open(&path).unwrap();
        let j = s.job(DEFAULT_USER, 1).unwrap().unwrap();
        assert_eq!(
            (j.status.as_str(), j.next_run_at, j.origin),
            ("active", Some(42), None)
        );
        assert_eq!(j.tz, "UTC", "a job from before zones keeps running in UTC");
        drop(s);
        Store::open(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        for ext in ["-wal", "-shm"] {
            let side = path.with_file_name(format!(
                "{}{ext}",
                path.file_name().unwrap().to_string_lossy()
            ));
            if side.exists() {
                std::fs::remove_file(side).unwrap();
            }
        }
    }
}
