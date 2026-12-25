mod action;
mod apps;
mod bar;
mod compositor;
mod config;
mod core;
mod git;
mod ipc;
mod keys;
mod layout;
mod niri_config;
mod place;
mod projection;
mod projects;
mod shell;
mod system;
mod theme;

use anyhow::Result;
use clap::{Parser, Subcommand};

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
        Cmd::Compositor { shell, command } => compositor::tatami::run(command, shell),
        Cmd::Ctl { action } => ipc::call(&ipc::Request::Action(action)),
        Cmd::NiriConfig { program } => {
            print!("{}", niri_config::generate(&program));
            Ok(())
        }
    }
}
