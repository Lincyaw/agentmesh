//! Tasks submitted by a native session over the private local socket.
pub mod cli;
pub mod cron;
pub mod monitor;
mod websocket;

use crate::protocol::{validate_request_id, validate_text};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Source {
    Command {
        command: String,
        cwd: String,
        search_path: Option<String>,
    },
    Websocket {
        url: String,
        protocols: Vec<String>,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MonitorSpec {
    pub source: Source,
    pub description: String,
    pub timeout_ms: Option<u64>,
    pub request_id: Option<String>,
    pub patterns: Vec<String>,
    pub exit_only: bool,
}

impl MonitorSpec {
    pub fn kind(&self) -> &'static str {
        match self.source {
            Source::Command { .. } => "command",
            Source::Websocket { .. } => "ws",
        }
    }

    pub fn validate(&self) -> Result<()> {
        validate_text(&self.description, "description", 256)?;
        ensure!(
            !self.description.chars().any(char::is_control),
            "description must fit on one line"
        );
        if let Some(ms) = self.timeout_ms {
            ensure!(
                (1..=3_600_000).contains(&ms),
                "timeout_ms must be 1..=3600000"
            );
        }
        if let Some(id) = &self.request_id {
            validate_request_id(id)?;
        }
        ensure!(
            !self.exit_only || self.patterns.is_empty(),
            "choose either --exit-only or --match"
        );
        ensure!(self.patterns.len() <= 16, "at most 16 match strings");
        for pattern in &self.patterns {
            validate_text(pattern, "match string", 512)?;
            ensure!(
                !pattern.contains(['\r', '\n']),
                "match strings must fit on one line"
            );
        }
        match &self.source {
            Source::Command {
                command,
                cwd,
                search_path,
            } => {
                validate_text(command, "command", 16384)?;
                validate_text(cwd, "working directory", 4096)?;
                ensure!(
                    std::path::Path::new(cwd).is_absolute(),
                    "working directory must be absolute"
                );
                if let Some(path) = search_path {
                    validate_text(path, "PATH", 65536)?;
                }
            }
            Source::Websocket { url, protocols } => {
                websocket::validate(url, protocols)?;
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Operation {
    MonitorStart {
        spec: MonitorSpec,
    },
    MonitorList,
    MonitorStatus {
        id: String,
    },
    MonitorOutput {
        id: String,
        stdout_cursor: u64,
        stderr_cursor: u64,
    },
    MonitorCancel {
        id: String,
    },
    MonitorRemove {
        id: String,
    },
    CronCreate {
        cron: String,
        prompt: String,
        recurring: bool,
    },
    CronList,
    CronDelete {
        id: String,
    },
}

impl Operation {
    pub fn preview(&self) -> Result<Value> {
        let mut plan = match self {
            Self::MonitorStart { spec } => {
                spec.validate()?;
                json!({"action":"monitor_start","source":spec.kind(),"description":spec.description,
                    "timeout_ms":spec.timeout_ms,"persistent":spec.timeout_ms.is_none(),
                    "exit_only":spec.exit_only,"patterns":spec.patterns,"request_id":spec.request_id})
            }
            Self::CronCreate {
                cron,
                prompt,
                recurring,
            } => cron::plan(cron, prompt, *recurring, crate::protocol::now())?,
            Self::MonitorCancel { .. } | Self::MonitorRemove { .. } | Self::CronDelete { .. } => {
                serde_json::to_value(self)?
            }
            _ => unreachable!("read-only operations have no preview"),
        };
        plan["dry_run"] = json!(true);
        Ok(plan)
    }
}
