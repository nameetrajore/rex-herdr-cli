//! What runs in a Rex terminal, reported to Herdr as the pane's agent (SPEC
//! open question 10). Herdr finds agents by a pane's process, which in a
//! mirrored pane is always `rex-herdr-cli attach`, so `attach` reports for it:
//!
//! - The agent: the terminal's foreground process, from Rex's
//!   `process_changed` events, matched against Herdr's agent names
//!   (`server.agent_manifests`).
//! - Its state: from the program's own OSC 7501 status (Rex's
//!   `program_status_changed` events) when it reports one. Otherwise Herdr's
//!   screen rules for that agent, read with `agent.explain` on our pane:
//!   once a pane's agent is reported, Herdr takes the state from reports
//!   only and stops applying its screen rules.
//! - Any other program that reports OSC 7501 shows under the app name it
//!   reports.

use crate::control::Control;
use crate::herdr;
use crate::target::Target;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::time::{Duration, Instant};

/// Herdr agent names to use when Herdr can't list its manifests.
const FALLBACK_NAMES: &[(&str, &str)] = &[
    ("pi", "pi"),
    ("claude", "claude"),
    ("claude-code", "claude"),
    ("codex", "codex"),
    ("gemini", "gemini"),
    ("opencode", "opencode"),
    ("cursor-agent", "cursor"),
    ("copilot", "copilot"),
    ("amp", "amp"),
    ("droid", "droid"),
];

/// Keep reading the screen this long after the last output: Herdr may not
/// have drawn output yet when we ask.
const SCREEN_SETTLE: Duration = Duration::from_secs(2);

/// How often to read the screen of an agent that doesn't report its state.
pub const SCREEN_INTERVAL: Duration = Duration::from_secs(1);

#[derive(Clone, Debug, PartialEq)]
struct Report {
    agent: String,
    state: String,
    message: Option<String>,
}

pub struct Agents {
    pane: herdr::Pane,
    /// Process name or alias, lowercase → Herdr agent name.
    names: HashMap<String, String>,
    /// The Herdr agent in the foreground, if any.
    known: Option<String>,
    /// The foreground process's label, for a program that reports a status
    /// without naming itself.
    label: Option<String>,
    /// The foreground process and its parents up to the terminal's program.
    foreground_pids: Vec<u64>,
    /// OSC 7501 records by ID.
    records: BTreeMap<String, Value>,
    /// The state Herdr's screen rules last gave for `known`.
    screen_state: Option<String>,
    /// Read the screen until then.
    read_screen_until: Option<Instant>,
    /// What Herdr has now.
    reported: Option<Report>,
}

impl Agents {
    /// Learn Herdr's agent names and what runs in the terminal now, and
    /// report it.
    pub async fn start(pane: herdr::Pane, rex: &Control, t: &Target) -> Self {
        let names = match pane.agent_manifests().await {
            Ok(m) => names_from_manifests(&m),
            Err(_) => FALLBACK_NAMES
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        };
        let mut agents = Self {
            pane,
            names,
            known: None,
            label: None,
            foreground_pids: Vec::new(),
            records: BTreeMap::new(),
            screen_state: None,
            read_screen_until: None,
            reported: None,
        };
        agents.refresh(rex, t).await;
        agents
    }

    /// Read what runs in the terminal now and report it. Also after a
    /// reconnect: events sent while away are lost.
    pub async fn refresh(&mut self, rex: &Control, t: &Target) {
        let call = |method| rex.block_call(method, &t.session_id, &t.block_id, json!({}));
        if let Ok(p) = call("com.superlogical.terminal.process").await {
            self.on_process(&p);
        }
        if let Ok(s) = call("com.superlogical.terminal.program_status").await {
            self.records.clear();
            for r in s["records"].as_array().into_iter().flatten() {
                let id = r["id"].as_str().unwrap_or_default().to_owned();
                self.records.insert(id, r.clone());
            }
        }
        self.sync().await;
    }

    /// Apply a Rex control-connection event for our block.
    pub async fn on_event(&mut self, t: &Target, ev: &Value) {
        let outer = &ev["payload"];
        let event = &outer["payload"]["event"];
        let p = &event["payload"];
        if outer["type"] != "session_event"
            || outer["payload"]["session_id"] != t.session_id.as_str()
            || event["type"] != "block_event"
            || p["block_id"] != t.block_id.as_str()
        {
            return;
        }
        let data = &p["payload"];
        match p["name"].as_str() {
            Some("process_changed") => self.on_process(data),
            Some("program_status_changed") => {
                let id = data["id"].as_str().unwrap_or_default().to_owned();
                self.records.insert(id, data["record"].clone());
            }
            Some("program_status_removed") => {
                for id in data["ids"].as_array().into_iter().flatten() {
                    self.records.remove(id.as_str().unwrap_or_default());
                }
            }
            Some("title_changed") => return self.saw_output(),
            _ => return,
        }
        self.sync().await;
    }

