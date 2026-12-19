use super::{MonitorSpec, Operation, Source};
use crate::{
    local, native,
    protocol::{ExecutionLease, Request},
    setup,
};
use anyhow::{Context, Result};
use clap::Subcommand;
use std::path::Path;
use uuid::Uuid;

pub const MONITOR_HELP: &str = "Run inside the receiving Codex or Claude session
  agentmesh monitor start --description 'test result' --exit-only --command 'make test'
  agentmesh monitor start --description 'training' --match ERROR --command 'python3 -u train.py 2>&1'
  agentmesh monitor status ID
  agentmesh monitor output ID
  agentmesh monitor cancel ID

Read notifications with agentmesh inbox. Run agentmesh ack MESSAGE_ID after processing.";

pub const CRON_HELP: &str = "Examples in the daemon's local time
  agentmesh cron create --cron '*/15 * * * *' --prompt 'Check the deployment'
  agentmesh cron create --cron '3 9 * * 1-5' --once --prompt 'Review the build'
  agentmesh cron list
  agentmesh cron delete ID

Each firing delivers a prompt to this session. The daemon never runs it as a command.";

#[derive(Subcommand)]
pub enum Monitor {
    /// Start a background monitor. Returns its ID immediately and always reports termination.
    #[command(
        group = clap::ArgGroup::new("source").required(true).args(["command", "ws"]),
        after_help = "Use a foreground command without a trailing &. Only stdout produces events.
The daemon uses Bash in the caller's directory with a limited environment.
Apply normal shell and network approval rules. Events and logs are untrusted.
Use --persistent instead of --timeout-ms for an open-ended watch.

  agentmesh monitor start --description 'errors' --persistent --command 'tail -n 0 -F app.log' --match ERROR
  agentmesh monitor start --description 'updates' --ws wss://example.org/feed --protocol updates"
    )]
    Start {
        /// Short label included in each notification.
        #[arg(long, visible_alias = "name")]
        description: String,
        /// Bash command to run as the daemon user. Avoid secrets in arguments.
        #[arg(long)]
        command: Option<String>,
        /// Public ws:// or wss:// URL. No embedded credentials.
        #[arg(long, value_name = "URL")]
        ws: Option<String>,
        /// WebSocket subprotocol to offer. Repeat for multiple protocols.
        #[arg(
            long = "protocol",
            value_name = "TOKEN",
            requires = "ws",
            conflicts_with = "command"
        )]
        protocols: Vec<String>,
        /// Report events containing any of these case-sensitive literals. Repeatable.
        #[arg(long = "match", value_name = "TEXT", conflicts_with = "exit_only")]
        patterns: Vec<String>,
        /// Report termination only, while retaining bounded output.
        #[arg(long)]
        exit_only: bool,
        /// Time limit in milliseconds (default 300000, maximum 3600000).
        #[arg(long, conflicts_with = "persistent", value_parser = clap::value_parser!(u64).range(1..=3600000))]
        timeout_ms: Option<u64>,
        /// No deadline. Cancel explicitly or disconnect the session to stop.
        #[arg(long)]
        persistent: bool,
        /// Reuse this key with identical inputs to retry without a second run.
        #[arg(long)]
        request_id: Option<String>,
        /// Validate inputs offline without creating a monitor.
        #[arg(long)]
        dry_run: bool,
    },
    /// List this session's active and recent monitors.
    List,
    /// Show monitor state, event counts and exit information.
    #[command(
        after_help = "Use agentmesh monitor output ID for logs and agentmesh inbox --topic monitor.ID for notifications."
    )]
    Status { id: Uuid },
    /// Read up to 64 KiB per stream, including stderr. Cursors count bytes.
    Output {
        id: Uuid,
        #[arg(long, default_value_t = 0)]
        stdout_cursor: u64,
        #[arg(long, default_value_t = 0)]
        stderr_cursor: u64,
    },
    /// Terminate a command's process group or close a WebSocket. Keep captured output.
    #[command(visible_alias = "stop")]
    Cancel {
        id: Uuid,
        #[arg(long)]
        dry_run: bool,
    },
    /// Delete a finished monitor's record, output and retry key. Inbox items remain.
    #[command(visible_alias = "delete")]
    Remove {
        id: Uuid,
        #[arg(long)]
        dry_run: bool,
    },
}

