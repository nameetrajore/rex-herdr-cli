//! Herdr keybindings that call Rex directly (issue 020, docs/SPEC.md §5).
//!
//! `sync` turns Herdr actions into Rex calls by reading Herdr's events, so
//! an action taken while sync isn't running (a restart) is missed and
//! undone. These commands do the Rex call themselves: Herdr runs them from
//! `[[keys.command]]` bindings with the focused pane in
//! `$HERDR_ACTIVE_PANE_ID`, they find that pane's Rex block from its
//! `attach` command line and call Rex, and sync mirrors the result. In a
//! pane that isn't an `attach` pane they do Herdr's own action instead.
//!
//! Measured on Herdr 0.9.5: a key the client's config binds to a built-in
//! action runs that action, whatever the server's config says; a key it
//! binds to a command runs the command the pane's server binds to that key
//! (nothing if it has none); other keys go to the server's own bindings. So
//! these keys can't be given to Rex's Herdr sessions alone: they go in the
//! person's own config, which the local Rex Herdr session reads too, and do
//! Herdr's own action everywhere else. `keys herdr-config` prints that
//! config for review; nothing applies it (tools/keys-check.sh).

use crate::control::Control;
use crate::herdr::Client;
use crate::rex::Endpoint;
use crate::sync::SHELL;
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, clap::ValueEnum)]
pub enum SplitDirection {
    Right,
    Down,
}

#[derive(clap::Subcommand)]
pub enum PaneAction {
    /// Split the focused pane: a new Rex block beside its block
    Split {
        #[arg(value_enum)]
        direction: SplitDirection,
    },
    /// Close the focused pane: closes its Rex block
    Close,
}

#[derive(clap::Subcommand)]
pub enum KeysAction {
    /// Print your Herdr config with the split, close and new-tab keys
    /// running `rex-herdr-cli pane` and `rex-herdr-cli tab`, for review (see README)
    HerdrConfig {
        /// The Herdr config to start from [default: ~/.config/herdr/config.toml]
        #[arg(long)]
        base: Option<PathBuf>,
        /// The rex-herdr-cli the keys run [default: this one]
        #[arg(long)]
        bin: Option<String>,
    },
}

#[derive(clap::Subcommand)]
pub enum TabAction {
    /// New tab: a new Rex window in the focused pane's session
    New,
    /// Close the focused tab: closes its Rex window
    Close,
}

/// How long to wait for sync to show a new block, to focus it.
const SHOW_WAIT: Duration = Duration::from_secs(8);

/// Herdr's built-in actions taken over, their default keys, and the
/// command that replaces them.
const ACTIONS: [(&str, &str, &str); 5] = [
    ("split_vertical", "prefix+v", "pane split right"),
    ("split_horizontal", "prefix+minus", "pane split down"),
    ("close_pane", "prefix+x", "pane close"),
    ("new_tab", "prefix+c", "tab new"),
    ("close_tab", "prefix+shift+x", "tab close"),
];

/// The focused pane, as Herdr tells a keybinding command.
struct Focused {
    herdr: Client,
    pane: String,
    tab: String,
    workspace: String,
    cwd: Option<String>,
}

/// A pane running `rex-herdr-cli attach`: the Rex server and block it shows.
#[derive(Debug, PartialEq)]
struct AttachPane {
    server: Option<String>,
    session_id: String,
    block_id: String,
}

impl AttachPane {
    /// A control connection attached to the pane's session, which Rex
    /// wants before changing it.
    async fn connect(&self) -> Result<Control> {
        let endpoint = Endpoint::resolve(self.server.as_deref())?;
        let (rex, _events) = Control::connect(&endpoint, "rex-herdr-cli keys").await?;
        rex.call("session.attach", json!({"session_id": self.session_id}))
            .await?;
        Ok(rex)
    }
}

