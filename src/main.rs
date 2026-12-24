mod daemon;
mod execution;
mod local;
mod native;
mod network;
mod onboard;
mod protocol;
mod relay_dns;
mod setup;
#[cfg(feature = "share")]
mod share;
mod skill;
mod store;
mod tasks;
mod user_service;
mod wake;
mod workspace_files;

use anyhow::{Context, Result, ensure};
use clap::{Parser, Subcommand};
use protocol::*;
use serde_json::{Value, json};
use std::path::PathBuf;

#[derive(Parser)]
#[command(
    version,
    about = "Send messages, monitor events and schedule prompts for Codex and Claude sessions",
    after_help = "Install the optional AgentMesh skill
  agentmesh skill install --global

Run inside each native session
  agentmesh whoami               Register this session and show its ID
  agentmesh sessions             Find local recipients
  agentmesh send SESSION 'Hi'    Use node/SESSION across machines
  agentmesh monitor --help       Run a command or watch a WebSocket
  agentmesh cron --help          Schedule prompts for this session
  agentmesh inbox                Read pending messages
  agentmesh reply ID 'Done'      Reply to a message
  agentmesh ack ID               Confirm it was processed

Use agentmesh session inspect to check delivery and agentmesh event --help for subscriptions."
)]
struct Cli {
    /// Use the daemon's data directory.
    #[arg(long, global = true, env = "AGENTMESH_DATA_DIR")]
    data_dir: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}
#[derive(Subcommand)]
enum Command {
    /// Share files, short links and collaborative notes without the agent daemon.
    #[cfg(feature = "share")]
    Share(share::Args),
    /// Show local delivery routes. Use session list for offline and remote sessions.
    Sessions,
    /// Register the native session. Codex entry is inferred from CODEX_HOME.
    #[command(
        after_help = "Supported entries: codex, tcodex, codex-proxy, codex-proxy2, claude, tclaude.
Set AGENTMESH_ENTRY for an ambiguous environment. Each session ID belongs to one entry."
    )]
    Whoami,
    /// Send to a local session ID or a remote node/session address.
    Send { session: String, text: String },
    /// Read pending messages. Use ack to clear processed IDs.
    #[command(
        after_help = "One reminder per session until you read or acknowledge new messages.
