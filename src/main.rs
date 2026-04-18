//! CalD — The mpd for your CalDAV calendars
//!
//! A lightweight background daemon that syncs CalDAV calendars,
//! keeps a local cache, sends native notifications, and exposes
//! a dead-simple CLI + optional TUI.

mod caldav;
mod cli;
mod config;
mod daemon;
mod db;
mod models;
mod tui;

use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(name = "cald")]
#[command(
    about = "CalD — The mpd for your CalDAV calendars",
    long_about = "A lightweight daemon that syncs CalDAV calendars, keeps a local cache, \
                  sends native notifications for upcoming events, and exposes a CLI + TUI.\n\n\
                  Works with Nextcloud, Baïkal, iCloud, Fastmail, Radicale, and more."
)]
#[command(version)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Show today's events
    Today,

    /// Show this week's events
    Week,

    /// Show the next upcoming event (for polybar/waybar)
    Next,

    /// Add a new event
    Add {
        /// Event summary/title
        summary: String,

        /// Start time (e.g., "3pm", "2024-06-15 9am", "tomorrow 10:00")
        #[arg(short, long)]
        start: Option<String>,

        /// End time (default: 1 hour after start)
        #[arg(short, long)]
        end: Option<String>,

        /// Location
        #[arg(short, long)]
        location: Option<String>,

        /// Calendar name (default: first calendar)
        #[arg(short, long)]
        calendar: Option<String>,

        /// All-day event
        #[arg(short = 'A', long)]
        all_day: bool,
    },

    /// Delete an event by UID
    Delete {
        /// Event UID to delete (use `cald search` to find UIDs)
        uid: String,

        /// Delete from the CalDAV server as well (not just local cache)
        #[arg(short, long)]
        remote: bool,
    },

    /// Edit an existing event
    Edit {
        /// Event UID to edit (use `cald search` to find UIDs)
        uid: String,

        /// New summary/title
        #[arg(short = 'S', long)]
        summary: Option<String>,

        /// New start time
        #[arg(short, long)]
        start: Option<String>,

        /// New end time
        #[arg(short, long)]
        end: Option<String>,

        /// New location
        #[arg(short, long)]
        location: Option<String>,

        /// Push changes to the CalDAV server
        #[arg(short, long)]
        remote: bool,
    },

    /// Search events by text
    Search {
        /// Search query
        query: String,
    },

    /// Show sync status and cache info
    Status,

    /// Run a one-time sync with the CalDAV server
    Sync,

    /// Start the background daemon (sync + notifications)
    Daemon {
        /// Run in foreground (don't fork)
        #[arg(short, long, default_value_t = true)]
        foreground: bool,
    },

    /// Open the interactive TUI agenda viewer
    Tui,

    /// Create default config file
    Setup,
}

#[tokio::main]
async fn main() {
    // Initialize logging
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("cald=info")),
        )
        .init();

    let cli = Cli::parse();

    let result = match cli.command {
        Commands::Today => cli::cmd_today(),
        Commands::Week => cli::cmd_week(),
        Commands::Next => cli::cmd_next(),
        Commands::Add {
            summary,
            start,
            end,
            location,
            calendar,
            all_day,
        } => cli::cmd_add(
            &summary,
            start.as_deref(),
            end.as_deref(),
            location.as_deref(),
            calendar.as_deref(),
            all_day,
        ),
        Commands::Delete { uid, remote } => cli::cmd_delete(&uid, remote),
        Commands::Edit {
            uid,
            summary,
            start,
            end,
            location,
            remote,
        } => cli::cmd_edit(
            &uid,
            summary.as_deref(),
            start.as_deref(),
            end.as_deref(),
            location.as_deref(),
            remote,
        ),
        Commands::Search { query } => cli::cmd_search(&query),
        Commands::Status => cli::cmd_status(),
        Commands::Sync => cli::cmd_sync(),
        Commands::Daemon { .. } => {
            let cfg = match config::load_config() {
                Ok(c) => c,
                Err(e) => {
                    eprintln!("Error loading config: {}", e);
                    eprintln!("Run `cald setup` first.");
                    std::process::exit(1);
                }
            };
            daemon::run_daemon(cfg)
                .await
                .map_err(|e| e as Box<dyn std::error::Error>)
        }
        Commands::Tui => tui::run_tui().map_err(|e| e as Box<dyn std::error::Error>),
        Commands::Setup => cli::cmd_setup(),
    };

    if let Err(e) = result {
        eprintln!("Error: {}", e);
        std::process::exit(1);
    }
}