/// Read an `attach` command line as sync writes it:
/// `<path>/rex-herdr-cli [-S server] attach [--own focus] session:… block:…`.
fn attach_of(command: &Value) -> Option<AttachPane> {
    let args: Vec<&str> = command
        .as_array()?
        .iter()
        .filter_map(Value::as_str)
        .collect();
    match Path::new(args.first()?).file_name()?.to_str()? {
        "rex-herdr-cli" | "rex-herdr" => (),
        _ => return None,
    }
    let at = args.iter().position(|a| *a == "attach")?;
    let server = args[..at]
        .windows(2)
        .find(|w| w[0] == "-S" || w[0] == "--server")
        .map(|w| w[1].to_owned());
    let [.., session, block] = args[at + 1..] else {
        return None;
    };
    if !session.starts_with("session:") || !block.starts_with("block:") {
        return None;
    }
    Some(AttachPane {
        server,
        session_id: session.to_owned(),
        block_id: block.to_owned(),
    })
}

/// Panes of a layout tree, depth first: (pane ID, command).
fn panes(n: &Value, out: &mut Vec<(String, Value)>) {
    if n["type"] == "pane" {
        let id = n["pane_id"].as_str().unwrap_or_default().to_owned();
        out.push((id, n["command"].clone()));
    } else if n["type"] == "split" {
        panes(&n["first"], out);
        panes(&n["second"], out);
    }
}

impl Focused {
    fn from_env() -> Result<Self> {
        let var = |name: &str| {
            std::env::var(name)
                .ok()
                .filter(|v| !v.is_empty())
                .with_context(|| format!("${name} isn't set; run this from a Herdr keybinding"))
        };
        Ok(Self {
            herdr: Client::at(PathBuf::from(var("HERDR_SOCKET_PATH")?)),
            pane: var("HERDR_ACTIVE_PANE_ID")?,
            tab: var("HERDR_ACTIVE_TAB_ID")?,
            workspace: var("HERDR_ACTIVE_WORKSPACE_ID")?,
            cwd: var("HERDR_ACTIVE_PANE_CWD").ok(),
        })
    }

    /// Every pane of `tab`, with its command.
    async fn tab_panes(&self, tab: &str) -> Result<Vec<(String, Value)>> {
        let layout = self
            .herdr
            .call("layout.export", json!({"tab_id": tab}))
            .await?;
        let mut out = Vec::new();
        panes(&layout["layout"]["root"], &mut out);
        Ok(out)
    }

    /// The focused pane's block, if it is an `attach` pane.
    async fn attach_pane(&self) -> Result<Option<AttachPane>> {
        let panes = self.tab_panes(&self.tab).await?;
        Ok(panes
            .iter()
            .find(|(id, _)| *id == self.pane)
            .and_then(|(_, cmd)| attach_of(cmd)))
    }

    /// Some `attach` pane of the focused tab, the focused one first.
    async fn tab_attach_pane(&self) -> Result<Option<AttachPane>> {
        if let Some(a) = self.attach_pane().await? {
            return Ok(Some(a));
        }
        let panes = self.tab_panes(&self.tab).await?;
        Ok(panes.iter().find_map(|(_, cmd)| attach_of(cmd)))
    }

    /// Some `attach` pane of the focused workspace, for its Rex session.
    async fn workspace_attach_pane(&self) -> Result<Option<AttachPane>> {
        if let Some(a) = self.tab_attach_pane().await? {
            return Ok(Some(a));
        }
        for tab in self.tabs().await? {
            if let Some(a) = self
                .tab_panes(&tab)
                .await?
                .iter()
                .find_map(|(_, c)| attach_of(c))
            {
                return Ok(Some(a));
            }
        }
        Ok(None)
    }

    async fn tabs(&self) -> Result<Vec<String>> {
        let r = self
            .herdr
            .call("tab.list", json!({"workspace_id": self.workspace}))
            .await?;
        Ok(r["tabs"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|t| t["tab_id"].as_str().map(str::to_owned))
            .collect())
    }

