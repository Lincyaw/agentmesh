use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum WorkspaceAdmin {
    Add {
        name: String,
        path: String,
    },
    List,
    Grant {
        name: String,
        peer: String,
        write: bool,
        execute: bool,
    },
    Revoke {
        name: String,
        peer: String,
    },
    Remove {
        name: String,
    },
    Prune,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum WorkspaceOperation {
    List,
    ListFiles {
        workspace: String,
        path: String,
    },
    ReadFile {
        workspace: String,
        path: String,
    },
    WriteFile {
        workspace: String,
        path: String,
        content: String,
        expected_sha256: Option<String>,
    },
    Search {
        workspace: String,
        path: String,
        query: String,
    },
    Execute {
        workspace: String,
        path: String,
        command: String,
        request_id: String,
        timeout_seconds: u64,
    },
    Jobs {
        workspace: String,
    },
    Job {
        job: String,
        stdout_cursor: u64,
        stderr_cursor: u64,
    },
    CancelJob {
        job: String,
    },
}

pub const ALPN: &[u8] = b"agentmesh/messages/1";
pub const MAX_FRAME: usize = 2 * 1024 * 1024;
pub const LEASE_MS: i64 = 45_000;
pub const MAX_MESSAGE_BODY: usize = 64 * 1024;

pub fn validate_request_id(id: &str) -> anyhow::Result<()> {
    anyhow::ensure!(
        !id.is_empty()
            && id.len() <= 128
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
        "request_id must contain 1..=128 ASCII letters, digits, '-' or '_'"
    );
    Ok(())
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum LocalEvent {
    Move {
        from: String,
        to: String,
        topic: String,
    },
    Subscribe {
        session: String,
        topic: String,
    },
    Unsubscribe {
        session: String,
        topic: String,
    },
    List {
        session: String,
    },
    Publish {
        topic: String,
        body: String,
    },
}

pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system clock before epoch")
        .as_millis() as i64
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Ticket {
    pub version: u8,
    pub name: String,
    pub address: iroh::EndpointAddr,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Invitation {
    pub version: u8,
    pub inviter: Ticket,
    pub secret: String,
    pub expires_at: i64,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Network {
    pub key: String,
    pub members: Vec<Ticket>,
}

impl std::fmt::Debug for Network {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Network")
            .field("members", &self.members)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Session {
    pub id: String,
    pub address: String,
    pub name: String,
    pub harness: String,
    pub online: bool,
    pub wake: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Registration {
    pub session: Session,
    pub execution: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExecutionLease {
    pub id: String,
    pub execution: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DirectoryPage {
    pub sessions: Vec<Session>,
    pub next_cursor: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum WakeTarget {
    Claude {
        socket: String,
        token: Option<String>,
    },
    Codex {
        binary: String,
        thread: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        home: Option<String>,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Message {
    pub id: String,
    pub from: String,
    pub to: String,
    pub body: String,
    pub conversation: String,
    pub reply_to: Option<String>,
    pub sent_at: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Outgoing {
    pub from: String,
    pub execution: String,
    pub to: Vec<String>,
    pub group: Option<String>,
    pub body: String,
    pub conversation: Option<String>,
    pub reply_to: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    Task {
        lease: ExecutionLease,
        command: crate::tasks::Operation,
    },
    NetworkRefresh {
        node: String,
    },
    WorkspaceAdmin {
        command: WorkspaceAdmin,
    },
    WorkspaceList {
        node: Option<String>,
        lease: Option<ExecutionLease>,
    },
    WorkspaceCall {
        node: String,
        lease: Option<ExecutionLease>,
        request: WorkspaceOperation,
    },
    Shutdown,
    Status,
    RelayCheck,
    Ticket,
    PeerAdd {
        ticket: String,
    },
    Peers,
    InviteCreate {
        ttl_seconds: u64,
    },
    Join {
        code: String,
    },
    Directory {
        node: Option<String>,
        after: Option<String>,
    },
    Register {
        id: Option<String>,
        name: String,
        harness: String,
    },
    Heartbeat {
        id: String,
        execution: String,
    },
    Retire {
        id: String,
        execution: String,
    },
    Native {
        lease: ExecutionLease,
        entry: String,
        target: WakeTarget,
    },
    Reply {
        lease: ExecutionLease,
        message: String,
        body: String,
    },
    Inspect {
        session: Option<String>,
    },
    Reminders {
        session: String,
        paused: bool,
    },
    Attach {
        id: String,
        target: WakeTarget,
    },
    Event {
        command: LocalEvent,
    },
    Send(Outgoing),
    Inbox {
        topic: Option<String>,
        subscription_id: Option<String>,
        id: String,
        execution: String,
        limit: usize,
    },
    Ack {
        id: String,
        execution: String,
        messages: Vec<String>,
    },
    Groups {
        after: Option<String>,
    },
    GroupSet {
        name: String,
        members: Vec<String>,
    },
    Deliveries,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum RemoteRequest {
    Workspace { request: WorkspaceOperation },
    Join { secret: String, member: Ticket },
    NetworkSync { network: Network, member: Ticket },
    Directory { after: Option<String> },
    Deliver { message: Message },
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Response {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
}

impl Response {
    pub fn from_result(result: anyhow::Result<Value>) -> Self {
        match result {
            Ok(result) => Self {
                ok: true,
                result: Some(result),
                error: None,
                error_code: None,
            },
            Err(error) => Self {
                ok: false,
                result: None,
                error: Some(format!("{error:#}")),
                error_code: None,
            },
        }
    }

    pub fn timed_out() -> Self {
        Self {
            ok: false,
            result: None,
            error: Some("request timed out".into()),
            error_code: Some("outcome_unknown".into()),
        }
    }

    pub fn into_result(self) -> anyhow::Result<Value> {
        if !self.ok {
            let error = self.error.unwrap_or_else(|| "invalid response".into());
            if self.error_code.as_deref() == Some("outcome_unknown") {
                anyhow::bail!("{error}: outcome unknown, check before retrying");
            }
            anyhow::bail!("{error}");
        }
        self.result
            .ok_or_else(|| anyhow::anyhow!("response has no result"))
    }
}

pub fn split_address(address: &str) -> anyhow::Result<(&str, &str)> {
    let (node, session) = address
        .split_once('/')
        .ok_or_else(|| anyhow::anyhow!("expected endpoint-id/session-uuid"))?;
    node.parse::<iroh::EndpointId>()?;
    uuid::Uuid::parse_str(session)?;
    Ok((node, session))
}

pub fn validate_text(value: &str, label: &str, max: usize) -> anyhow::Result<()> {
    anyhow::ensure!(
        !value.trim().is_empty() && value.len() <= max && !value.contains('\0'),
        "invalid {label}: expected 1..={max} bytes without NUL"
    );
    Ok(())
}