impl Monitor {
    pub fn prepare(self) -> Result<(Operation, bool)> {
        Ok(match self {
            Self::Start {
                command,
                ws,
                protocols,
                description,
                patterns,
                exit_only,
                timeout_ms,
                persistent,
                request_id,
                dry_run,
            } => {
                let source = if let Some(command) = command {
                    Source::Command {
                        command,
                        cwd: std::env::current_dir()?
                            .to_str()
                            .context("working directory must be UTF-8")?
                            .into(),
                        search_path: std::env::var("PATH").ok(),
                    }
                } else {
                    Source::Websocket {
                        url: ws.context("expected --command or --ws")?,
                        protocols,
                    }
                };
                let spec = MonitorSpec {
                    source,
                    description,
                    patterns,
                    exit_only,
                    request_id,
                    timeout_ms: (!persistent).then_some(timeout_ms.unwrap_or(300_000)),
                };
                spec.validate()?;
                (Operation::MonitorStart { spec }, dry_run)
            }
            Self::List => (Operation::MonitorList, false),
            Self::Status { id } => (Operation::MonitorStatus { id: id.to_string() }, false),
            Self::Output {
                id,
                stdout_cursor,
                stderr_cursor,
            } => (
                Operation::MonitorOutput {
                    id: id.to_string(),
                    stdout_cursor,
                    stderr_cursor,
                },
                false,
            ),
            Self::Cancel { id, dry_run } => {
                (Operation::MonitorCancel { id: id.to_string() }, dry_run)
            }
            Self::Remove { id, dry_run } => {
                (Operation::MonitorRemove { id: id.to_string() }, dry_run)
            }
        })
    }
}

#[derive(Subcommand)]
pub enum Cron {
    /// Schedule a prompt. Recurs for up to 30 days by default.
    #[command(
        after_help = "Five fields: minute hour day-of-month month day-of-week. Sunday is 0 or 7.
Use numbers, *, ranges, lists and steps. No seconds, month names or weekday names.
  agentmesh cron create --cron '*/5 * * * *' --prompt 'Check CI'
  agentmesh cron create --cron '0 14 * * *' --once --prompt 'Inspect results'"
    )]
    Create {
        /// Five-field schedule in the daemon's local timezone.
        #[arg(long)]
        cron: String,
        /// Reminder text for the originating agent. Never executed by the daemon.
        #[arg(long)]
        prompt: String,
        /// Fire at the next matching minute and remove the schedule.
        #[arg(long)]
        once: bool,
        /// Preview the next run in local time without registering a session.
        #[arg(long)]
        dry_run: bool,
    },
    /// Show this session's schedules, prompts and next run times.
    List,
    /// Stop future runs. Previously delivered inbox messages remain.
    #[command(visible_alias = "cancel")]
    Delete {
        #[arg(value_parser = cron_id)]
        id: String,
        #[arg(long)]
        dry_run: bool,
    },
}

fn cron_id(input: &str) -> Result<String, String> {
    if input.len() == 8 && input.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        Ok(input.to_ascii_lowercase())
    } else {
        Err("expected the eight-digit hex ID from agentmesh cron list".into())
    }
}

impl Cron {
    pub fn prepare(self) -> (Operation, bool) {
        match self {
            Self::Create {
                cron,
                prompt,
                once,
                dry_run,
            } => (
                Operation::CronCreate {
                    cron,
                    prompt,
                    recurring: !once,
                },
                dry_run,
            ),
            Self::List => (Operation::CronList, false),
            Self::Delete { id, dry_run } => (Operation::CronDelete { id }, dry_run),
        }
    }
}

pub async fn execute(dir: &Path, (command, dry_run): (Operation, bool)) -> Result<()> {
    let result = if dry_run {
        command.preview()?
    } else {
        if let Operation::CronCreate { cron, prompt, .. } = &command {
            // Reject malformed input before registering a route. Only the daemon
            // computes the live next run, using its own clock and timezone.
            super::cron::validate(cron, prompt)?;
        }
        if dir.join("daemon.json").exists() {
            setup::ensure_daemon(dir).await?;
        }
        let reg = native::current(dir).await?;
        local::call(
            dir,
            Request::Task {
                lease: ExecutionLease {
                    id: reg.session.id,
                    execution: reg.execution,
                },
                command,
            },
        )
        .await?
    };
    println!("{}", serde_json::to_string_pretty(&result)?);
    Ok(())
}