    /// The terminal printed something: the screen may show a new state.
    pub fn saw_output(&mut self) {
        if self.known.is_some() {
            self.read_screen_until = Some(Instant::now() + SCREEN_SETTLE);
        }
    }

    /// Read the screen of an agent that doesn't report its state, if it
    /// changed lately.
    pub async fn tick(&mut self) {
        let Some(known) = self.known.clone() else {
            return;
        };
        if !self.live_records().is_empty()
            || self.read_screen_until.is_none_or(|t| Instant::now() > t)
        {
            return;
        }
        let Some(explain) = self.pane.explain().await else {
            return;
        };
        let state = explain["state"].as_str().unwrap_or_default();
        if explain["agent"] == known.as_str()
            && explain["skip_state_update"] != true
            && matches!(state, "idle" | "working" | "blocked")
        {
            self.screen_state = Some(state.to_owned());
            self.sync().await;
        }
    }

    /// Stop reporting, as `attach` exits.
    pub async fn release(&mut self) {
        if let Some(r) = self.reported.take() {
            self.pane.release(&r.agent).await;
        }
    }

    fn on_process(&mut self, p: &Value) {
        let fg = &p["foreground"];
        let procs: Vec<&Value> = std::iter::once(fg)
            .chain(p["ancestors"].as_array().into_iter().flatten())
            .collect();
        self.foreground_pids = procs.iter().filter_map(|p| p["pid"].as_u64()).collect();
        let known = procs.iter().find_map(|proc| agent_of(proc, &self.names));
        if known != self.known {
            self.screen_state = None;
            self.known = known;
        }
        self.label = process_label(fg);
        self.saw_output();
    }

    /// Records of programs still in the foreground. Rex keeps `done` and
    /// `error` records after their program exits; an exited program is no
    /// longer shown in Herdr.
    fn live_records(&self) -> Vec<&Value> {
        self.records
            .values()
            .filter(|r| {
                r["owner"]["pid"]
                    .as_u64()
                    .is_none_or(|pid| self.foreground_pids.contains(&pid))
            })
            .collect()
    }

    /// What Herdr should show.
    fn wanted(&self) -> Option<Report> {
        if let Some(s) = status(&self.live_records()) {
            let app = s.app.map(|a| {
                self.names
                    .get(&a.to_lowercase())
                    .cloned()
                    .unwrap_or_else(|| a.to_owned())
            });
            let agent = self.known.clone().or(app).or(self.label.clone())?;
            return Some(Report {
                agent,
                state: s.state.to_owned(),
                message: s.message.map(str::to_owned),
            });
        }
        let agent = self.known.clone()?;
        // Until the screen has been read, keep what Herdr shows for it.
        let state = self
            .screen_state
            .clone()
            .or_else(|| {
                self.reported
                    .as_ref()
                    .filter(|r| r.agent == agent)
                    .map(|r| r.state.clone())
            })
            .unwrap_or_else(|| "unknown".to_owned());
        Some(Report {
            agent,
            state,
            message: None,
        })
    }

    async fn sync(&mut self) {
        let want = self.wanted();
        if want == self.reported {
            return;
        }
        if let Some(old) = &self.reported
            && want.as_ref().is_none_or(|w| w.agent != old.agent)
        {
            self.pane.release(&old.agent).await;
        }
        if let Some(w) = &want {
            self.pane
                .report(&w.agent, &w.state, w.message.as_deref())
                .await;
        }
        self.reported = want;
    }
}

/// Herdr's agent names and aliases, from `server.agent_manifests`. Aliases
/// are read from manifest files; bundled manifests give only the name.
fn names_from_manifests(m: &Value) -> HashMap<String, String> {
    let mut names = HashMap::new();
    for manifest in m["manifests"].as_array().into_iter().flatten() {
        let Some(agent) = manifest["agent"].as_str() else {
            continue;
        };
        names.insert(agent.to_lowercase(), agent.to_owned());
        let path = manifest["source"]
            .as_str()
            .and_then(|s| s.split_once(':'))
            .map(|(_, path)| path);
        let Some(text) = path.and_then(|p| std::fs::read_to_string(p).ok()) else {
            continue;
        };
        for alias in aliases(&text) {
            names
                .entry(alias.to_lowercase())
                .or_insert(agent.to_owned());
        }
    }
    names
}