Later arrivals stay silent until then. A partial read keeps older pages quiet.
Run agentmesh ack ID... after processing each page, then repeat agentmesh inbox until empty."
    )]
    Inbox {
        /// Only local events from this exact topic.
        #[arg(long)]
        topic: Option<String>,
        /// Only events from this subscription.
        #[arg(long)]
        subscription_id: Option<String>,
        /// Maximum number of messages (1..100).
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    /// Reply to the original sender in the same conversation.
    Reply { id: String, text: String },
    /// Acknowledge one or more processed message IDs.
    Ack {
        #[arg(required = true)]
        ids: Vec<String>,
    },
    /// Subscribe the current session to an exact topic.
    Subscribe { topic: String },
    /// Remove a subscription from the current session.
    Unsubscribe { topic: String },
    /// List this session's subscriptions.
    Subscriptions,
    /// Watch command output or a WebSocket and notify this session.
    #[command(subcommand, after_help = tasks::cli::MONITOR_HELP)]
    Monitor(tasks::cli::Monitor),
    /// Schedule one-time or recurring prompts for this session.
    #[command(subcommand, after_help = tasks::cli::CRON_HELP)]
    Cron(tasks::cli::Cron),
    /// Read or install the bundled AgentMesh skill without a daemon.
    #[command(subcommand, visible_alias = "skills", after_help = skill::HELP)]
    Skill(skill::Command),
    /// Stop native delivery until this session uses AgentMesh again.
    Disconnect,
    /// Publish directories and manage access on this machine.
    #[command(subcommand)]
    Workspace(WorkspaceCommand),
    /// Operate an authorized workspace over iroh. All output is JSON.
    #[command(subcommand)]
    Remote(RemoteCommand),
    /// Create a one-time invitation for another machine.
    #[command(subcommand)]
    Invite(InviteCommand),
    /// Join using a private invitation read from stdin, a file, or AGENTMESH_INVITE_CODE.
    Join {
        /// Read a private invitation from this file instead of stdin.
        #[arg(long)]
        code_file: Option<PathBuf>,
        /// Home directory containing the CLI configuration files.
        #[arg(long)]
        config_root: Option<PathBuf>,
        /// Display name for this machine.
        #[arg(long)]
        name: Option<String>,
        /// Skip OS user-service installation when redeeming a bootstrap invitation.
        #[arg(long)]
        no_service: bool,
    },
    /// Install the CLI and daemon. Clean up older AgentMesh integrations.
    Setup {
        /// Home directory containing the CLI configuration files.
        #[arg(long)]
        config_root: Option<PathBuf>,
        /// Display name for this machine.
        #[arg(long)]
        name: Option<String>,
        /// Preview configuration changes without writing files.
        #[arg(long)]
        dry_run: bool,
        /// Write configuration without starting the daemon.
        #[arg(long)]
        config_only: bool,
    },
    /// Check connectivity to the configured relay.
    #[command(subcommand)]
    Relay(RelayCommand),
    /// Run or stop the local service.
    #[command(subcommand)]
    Daemon(Daemon),
    /// Manage trusted machines and public tickets.
    #[command(subcommand)]
    Peer(Peer),
    /// Discover native sessions, inspect delivery or pause reminders.
    #[command(subcommand, after_help = "agentmesh session inspect UUID")]
    Session(SessionCommand),
    /// Advanced operations using an explicit private credential file.
    #[command(
        subcommand,
        after_help = "For the current session use agentmesh inbox and agentmesh ack ID.
For scripts use agentmesh message ack --credential-file FILE --message ID."
    )]
    Message(MessageCommand),
    /// Subscribe local sessions to events, or publish an event from this machine.
    #[command(
        subcommand,
        after_help = "Try a local event
  agentmesh event subscribe build.done --session UUID
  echo done | agentmesh event publish build.done
  agentmesh session inspect UUID

Omit --session inside a native session. Use agentmesh inbox --topic build.done."
    )]
    Event(EventCommand),
    /// Manage named sets of recipient addresses.
    #[command(subcommand)]
    Group(GroupCommand),
    /// Show daemon version and local node status.
    Status,
}

#[derive(Subcommand)]
enum WorkspaceCommand {
    /// Publish an existing directory without granting remote access.
    Add {
        /// Local workspace name.
        #[arg(long)]
        name: String,
        /// Existing directory to publish.
        #[arg(long)]
        path: PathBuf,
    },
    /// List locally published workspaces and grants.
    List,
    /// Replace a machine's grant, including read access.
    Grant {
        /// Local workspace name.
        #[arg(long)]
        name: String,
        /// Paired machine ID from peer list.
        #[arg(long)]
        peer: String,
        /// Allow file writes in this workspace.
        #[arg(long)]
        write: bool,
        /// Allow commands with this daemon account's permissions (not sandboxed).
        #[arg(long)]
        execute: bool,
    },
    /// Revoke access and cancel this machine's active jobs in the workspace.
    Revoke {
        /// Local workspace name.
        #[arg(long)]
        name: String,
        /// Paired machine ID from peer list.
        #[arg(long)]
        peer: String,
    },
    /// Unpublish a workspace and cancel active jobs while keeping files intact.
    Remove {
        /// Local workspace name.
        #[arg(long)]
        name: String,
    },
    /// Delete completed job records and output. Removed request IDs can run again.
    Prune,
}