    /// Wait until sync shows `block` in this workspace, then focus its
    /// pane, or with `whole_tab` its tab. Gives up quietly: the block is
    /// made in Rex either way.
    async fn focus_when_shown(&self, block: &str, whole_tab: bool) {
        let deadline = tokio::time::Instant::now() + SHOW_WAIT;
        while tokio::time::Instant::now() < deadline {
            for tab in self.tabs().await.unwrap_or_default() {
                let Ok(panes) = self.tab_panes(&tab).await else {
                    continue;
                };
                let shown = panes
                    .iter()
                    .find(|(_, cmd)| attach_of(cmd).is_some_and(|a| a.block_id == block));
                if let Some((pane, _)) = shown {
                    let _ = if whole_tab {
                        self.herdr.call("tab.focus", json!({"tab_id": tab})).await
                    } else {
                        self.herdr
                            .call("pane.focus", json!({"pane_id": pane}))
                            .await
                    };
                    return;
                }
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
    }

    /// Show an error as a Herdr notification: the command runs detached.
    async fn notify(&self, e: &anyhow::Error) {
        let body = format!("{e:#}");
        let _ = self
            .herdr
            .call(
                "notification.show",
                json!({"title": "rex-herdr-cli", "body": body}),
            )
            .await;
    }
}

pub fn keys(action: KeysAction) -> Result<()> {
    let KeysAction::HerdrConfig { base, bin } = action;
    let base = match base {
        Some(b) => b,
        None => config_home()?.join("herdr/config.toml"),
    };
    let bin = match bin {
        Some(b) => b,
        None => std::env::current_exe()?.to_string_lossy().into_owned(),
    };
    print!("{}", herdr_config(&base, &bin)?);
    Ok(())
}

pub async fn pane(action: PaneAction) -> Result<()> {
    let f = Focused::from_env()?;
    let r = match action {
        PaneAction::Split { direction } => split(&f, direction).await,
        PaneAction::Close => close_pane(&f).await,
    };
    if let Err(e) = &r {
        f.notify(e).await;
    }
    r
}

pub async fn tab(action: TabAction) -> Result<()> {
    let f = Focused::from_env()?;
    let r = match action {
        TabAction::New => new_tab(&f).await,
        TabAction::Close => close_tab(&f).await,
    };
    if let Err(e) = &r {
        f.notify(e).await;
    }
    r
}

async fn split(f: &Focused, direction: SplitDirection) -> Result<()> {
    let herdr_dir = match direction {
        SplitDirection::Right => "right",
        SplitDirection::Down => "down",
    };
    let Some(a) = f.attach_pane().await? else {
        let mut params = json!({"target_pane_id": f.pane, "direction": herdr_dir, "focus": true});
        if let Some(cwd) = &f.cwd {
            params["cwd"] = json!(cwd);
        }
        f.herdr.call("pane.split", params).await?;
        return Ok(());
    };
    let rex_dir = match direction {
        SplitDirection::Right => "horizontal",
        SplitDirection::Down => "vertical",
    };
    let rex = a.connect().await?;
    let r = rex
        .call(
            "session.new_split",
            json!({"session_id": a.session_id, "anchor_id": a.block_id, "direction": rex_dir,
                   "side": "after", "ratio": 0.5, "layout": {"block": {"flavor": SHELL}}, "focus": false}),
        )
        .await;
    rex.close(Duration::from_millis(300)).await;
    let block = r?.payload["block_ids"][0]
        .as_str()
        .context("session.new_split returned no block")?
        .to_owned();
    f.focus_when_shown(&block, false).await;
    Ok(())
}

async fn close_pane(f: &Focused) -> Result<()> {
    let Some(a) = f.attach_pane().await? else {
        f.herdr
            .call("pane.close", json!({"pane_id": f.pane}))
            .await?;
        return Ok(());
    };
    let rex = a.connect().await?;
    let r = rex
        .call(
            "block.close",
            json!({"session_id": a.session_id, "block_id": a.block_id}),
        )
        .await;
    rex.close(Duration::from_millis(300)).await;
    r?;
    Ok(())
}

async fn new_tab(f: &Focused) -> Result<()> {
    let Some(a) = f.workspace_attach_pane().await? else {
        let mut params = json!({"workspace_id": f.workspace, "focus": true});
        if let Some(cwd) = &f.cwd {
            params["cwd"] = json!(cwd);
        }
        f.herdr.call("tab.create", params).await?;
        return Ok(());
    };
    let rex = a.connect().await?;
    let r = rex
        .call(
            "session.new_window",
            json!({"session_id": a.session_id, "layout": {"block": {"flavor": SHELL}}, "focus": false}),
        )
        .await;
    rex.close(Duration::from_millis(300)).await;
    let block = r?.payload["block_ids"][0]
        .as_str()
        .context("session.new_window returned no block")?
        .to_owned();
    f.focus_when_shown(&block, true).await;
    Ok(())
}

async fn close_tab(f: &Focused) -> Result<()> {
    let Some(a) = f.tab_attach_pane().await? else {
        f.herdr.call("tab.close", json!({"tab_id": f.tab})).await?;
        return Ok(());
    };
    let rex = a.connect().await?;
    let r = close_window_of(&rex, &a).await;
    rex.close(Duration::from_millis(300)).await;
    r
}

/// Close the Rex window that holds `a`'s block.
async fn close_window_of(rex: &Control, a: &AttachPane) -> Result<()> {
    let view = rex
        .call("session.view", json!({"session_id": a.session_id}))
        .await?
        .payload;
    let window = view["windows"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|w| {
            w["layers"].as_array().into_iter().flatten().any(|l| {
                l["blocks"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|b| b["block_id"] == a.block_id.as_str())
            })
        })
        .and_then(|w| w["window_id"].as_str())
        .with_context(|| format!("no Rex window holds {}", a.block_id))?;
    rex.call(
        "session.close_window",
        json!({"session_id": a.session_id, "window_id": window}),
    )
    .await?;
    Ok(())
}

fn config_home() -> Result<PathBuf> {
    match std::env::var_os("XDG_CONFIG_HOME").filter(|d| !d.is_empty()) {
        Some(d) => Ok(PathBuf::from(d)),
        None => {
            Ok(PathBuf::from(std::env::var_os("HOME").context("HOME not set")?).join(".config"))
        }
    }
}

/// `rex-herdr-cli keys herdr-config`: `base` (a Herdr config.toml) with the
/// actions in `ACTIONS` unbound and bound instead, on the same keys, to
/// `bin` running the matching command.
fn herdr_config(base: &Path, bin: &str) -> Result<String> {
    let text = match std::fs::read_to_string(base) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e).with_context(|| format!("reading {}", base.display())),
    };
    let body = config_with_commands(&text, bin)
        .with_context(|| format!("reading {} as a Herdr config", base.display()))?;
    Ok(format!(
        "# {} with split, close, new-tab and close-tab keys running rex-herdr-cli\n\
         # (`rex-herdr-cli keys herdr-config`, issue 020). In Rex panes they call Rex;\n\
         # elsewhere they do Herdr's own action. See README, \"Keybindings\".\n\n{body}",
        base.display()
    ))
}