/// The `aliases = ["a", "b"]` line of a manifest. TOML's double-quoted
/// strings parse as JSON.
fn aliases(manifest: &str) -> Vec<String> {
    manifest
        .lines()
        .filter_map(|l| l.trim().strip_prefix("aliases"))
        .filter_map(|l| l.trim_start().strip_prefix('='))
        .find_map(|l| serde_json::from_str(l.trim()).ok())
        .unwrap_or_default()
}

/// The Herdr agent a process is, by its script, first argument, name or
/// executable.
fn agent_of(proc: &Value, names: &HashMap<String, String>) -> Option<String> {
    ["script", "argv0", "name", "invoked_path", "path"]
        .iter()
        .filter_map(|k| proc[k].as_str())
        .find_map(|s| names.get(&base_name(s).to_lowercase()).cloned())
}

/// A process's label, as Rex suggests: the first of script, argv0 and name.
pub(crate) fn process_label(proc: &Value) -> Option<String> {
    ["script", "argv0", "name"]
        .iter()
        .find_map(|k| proc[k].as_str())
        .map(base_name)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// `/usr/lib/node_modules/x/cli.js` → `cli`, `-zsh` → `zsh`.
fn base_name(path: &str) -> &str {
    let base = path.rsplit('/').next().unwrap_or(path);
    let base = base.trim_start_matches('-');
    [".js", ".mjs", ".cjs", ".ts", ".py", ".exe"]
        .iter()
        .find_map(|ext| base.strip_suffix(ext))
        .unwrap_or(base)
}

struct Status<'a> {
    state: &'static str,
    app: Option<&'a str>,
    message: Option<&'a str>,
}

/// The most pressing OSC 7501 record: blocked, then working, then the rest
/// (idle, done, error), which Herdr shows as idle.
fn status<'a>(records: &[&'a Value]) -> Option<Status<'a>> {
    let rank = |r: &Value| match r["state"].as_str() {
        Some("blocked") => (2, "blocked"),
        Some("working") => (1, "working"),
        _ => (0, "idle"),
    };
    // `max_by_key` keeps the last of equals; the root record sorts first.
    let top = records.iter().rev().max_by_key(|r| rank(r).0)?;
    let app = top["effective_app"]
        .as_str()
        .or_else(|| records.iter().find_map(|r| r["effective_app"].as_str()));
    Some(Status {
        state: rank(top).1,
        app,
        message: top["msg"].as_str().filter(|m| !m.is_empty()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names() -> HashMap<String, String> {
        FALLBACK_NAMES
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn processes_match_agent_names() {
        let n = names();
        let pi = json!({"pid": 1, "name": "pi", "path": "/usr/lib/pi-coding-agent/pi"});
        assert_eq!(agent_of(&pi, &n).as_deref(), Some("pi"));
        let node = json!({"pid": 1, "name": "node", "script": "/opt/bin/claude-code.js"});
        assert_eq!(agent_of(&node, &n).as_deref(), Some("claude"));
        let shell = json!({"pid": 1, "name": "bash", "argv0": "-bash"});
        assert_eq!(agent_of(&shell, &n), None);
        assert_eq!(process_label(&shell).as_deref(), Some("bash"));
        assert_eq!(base_name("/x/cli.mjs"), "cli");
    }

    #[test]
    fn manifest_aliases() {
        let toml = "id = \"kilo\"\naliases = [\"kilo-code\", \"kilo code\"]\n[[rules]]\n";
        assert_eq!(aliases(toml), ["kilo-code", "kilo code"]);
        assert!(aliases("id = \"pi\"\n").is_empty());
    }

    #[test]
    fn most_pressing_record_wins() {
        assert!(status(&[]).is_none());
        let root = json!({"state": "done", "app": "cargo", "effective_app": "cargo"});
        let s = status(&[&root]).unwrap();
        assert_eq!((s.state, s.app), ("idle", Some("cargo")));
        let build = json!({"state": "working", "effective_app": "cargo"});
        let test = json!({"state": "blocked", "msg": "password?", "effective_app": "cargo"});
        let s = status(&[&root, &build, &test]).unwrap();
        assert_eq!((s.state, s.message), ("blocked", Some("password?")));
    }
}