#[derive(Subcommand)]
enum RemoteCommand {
    /// Discover authorized workspaces. Omit --node to query all paired machines.
    List {
        /// Target machine ID.
        #[arg(long)]
        node: Option<String>,
    },
    /// List up to 200 entries without following symlinks.
    Files {
        /// Target machine ID.
        #[arg(long)]
        node: String,
        /// Workspace name from remote list.
        #[arg(long)]
        workspace: String,
        /// Path relative to the workspace root.
        #[arg(long, default_value = ".")]
        path: String,
    },
    /// Read a UTF-8 file (64 KiB maximum), including its SHA-256.
    Read {
        /// Target machine ID.
        #[arg(long)]
        node: String,
        /// Workspace name from remote list.
        #[arg(long)]
        workspace: String,
        /// Path relative to the workspace root.
        #[arg(long)]
        path: String,
    },
    /// Atomically create or replace a UTF-8 file. Read first to obtain its hash.
    Write {
        /// Target machine ID.
        #[arg(long)]
        node: String,
        /// Workspace name from remote list.
        #[arg(long)]
        workspace: String,
        /// Path relative to the workspace root.
        #[arg(long)]
        path: String,
        /// Read replacement text from this local file.
        #[arg(long)]
        content_file: PathBuf,
        /// Hash from remote read. Omit when creating a new file.
        #[arg(long)]
        expected_sha256: Option<String>,
    },
    /// Search UTF-8 files for literal text, with bounded results.
    Search {
        /// Target machine ID.
        #[arg(long)]
        node: String,
        /// Workspace name from remote list.
        #[arg(long)]
        workspace: String,
        /// Path relative to the workspace root.
        #[arg(long, default_value = ".")]
        path: String,
        /// Literal search text.
        #[arg(long)]
        query: String,
    },
    /// Start a job. Retry with the same request ID after an uncertain response.
    Execute {
        /// Target machine ID.
        #[arg(long)]
        node: String,
        /// Workspace name from remote list.
        #[arg(long)]
        workspace: String,
        /// Path relative to the workspace root.
        #[arg(long, default_value = ".")]
        path: String,
        /// Command to execute in the remote workspace.
        #[arg(long)]
        command: String,
        /// Unique ID for this job. Reuse it only for retries.
        #[arg(long)]
        request_id: String,
        /// Maximum runtime in seconds.
        #[arg(long, default_value_t = 300)]
        timeout_seconds: u64,
    },
    /// Read job status and output from byte cursors. Use --node local for administration.
    Job {
        /// Target machine ID.
        #[arg(long)]
        node: String,
        /// Job ID returned by remote execute.
        #[arg(long)]
        job: String,
        /// Start reading standard output at this byte offset.
        #[arg(long, default_value_t = 0)]
        stdout_cursor: u64,
        /// Start reading standard error at this byte offset.
        #[arg(long, default_value_t = 0)]
        stderr_cursor: u64,
    },
    /// List the most recent 100 jobs belonging to this machine.
    Jobs {
        /// Target machine ID.
        #[arg(long)]
        node: String,
        /// Workspace name from remote list.
        #[arg(long)]
        workspace: String,
    },
    /// Cancel a job and kill its process group.
    Cancel {
        /// Target machine ID.
        #[arg(long)]
        node: String,
        /// Job ID returned by remote execute.
        #[arg(long)]
        job: String,
    },
}

#[derive(Subcommand)]
enum InviteCommand {
    /// Create a single-use invitation, valid for ten minutes by default.
    Create {
        /// Invitation lifetime in seconds.
        #[arg(long, default_value_t = 600)]
        ttl_seconds: u64,
        /// Include private relay configuration and a dedicated controller workspace grant.
        #[arg(long)]
        bootstrap: bool,
    },
}