fn config_with_commands(text: &str, bin: &str) -> Result<String> {
    use toml_edit::{ArrayOfTables, DocumentMut, Item, Table, value};
    let mut doc: DocumentMut = text.parse()?;
    if !doc.contains_key("keys") {
        doc["keys"] = Item::Table(Table::new());
    }
    let keys = doc["keys"]
        .as_table_mut()
        .context("`keys` must be a [keys] table")?;
    let mut commands = Vec::new();
    for (action, default, args) in ACTIONS {
        let bound: Vec<String> = match keys.get(action) {
            None => vec![default.to_owned()],
            Some(item) => match (item.as_str(), item.as_array()) {
                (Some(k), _) => vec![k.to_owned()],
                (None, Some(a)) => a
                    .iter()
                    .filter_map(|k| k.as_str().map(str::to_owned))
                    .collect(),
                _ => bail!("keys.{action} must be a key or a list of keys"),
            },
        };
        keys[action] = value("");
        for key in bound.into_iter().filter(|k| !k.is_empty()) {
            commands.push((key, format!("{} {args}", shell_quote(bin))));
        }
    }
    if !keys.contains_key("command") {
        keys["command"] = Item::ArrayOfTables(ArrayOfTables::new());
    }
    let list = keys["command"]
        .as_array_of_tables_mut()
        .context("`keys.command` must be a list of [[keys.command]] tables")?;
    for (key, command) in commands {
        let mut t = Table::new();
        t["key"] = value(key);
        t["type"] = value("shell");
        t["command"] = value(command);
        list.push(t);
    }
    Ok(doc.to_string())
}

fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attach_command_lines() {
        let a = attach_of(&json!([
            "/home/u/.local/bin/rex-herdr-cli",
            "-S",
            "wss://mac.ts.net",
            "attach",
            "--own",
            "focus",
            "session:1",
            "block:2"
        ]));
        assert_eq!(
            a,
            Some(AttachPane {
                server: Some("wss://mac.ts.net".into()),
                session_id: "session:1".into(),
                block_id: "block:2".into(),
            })
        );
        let local = attach_of(&json!(["rex-herdr-cli", "attach", "session:1", "block:2"])).unwrap();
        assert_eq!(local.server, None);
        assert_eq!(
            attach_of(&json!(["rex-herdr", "attach", "session:1", "block:2"])),
            Some(local)
        );
        for other in [
            json!(null),
            json!(["sh", "-c", "printf x", "rex-herdr-cli", "attach"]),
            json!(["/x/rex-herdr-cli", "ls"]),
            json!(["/x/rex-herdr-cli", "attach", "work", "block:2"]),
        ] {
            assert_eq!(attach_of(&other), None, "{other}");
        }
    }

    #[test]
    fn config_moves_actions_to_commands() {
        let base = "prefix = \"ctrl+s\"\n[ui]\naccent = \"blue\"\n[keys]\n# panes\nsplit_vertical = \"prefix+|\"\nclose_pane = [\"prefix+x\", \"alt+esc\"]\nnew_tab = \"\"\n\n[[keys.command]]\nkey = \"prefix+g\"\ntype = \"popup\"\ncommand = \"lazygit\"\n";
        let out = config_with_commands(base, "/b/rex herdr").unwrap();
        let doc: toml_edit::DocumentMut = out.parse().unwrap();
        let keys = doc["keys"].as_table().unwrap();
        for (action, ..) in ACTIONS {
            assert_eq!(keys[action].as_str(), Some(""), "{action}");
        }
        let cmds: Vec<(String, String)> = keys["command"]
            .as_array_of_tables()
            .unwrap()
            .iter()
            .map(|t| {
                (
                    t["key"].as_str().unwrap().to_owned(),
                    t["command"].as_str().unwrap().to_owned(),
                )
            })
            .collect();
        let q = "'/b/rex herdr'";
        assert_eq!(
            cmds,
            [
                ("prefix+g".to_owned(), "lazygit".to_owned()),
                ("prefix+|".into(), format!("{q} pane split right")),
                ("prefix+minus".into(), format!("{q} pane split down")),
                ("prefix+x".into(), format!("{q} pane close")),
                ("alt+esc".into(), format!("{q} pane close")),
                ("prefix+shift+x".into(), format!("{q} tab close")),
            ]
        );
        // The rest is kept, comments too.
        assert!(out.contains("accent = \"blue\"") && out.contains("# panes"));
        assert!(config_with_commands("keys = 3", "b").is_err());
        assert!(
            config_with_commands("", "b")
                .unwrap()
                .contains("pane split right")
        );
    }
}
