mod agent;
mod attach;
mod control;
mod data;
mod desktop;
mod dump;
mod herdr;
mod hidden;
mod keys;
mod ls;
mod queries;
mod rex;
mod stream;
mod sync;
mod target;
mod theme;

use anyhow::Result;
use clap::{Parser, Subcommand};

/// Rex sessions inside Herdr. See docs/SPEC.md.
#[derive(Parser)]
#[command(version)]
struct Cli {
    /// Rex server: `unix:///path/server.sock`, `wss://host`, `https://host`
    /// or a bare `host[:port]` such as `studio.tail1234.ts.net`. Defaults to
    /// `$REX_SERVER`, else the local server.
    #[arg(short = 'S', long, global = true, env = "REX_SERVER")]
    server: Option<String>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// List sessions, windows, layouts and blocks
    Ls {
        /// Print the raw views as JSON
        #[arg(long)]
        json: bool,
    },
    /// Show a Rex terminal in this terminal, interactively
    Attach {
        /// Session label or ID
        session: String,
        /// Block label or ID (last 6 hex digits are enough)
        block: String,
        /// When to take the terminal's size from other clients
        #[arg(long, value_enum, default_value_t = attach::Own::Start)]
        own: attach::Own,
    },
    /// Mirror this Rex server into a Herdr session; layout changes made in
    /// Herdr become Rex calls
    Sync {
        /// The dedicated Herdr session to mirror into
        #[arg(long, default_value = "rex-local")]
        herdr_session: String,
        /// Mirror only these Rex sessions: ID, label, or label glob such as
        /// 'rh-*' (`*` any characters, `?` one), checked again as sessions
        /// appear or are renamed. For testing without taking over sessions
        /// in use elsewhere. `$REX_HERDR_ONLY` gives a comma-separated list.
        #[arg(long, env = "REX_HERDR_ONLY", value_delimiter = ',')]
        only: Vec<String>,
        /// Keep this Rex session's label in sync with its terminal directory.
        /// Repeat for multiple full session IDs, or set $REX_HERDR_FOLLOW_CWD
        /// to a comma-separated list. Sessions with multiple panes are skipped.
        #[arg(long, env = "REX_HERDR_FOLLOW_CWD", value_delimiter = ',')]
        follow_cwd: Vec<String>,
    },
    /// Compare Herdr with Rex: exit 0 if the mirror matches, 1 if not
    Verify {
        #[arg(long, default_value = "rex-local")]
        herdr_session: String,
        /// Check only these Rex sessions (ID, label or label glob)
        #[arg(long)]
        only: Vec<String>,
    },
    /// List Rex sessions hidden from Herdr (their workspace was closed)
    Hidden {
        #[arg(long, default_value = "rex-local")]
        herdr_session: String,
    },
    /// Mirror a hidden Rex session again
    Unhide {
        /// Session label or ID
        session: String,
        #[arg(long, default_value = "rex-local")]
        herdr_session: String,
    },
    /// Split or close the focused Herdr pane's Rex block, for Herdr
    /// keybindings (Herdr's own action in other panes)
    Pane {
        #[command(subcommand)]
        action: keys::PaneAction,
    },
    /// New or close a Rex window from the focused Herdr tab, for Herdr
    /// keybindings (Herdr's own action in other tabs)
    Tab {
        #[command(subcommand)]
        action: keys::TabAction,
    },
    /// Herdr keybindings that call Rex
    Keys {
        #[command(subcommand)]
        action: keys::KeysAction,
    },
    /// Record a terminal block's raw stream and report how it splits (read-only)
    Dump {
        /// Session label or ID
        session: String,
        /// Block label or ID (last 6 hex digits are enough)
        block: String,
        /// How long to record
        #[arg(long, default_value_t = 3)]
        secs: u64,
        /// Write the raw stream to this file
        #[arg(long)]
        out: Option<String>,
        /// Drop the connection after 1 s and resume it
        #[arg(long)]
        test_resume: bool,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    let server = cli.server.filter(|s| !s.is_empty());
    let endpoint = rex::Endpoint::resolve(server.as_deref())?;
    // Panes `sync` creates run `attach` in Herdr's environment, not ours:
    // name the server on their command line unless it is the local default.
    let pane_server = server.as_ref().map(|_| endpoint.to_string());
    match cli.cmd {
        Cmd::Ls { json } => ls::run(&endpoint, json).await,
        Cmd::Attach {
            session,
            block,
            own,
        } => {
            // Exit explicitly: the stdin thread would otherwise keep the
            // process alive until the next key press.
            let code = match attach::run(&endpoint, &session, &block, own).await {
                Ok(()) => 0,
                Err(e) => {
                    eprintln!("rex-herdr-cli attach: {e:#}");
                    1
                }
            };
            std::process::exit(code)
        }
        Cmd::Sync {
            herdr_session,
            only,
            follow_cwd,
        } => {
            sync::run(
                &endpoint,
                pane_server.as_deref(),
                &herdr_session,
                only,
                follow_cwd,
            )
            .await
        }
        Cmd::Verify {
            herdr_session,
            only,
        } => {
            let diffs =
                sync::verify(&endpoint, pane_server.as_deref(), &herdr_session, only).await?;
            std::process::exit(if diffs == 0 { 0 } else { 1 })
        }
        Cmd::Hidden { herdr_session } => hidden::list(&endpoint, &herdr_session).await,
        Cmd::Unhide {
            session,
            herdr_session,
        } => hidden::unhide(&endpoint, &herdr_session, &session).await,
        Cmd::Pane { action } => keys::pane(action).await,
        Cmd::Tab { action } => keys::tab(action).await,
        Cmd::Keys { action } => keys::keys(action),
        Cmd::Dump {
            session,
            block,
            secs,
            out,
            test_resume,
        } => {
            dump::run(
                &endpoint,
                &session,
                &block,
                secs,
                out.as_deref(),
                test_resume,
            )
            .await
        }
    }
}