#[derive(Subcommand)]
enum RelayCommand {
    /// Wait up to 12 seconds for an authenticated relay connection.
    Check,
}
#[derive(Subcommand)]
enum Daemon {
    /// Gracefully stop the local daemon without affecting remote peers.
    Stop,
    /// Run the foreground daemon. Use launchd/systemd to supervise it.
    Run {
        /// Display name for this machine.
        #[arg(long)]
        name: String,
        /// Use this relay URL.
        #[arg(long, conflicts_with = "no_relay")]
        relay_url: Option<String>,
        /// Private file containing a single relay access token.
        #[arg(long, env = "AGENTMESH_RELAY_TOKEN_FILE", requires = "relay_url")]
        relay_token_file: Option<PathBuf>,
        /// Use direct connections only.
        #[arg(long)]
        no_relay: bool,
        /// Route traffic through the configured relay only.
        #[arg(long, conflicts_with = "no_relay", requires = "relay_url")]
        relay_only: bool,
        /// Local IP address and port to listen on.
        #[arg(long, default_value = "0.0.0.0:43291")]
        bind_addr: String,
        /// Use this DNS server for relay hostnames instead of system DNS. No public fallback.
        #[arg(long)]
        dns_server: Option<std::net::SocketAddr>,
        /// Pin the configured relay hostname to this IP, retaining TLS verification.
        #[arg(long, requires="relay_url", conflicts_with_all=["dns_server","no_relay"])]
        relay_resolve: Option<std::net::IpAddr>,
    },
}
#[derive(Subcommand)]
enum Peer {
    /// Export a public pairing ticket without secrets.
    Ticket,
    /// Trust a public ticket. Both machines must import each other's tickets.
    Add {
        /// Public ticket printed by peer ticket.
        #[arg(long, conflicts_with = "ticket_file")]
        ticket: Option<String>,
        /// Read the public ticket from a file.
        #[arg(long, required_unless_present = "ticket")]
        ticket_file: Option<PathBuf>,
    },
    /// List trusted machines.
    List,
}
#[derive(Subcommand)]
enum SessionCommand {
    /// Show local bindings, topics and unacknowledged counts. Optionally specify one UUID.
    #[command(
        after_help = "Without UUID, shows up to 200 active, subscribed or pending sessions.
stale_subscription means offline. Use event move for future events.
submitted means queued once. Read messages stay silent even before acknowledgement.
Times are Unix milliseconds. A paused session still receives messages."
    )]
    Inspect {
        /// Session ID from AgentMesh whoami.
        #[arg(value_name = "UUID")]
        session: Option<String>,
    },
    /// Pause native reminders for a session. Incoming messages are kept.
    Pause {
        /// Session ID from AgentMesh whoami.
        #[arg(value_name = "UUID")]
        session: String,
    },
    /// Resume eligible reminders. Already submitted or read messages stay silent.
    Resume {
        /// Session ID from AgentMesh whoami.
        #[arg(value_name = "UUID")]
        session: String,
    },
    /// Discover local sessions and sessions on paired machines.
    List {
        /// Target machine ID.
        #[arg(long)]
        node: Option<String>,
        /// Continue from the previous page cursor.
        #[arg(long, requires = "node")]
        after: Option<String>,
    },
}
#[derive(Subcommand)]
enum MessageCommand {
    /// Send using a session's private execution credential file.
    Send {
        /// Private session registration file.
        #[arg(long)]
        credential_file: PathBuf,
        /// Full node/session address. Repeat for multiple recipients.
        #[arg(long, required_unless_present = "group", conflicts_with = "group")]
        to: Vec<String>,
        /// Named group instead of individual addresses.
        #[arg(long)]
        group: Option<String>,
        /// Read UTF-8 text from a file (up to 64 KiB).
        #[arg(long)]
        body_file: PathBuf,
        /// Conversation ID to keep replies together.
        #[arg(long)]
        conversation: Option<String>,
        /// Original message ID when replying.
        #[arg(long)]
        reply_to: Option<String>,
    },
    /// Read unacknowledged messages. Use ack after accepting them.
    Inbox {
        /// Only local events matching this exact topic.
        #[arg(long)]
        topic: Option<String>,
        /// Only events from the subscription ID shown by event list.
        #[arg(long)]
        subscription_id: Option<String>,
        /// Private session registration file.
        #[arg(long)]
        credential_file: PathBuf,
        /// Maximum unacknowledged messages to read (1 to 100).
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    /// Confirm accepted message IDs. Repeat --message for multiple IDs.
    Ack {
        /// Private session registration file.
        #[arg(long)]
        credential_file: PathBuf,
        /// Accepted message UUID.
        #[arg(long, required = true)]
        message: Vec<String>,
    },
    /// Show the last 100 outgoing deliveries and errors.
    Deliveries,
}
#[derive(Subcommand)]
enum EventCommand {
    /// Move one exact subscription. Existing messages stay in the source session.
    #[command(after_help = "agentmesh event move build.done --from OLD_UUID --to NEW_UUID")]
    Move {
        /// Source session UUID.
        #[arg(long)]
        from: String,
        /// Destination session UUID from whoami.
        #[arg(long)]
        to: String,
        topic: String,
    },
    /// Subscribe a session to an exact topic.
    #[command(after_help = "agentmesh event subscribe build.done --session UUID
Repeat to get the same subscription ID. Use event list to see all IDs.")]
    Subscribe {
        /// Local UUID from whoami. Defaults to this session.
        #[arg(long)]
        session: Option<String>,
        /// Exact topic such as build.done. No wildcards.
        topic: String,
    },
    /// Stop future delivery to this session for a topic.
    Unsubscribe {
        /// Local UUID from whoami. Defaults to this session.
        #[arg(long)]
        session: Option<String>,
        /// Exact topic such as build.done. No wildcards.
        topic: String,
    },
    /// List the topics subscribed to by this local session.
    List {
        /// Local UUID from whoami. Defaults to this session.
        #[arg(long)]
        session: Option<String>,
    },
    /// Publish text to subscribers. Reads stdin if --body-file is omitted.
    #[command(after_help = "echo done | agentmesh event publish build.done
An empty recipients list means no local subscription matched.")]
    Publish {
        /// Exact topic such as build.done. No wildcards.
        topic: String,
        /// Read UTF-8 text from a file (up to 64 KiB).
        #[arg(long)]
        body_file: Option<PathBuf>,
    },
}
#[derive(Subcommand)]
enum GroupCommand {
    /// Replace group membership. Repeat --member for each address.
    Set {
        /// Local group name.
        #[arg(long)]
        name: String,
        /// Full node/session address.
        #[arg(long, required = true)]
        member: Vec<String>,
    },
    /// List named groups.
    List {
        /// Continue from the previous page cursor.
        #[arg(long)]
        after: Option<String>,
    },
}

#[tokio::main]
async fn main() {
    unsafe {
        libc::umask(0o077);
    }
    let cli = Cli::parse();
    if let Err(error) = execute(cli).await {
        eprintln!("{}", json!({"ok":false,"error":format!("{error:#}")}));
        std::process::exit(1);
    }
}

async fn execute(cli: Cli) -> Result<()> {
    let dir = cli.data_dir.unwrap_or_else(|| {
        dirs::data_local_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("agentmesh")
    });
    let dir = std::path::absolute(dir)?;
    if matches!(
        &cli.command,
        Command::Workspace(_)
            | Command::Remote(_)
            | Command::Event(_)
            | Command::Session(_)
            | Command::Sessions
            | Command::Whoami
            | Command::Send { .. }
            | Command::Inbox { .. }
            | Command::Reply { .. }
            | Command::Ack { .. }
            | Command::Subscribe { .. }
            | Command::Unsubscribe { .. }
            | Command::Subscriptions
            | Command::Disconnect
    ) && dir.join("daemon.json").exists()
    {
        setup::ensure_daemon(&dir).await?;
    }
    let request = match cli.command {
        #[cfg(feature = "share")]
        Command::Share(args) => return share::run(dir.join("share"), args).await,
        Command::Skill(command) => return command.execute(),
        Command::Monitor(command) => return tasks::cli::execute(&dir, command.prepare()?).await,
        Command::Cron(command) => return tasks::cli::execute(&dir, command.prepare()).await,
        Command::Sessions => {
            let mut report = local::call(&dir, Request::Inspect { session: None }).await?;
            let rows = report["sessions"]
                .as_array_mut()
                .context("missing session list")?;
            rows.retain(|row| row["online"] == true && row["attached"] == true);
            for row in rows {
                *row =
                    json!({"id": row["session"], "entry": row["harness"], "paused": row["paused"]});
            }
            println!("{}", serde_json::to_string_pretty(&report)?);
            return Ok(());
        }
        Command::Whoami => {
            println!(
                "{}",
                serde_json::to_string_pretty(&native::current(&dir).await?.session)?
            );
            return Ok(());
        }
        Command::Send { session, text } => {
            let reg = native::current(&dir).await?;
            let to = if session.contains('/') {
                session
            } else {
                let (node, _) = split_address(&reg.session.address)?;
                format!("{node}/{}", uuid::Uuid::parse_str(&session)?)
            };
            Request::Send(Outgoing {
                from: reg.session.id,
                execution: reg.execution,
                to: vec![to],
                body: text,
                group: None,
                conversation: None,
                reply_to: None,
            })
        }
        Command::Inbox {
            topic,
            subscription_id,
            limit,
        } => {
            let reg = native::current(&dir).await?;
            Request::Inbox {
                id: reg.session.id,
                execution: reg.execution,
                topic,
                subscription_id,
                limit,
            }
        }
        Command::Reply { id, text } => {
            let reg = native::current(&dir).await?;
            Request::Reply {
                lease: ExecutionLease {
                    id: reg.session.id,
                    execution: reg.execution,
                },
                message: id,
                body: text,
            }
        }
        Command::Ack { ids } => {
            let reg = native::current(&dir).await?;
            Request::Ack {
                id: reg.session.id,
                execution: reg.execution,
                messages: ids,
            }
        }
        Command::Disconnect => {
            let reg = native::current(&dir).await?;
            Request::Retire {
                id: reg.session.id,
                execution: reg.execution,
            }
        }
        Command::Subscribe { topic } => Request::Event {
            command: LocalEvent::Subscribe {
                session: event_session(&dir, None).await?,
                topic,
            },
        },
        Command::Unsubscribe { topic } => Request::Event {
            command: LocalEvent::Unsubscribe {
                session: event_session(&dir, None).await?,
                topic,
            },
        },
        Command::Subscriptions => Request::Event {
            command: LocalEvent::List {
                session: event_session(&dir, None).await?,
            },
        },
        Command::Workspace(command) => {
            let command = match command {
                WorkspaceCommand::Add { name, path } => WorkspaceAdmin::Add {
                    name,
                    path: path.to_str().context("path must be UTF-8")?.into(),
                },
                WorkspaceCommand::List => WorkspaceAdmin::List,
                WorkspaceCommand::Grant {
                    name,
                    peer,
                    write,
                    execute,
                } => WorkspaceAdmin::Grant {
                    name,
                    peer,
                    write,
                    execute,
                },
                WorkspaceCommand::Revoke { name, peer } => WorkspaceAdmin::Revoke { name, peer },
                WorkspaceCommand::Remove { name } => WorkspaceAdmin::Remove { name },
                WorkspaceCommand::Prune => WorkspaceAdmin::Prune,
            };
            Request::WorkspaceAdmin { command }
        }
        Command::Remote(RemoteCommand::List { node }) => {
            Request::WorkspaceList { node, lease: None }
        }
        Command::Remote(command) => {
            use WorkspaceOperation as Op;
            let (node, request) = match command {
                RemoteCommand::Files {
                    node,
                    workspace,
                    path,
                } => (node, Op::ListFiles { workspace, path }),
                RemoteCommand::Read {
                    node,
                    workspace,
                    path,
                } => (node, Op::ReadFile { workspace, path }),
                RemoteCommand::Write {
                    node,
                    workspace,
                    path,
                    content_file,
                    expected_sha256,
                } => (
                    node,
                    Op::WriteFile {
                        workspace,
                        path,
                        content: std::fs::read_to_string(content_file)?,
                        expected_sha256,
                    },
                ),
                RemoteCommand::Search {
                    node,
                    workspace,
                    path,
                    query,
                } => (
                    node,
                    Op::Search {
                        workspace,
                        path,
                        query,
                    },
                ),
                RemoteCommand::Execute {
                    node,
                    workspace,
                    path,
                    command,
                    request_id,
                    timeout_seconds,
                } => (
                    node,
                    Op::Execute {
                        workspace,
                        path,
                        command,
                        request_id,
                        timeout_seconds,
                    },
                ),
                RemoteCommand::Job {
                    node,
                    job,
                    stdout_cursor,
                    stderr_cursor,
                } => (
                    node,
                    Op::Job {
                        job,
                        stdout_cursor,
                        stderr_cursor,
                    },
                ),
                RemoteCommand::Jobs { node, workspace } => (node, Op::Jobs { workspace }),
                RemoteCommand::Cancel { node, job } => (node, Op::CancelJob { job }),
                RemoteCommand::List { .. } => unreachable!(),
            };
            Request::WorkspaceCall {
                node,
                request,
                lease: None,
            }
        }
        Command::Invite(InviteCommand::Create {
            ttl_seconds,
            bootstrap,
        }) => {
            setup::ensure_daemon(&dir).await?;
            if bootstrap {
                let result = onboard::invitation(&dir, ttl_seconds).await?;
                println!("{}", serde_json::to_string_pretty(&result)?);
                return Ok(());
            }
            Request::InviteCreate { ttl_seconds }
        }
        Command::Join {
            code_file,
            config_root,
            name,
            no_service,
        } => {
            use std::io::Read;
            let code = if let Some(path) = code_file {
                std::fs::read_to_string(path)?
            } else if let Ok(code) = std::env::var("AGENTMESH_INVITE_CODE") {
                code
            } else {
                if std::io::IsTerminal::is_terminal(&std::io::stdin()) {
                    eprintln!("Paste invitation code, then press Enter:");
                }
                let mut code = String::new();
                std::io::BufRead::read_line(
                    &mut std::io::BufReader::new(std::io::stdin().take(8193)),
                    &mut code,
                )?;
                code
            };
            if code.trim().starts_with("amb1_") {
                let result = onboard::join(&dir, config_root, name, &code, !no_service).await?;
                println!("{}", serde_json::to_string_pretty(&result)?);
                return Ok(());
            }
            network::decode(&code)?;
            setup::install(&dir, config_root, name, false)?;
            setup::ensure_daemon(&dir).await?;
            Request::Join { code }
        }
        Command::Daemon(Daemon::Stop) => Request::Shutdown,
        Command::Setup {
            config_root,
            name,
            dry_run,
            config_only,
        } => {
            let result = setup::install(&dir, config_root, name, dry_run)?;
            if !dry_run && !config_only {
                setup::ensure_daemon(&dir).await?;
            }
            println!("{}", serde_json::to_string_pretty(&result)?);
            return Ok(());
        }
        Command::Daemon(Daemon::Run {
            name,
            relay_url,
            relay_token_file,
            no_relay,
            relay_only,
            bind_addr,
            dns_server,
            relay_resolve,
        }) => {
            return daemon::run(daemon::Options {
                dir,
                name,
                relay: relay_url,
                relay_token_file,
                no_relay,
                relay_only,
                bind_addr,
                dns_server,
                relay_resolve,
            })
            .await;
        }
        Command::Status => Request::Status,
        Command::Relay(RelayCommand::Check) => Request::RelayCheck,
        Command::Peer(Peer::Ticket) => Request::Ticket,
        Command::Peer(Peer::List) => Request::Peers,
        Command::Peer(Peer::Add {
            ticket,
            ticket_file,
        }) => Request::PeerAdd {
            ticket: match ticket {
                Some(s) => s,
                None => std::fs::read_to_string(ticket_file.unwrap())?
                    .trim()
                    .to_string(),
            },
        },
        Command::Session(SessionCommand::Inspect { session }) => Request::Inspect { session },
        Command::Session(SessionCommand::Pause { session }) => Request::Reminders {
            session,
            paused: true,
        },
        Command::Session(SessionCommand::Resume { session }) => Request::Reminders {
            session,
            paused: false,
        },
        Command::Session(SessionCommand::List { node, after }) => {
            Request::Directory { node, after }
        }
        Command::Group(GroupCommand::Set { name, member }) => Request::GroupSet {
            name,
            members: member,
        },
        Command::Group(GroupCommand::List { after }) => Request::Groups { after },
        Command::Event(command) => Request::Event {
            command: match command {
                EventCommand::Move { from, to, topic } => LocalEvent::Move { from, to, topic },
                EventCommand::Subscribe { session, topic } => LocalEvent::Subscribe {
                    session: event_session(&dir, session).await?,
                    topic,
                },
                EventCommand::Unsubscribe { session, topic } => LocalEvent::Unsubscribe {
                    session: event_session(&dir, session).await?,
                    topic,
                },
                EventCommand::List { session } => LocalEvent::List {
                    session: event_session(&dir, session).await?,
                },
                EventCommand::Publish { topic, body_file } => {
                    let mut body = String::new();
                    read_event_body(&mut body, body_file)?;
                    LocalEvent::Publish { topic, body }
                }
            },
        },
        Command::Message(MessageCommand::Deliveries) => Request::Deliveries,
        Command::Message(MessageCommand::Send {
            credential_file,
            to,
            group,
            body_file,
            conversation,
            reply_to,
        }) => {
            let reg = credential(&credential_file)?;
            Request::Send(Outgoing {
                from: reg.id,
                execution: reg.execution,
                to,
                group,
                body: std::fs::read_to_string(body_file)?,
                conversation,
                reply_to,
            })
        }
        Command::Message(MessageCommand::Inbox {
            topic,
            subscription_id,
            credential_file,
            limit,
        }) => {
            let reg = credential(&credential_file)?;
            Request::Inbox {
                topic,
                subscription_id,
                id: reg.id,
                execution: reg.execution,
                limit,
            }
        }
        Command::Message(MessageCommand::Ack {
            credential_file,
            message,
        }) => {
            let reg = credential(&credential_file)?;
            Request::Ack {
                id: reg.id,
                execution: reg.execution,
                messages: message,
            }
        }
    };
    let value: Value = local::call(&dir, request).await?;
    println!("{}", serde_json::to_string_pretty(&value)?);
    Ok(())
}

async fn event_session(dir: &std::path::Path, session: Option<String>) -> Result<String> {
    if let Some(id) = session {
        return Ok(id);
    }
    Ok(native::current(dir).await?.session.id)
}

fn read_event_body(body: &mut String, path: Option<PathBuf>) -> Result<()> {
    use std::io::{IsTerminal, Read};
    let max = (MAX_MESSAGE_BODY + 1) as u64;
    if let Some(path) = path {
        std::fs::File::open(path)?.take(max).read_to_string(body)?;
    } else {
        let input = std::io::stdin();
        ensure!(
            !input.is_terminal(),
            "pipe the event body or use --body-file"
        );
        input.lock().take(max).read_to_string(body)?;
    }
    ensure!(body.len() <= MAX_MESSAGE_BODY, "event body exceeds 64 KiB");
    Ok(())
}

fn credential(path: &std::path::Path) -> Result<ExecutionLease> {
    use std::os::unix::fs::MetadataExt;
    let metadata = std::fs::symlink_metadata(path)?;
    ensure!(
        metadata.is_file()
            && metadata.uid() == unsafe { libc::geteuid() }
            && metadata.mode() & 0o077 == 0,
        "credential file must be private and owned by current user"
    );
    let bytes = std::fs::read(path)?;
    if let Ok(reg) = serde_json::from_slice::<Registration>(&bytes) {
        return Ok(ExecutionLease {
            id: reg.session.id,
            execution: reg.execution,
        });
    }
    Ok(serde_json::from_slice(&bytes)?)
}
