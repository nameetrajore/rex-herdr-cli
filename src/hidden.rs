//! Rex sessions hidden from a Herdr session. Closing a mirrored workspace in
//! Herdr hides its Rex session rather than destroying it (docs/SPEC.md §5):
//! the session keeps running and `sync` stops mirroring it until
//! `rex-herdr-cli unhide`. The list lives in
//! `$XDG_STATE_HOME/rex-herdr-cli/hidden-<herdr-session>.json` (default
//! `~/.local/state`), so it survives `sync` restarts; `sync` re-reads it
//! every few seconds.

use crate::control::Control;
use crate::rex::Endpoint;
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::PathBuf;

pub struct Hidden {
    path: PathBuf,
    /// Session ID → its label when it was hidden.
    pub sessions: BTreeMap<String, String>,
    /// The file changed under us and a change of ours took that in before
    /// `reload` saw it.
    changed: bool,
}

impl Hidden {
    pub fn load(herdr_session: &str) -> Result<Self> {
        let state = match std::env::var_os("XDG_STATE_HOME").filter(|s| !s.is_empty()) {
            Some(s) => PathBuf::from(s),
            None => PathBuf::from(std::env::var_os("HOME").context("HOME not set")?)
                .join(".local/state"),
        };
        let path = state
            .join("rex-herdr-cli")
            .join(format!("hidden-{herdr_session}.json"));
        let mut h = Self {
            path,
            sessions: BTreeMap::new(),
            changed: false,
        };
        h.sessions = h.read()?;
        Ok(h)
    }

    fn read(&self) -> Result<BTreeMap<String, String>> {
        let text = match std::fs::read_to_string(&self.path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
            Err(e) => return Err(e).with_context(|| format!("reading {}", self.path.display())),
        };
        let v: Value = serde_json::from_str(&text)
            .with_context(|| format!("parsing {}", self.path.display()))?;
        Ok(v["sessions"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|s| {
                let id = s["session_id"].as_str()?.to_owned();
                Some((id, s["label"].as_str().unwrap_or_default().to_owned()))
            })
            .collect())
    }

    /// Re-read the file. Returns true if the list changed. A file that can't
    /// be read keeps the list as it was.
    pub fn reload(&mut self) -> bool {
        self.refresh();
        std::mem::take(&mut self.changed)
    }

    /// Take in the file as it is now, so a change saves on top of another
    /// process's (an unhide just before a hide isn't undone).
    fn refresh(&mut self) {
        if let Ok(s) = self.read()
            && s != self.sessions
        {
            self.sessions = s;
            self.changed = true;
        }
    }

    pub fn contains(&self, session_id: &str) -> bool {
        self.sessions.contains_key(session_id)
    }

    pub fn add(&mut self, session_id: &str, label: &str) -> Result<()> {
        self.refresh();
        self.sessions
            .insert(session_id.to_owned(), label.to_owned());
        self.save()
    }

    /// Keep only the sessions `keep` accepts, saving if any went.
    pub fn retain(&mut self, keep: impl Fn(&str) -> bool) -> Result<()> {
        self.refresh();
        let before = self.sessions.len();
        self.sessions.retain(|id, _| keep(id));
        if self.sessions.len() != before {
            self.save()?;
        }
        Ok(())
    }

    fn save(&self) -> Result<()> {
        let dir = self.path.parent().expect("has a parent");
        std::fs::create_dir_all(dir)?;
        let list: Vec<Value> = self
            .sessions
            .iter()
            .map(|(id, label)| json!({"session_id": id, "label": label}))
            .collect();
        let tmp = self.path.with_extension("json.tmp");
        std::fs::write(&tmp, format!("{:#}\n", json!({"sessions": list})))?;
        std::fs::rename(&tmp, &self.path)
            .with_context(|| format!("writing {}", self.path.display()))
    }
}

/// Current labels of Rex's sessions, by ID.
async fn rex_labels(endpoint: &Endpoint) -> Result<BTreeMap<String, String>> {
    let (rex, _events) = Control::connect(endpoint, "rex-herdr-cli hidden").await?;
    let list = rex.call("session.list", json!({})).await?.payload;
    Ok(list["sessions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| {
            Some((
                s["session_id"].as_str()?.to_owned(),
                s["label"].as_str().unwrap_or_default().to_owned(),
            ))
        })
        .collect())
}

/// `rex-herdr-cli hidden`: print the hidden sessions, one per line: ID and label.
pub async fn list(endpoint: &Endpoint, herdr_session: &str) -> Result<()> {
    let hidden = Hidden::load(herdr_session)?;
    let labels = rex_labels(endpoint).await.unwrap_or_default();
    for (id, label) in &hidden.sessions {
        match labels.get(id) {
            Some(now) => println!("{id}\t{now}"),
            None => println!("{id}\t{label}\t(not on the Rex server)"),
        }
    }
    Ok(())
}

/// `rex-herdr-cli unhide <session>`: mirror a hidden session again. `session` is
/// an ID, the end of one, or a label.
pub async fn unhide(endpoint: &Endpoint, herdr_session: &str, session: &str) -> Result<()> {
    let mut hidden = Hidden::load(herdr_session)?;
    let labels = rex_labels(endpoint).await.unwrap_or_default();
    let matches: Vec<String> = hidden
        .sessions
        .iter()
        .filter(|(id, label)| {
            id.as_str() == session
                || (session.len() >= 6 && id.ends_with(session))
                || label.as_str() == session
                || labels.get(id.as_str()).map(String::as_str) == Some(session)
        })
        .map(|(id, _)| id.clone())
        .collect();
    let [id] = &matches[..] else {
        if matches.is_empty() {
            bail!("no hidden session matches {session:?} (see `rex-herdr-cli hidden`)");
        }
        bail!(
            "{session:?} matches {} hidden sessions; use the ID",
            matches.len()
        );
    };
    hidden.retain(|s| s != id)?;
    println!("unhid {id}; sync mirrors it again within a few seconds");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn add_reload_and_retain() {
        let dir = std::env::temp_dir().join(format!("rex-herdr-cli-hidden-{}", std::process::id()));
        let path = dir.join("hidden-test.json");
        let mut a = Hidden {
            path: path.clone(),
            sessions: BTreeMap::new(),
            changed: false,
        };
        a.add("session:1", "one").unwrap();
        a.add("session:2", "two").unwrap();
        let mut b = Hidden {
            path,
            sessions: BTreeMap::new(),
            changed: false,
        };
        assert!(b.reload());
        assert!(b.contains("session:1") && b.contains("session:2"));
        assert!(!b.reload());
        a.retain(|id| id != "session:1").unwrap();
        assert!(b.reload());
        assert!(!b.contains("session:1"));
        // An unhide (b) just before a hide (a): a's save keeps the unhide,
        // and a's next reload reports the list changed.
        assert!(!a.reload());
        b.retain(|id| id != "session:2").unwrap();
        a.add("session:3", "three").unwrap();
        assert!(!a.contains("session:2") && a.contains("session:3"));
        assert!(a.reload());
        assert!(b.reload());
        assert!(!b.contains("session:2") && b.contains("session:3"));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
