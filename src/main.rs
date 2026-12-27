mod action;
mod apps;
mod bar;
mod binds;
mod compositor;
mod config;
mod core;
mod git;
mod idle;
mod ipc;
mod keys;
mod layout;
mod lock;
mod mcp;
mod niri_config;
mod place;
mod projection;
mod projects;
mod restore;
mod shell;
mod system;
mod theme;

use std::path::PathBuf;

use anyhow::Result;
use clap::{Parser, Subcommand};

use self::compositor::tatami::Role;

/// A personal desktop environment
#[derive(Parser)]
#[command(version)]
struct Cli {
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run the process that holds the state
    Core,
    /// Run the process that draws
    Shell,
    /// Run the compositor of Tatami: on a console, or in a window of the current compositor
    Compositor {
        /// Also start the core and the shell: the bar, the Launchpad, and the control center
        #[arg(long)]
        shell: bool,
        /// The program that starts in the compositor. Without the shell, Mod+T starts it again.
        #[arg(last = true)]
        command: Vec<String>,
    },
    /// Lock the session, and ask for the password
    Lock {
        /// Return after the session is locked, not after it is open again
        #[arg(short = 'f', long, conflicts_with = "preview")]
        daemonize: bool,
        /// Show the lock screen in a window, and lock nothing
        #[arg(long)]
        preview: bool,
        /// Print a line after the session is locked
        #[arg(long, hide = true)]
        report: bool,
    },
    /// Ask for the password, and start a session. greetd starts this command.
    Login {
        /// A directory with the files of the sessions. The default is `wayland-sessions` in
        /// `XDG_DATA_DIRS`.
        #[arg(long)]
        sessions: Vec<PathBuf>,
        /// Show the login screen in a window, and start nothing
        #[arg(long)]
        preview: bool,
        /// Draw the screen, because the compositor runs already
        #[arg(long, hide = true)]
        screen: bool,
    },
    /// Let an AI agent use apps on its own screen. The agent starts this command as an MCP server.
    Mcp,
    /// Start an action
    Ctl {
        #[command(subcommand)]
        action: action::Action,
    },
    /// Print the niri configuration for the keys of Tatami
    NiriConfig {
        /// The command that starts Tatami
        #[arg(long, default_value = "tatami")]
        program: String,
    },
}

fn main() -> Result<()> {
    let filter = tracing_subscriber::EnvFilter::try_from_env("TATAMI_LOG")
        .unwrap_or_else(|_| "tatami=info,warn".into());
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .init();

    match Cli::parse().command {
        Cmd::Core => core::run(),
        Cmd::Shell => shell::run(),
        Cmd::Compositor { shell, command } => {
            let role = if shell { Role::Desktop } else { Role::Apps };
            compositor::tatami::run(command, role)
        }
        Cmd::Lock { preview: true, .. } => lock::preview(None),
        Cmd::Lock {
            daemonize: true, ..
        } => lock::lock_in_background(),
        Cmd::Lock { report, .. } => lock::lock(report),
        Cmd::Login {
            sessions,
            preview: true,
            ..
        } => lock::preview(Some(&sessions)),
        Cmd::Login {
            sessions,
            screen: true,
            ..
        } => lock::login_screen(&sessions),
        Cmd::Login { sessions, .. } => lock::login(&sessions),
        Cmd::Mcp => mcp::run(),
        Cmd::Ctl { action } => ipc::call(&ipc::Request::Action(action)),
        Cmd::NiriConfig { program } => {
            print!("{}", niri_config::generate(&program));
            Ok(())
        }
    }
}
