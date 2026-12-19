//! The skill travels with the CLI. No daemon, live session or download is needed.
use crate::{native, workspace_files as files};
use anyhow::{Context, Result, bail, ensure};
use clap::{Args, Subcommand, ValueEnum};
use serde_json::{Value, json};
use std::{
    env, fs,
    io::ErrorKind,
    path::{Path, PathBuf},
};

const CONTENT: &str = include_str!("../skills/agentmesh/SKILL.md");
const FILE: &str = "agentmesh/SKILL.md";

pub const HELP: &str = "Examples
  agentmesh skill show
  agentmesh skill install --global
  agentmesh skill install --global --agent claude
  agentmesh skill install --project --agent codex
  agentmesh skill install --dir ./my-skills --dry-run

Each installation writes agentmesh/SKILL.md under the selected skills directory.
Default user directories are ~/.codex/skills and ~/.claude/skills.
Invoke the skill as $agentmesh in Codex or /agentmesh in Claude Code.";

#[derive(Subcommand)]
pub enum Command {
    /// Print the bundled SKILL.md as Markdown.
    Show,
    /// Install or update the AgentMesh skill and return its path as JSON.
    #[command(after_help = HELP)]
    Install(Install),
}

#[derive(Clone, Copy, ValueEnum)]
enum Agent {
    Codex,
    Claude,
}

#[derive(Args)]
#[command(group = clap::ArgGroup::new("destination").args(["global", "project", "dir"]))]
pub struct Install {
    /// Install for this user (default) under CODEX_HOME/skills or CLAUDE_CONFIG_DIR/skills.
    #[arg(long)]
    global: bool,
    /// Install in .agents/skills (Codex) or .claude/skills (Claude) under the current directory.
    #[arg(long)]
    project: bool,
    /// Use a custom skills directory. Appends agentmesh/SKILL.md.
    #[arg(long, value_name = "SKILLS_DIR", conflicts_with = "agent")]
    dir: Option<PathBuf>,
    /// Select the client. Defaults to the current entry, then Codex outside a session.
    #[arg(long)]
    agent: Option<Agent>,
    /// Back up and replace a different SKILL.md. Other files are preserved.
    #[arg(long)]
    force: bool,
    /// Report the path and planned action without creating files or directories.
    #[arg(long)]
    dry_run: bool,
}

impl Command {
    pub fn execute(self) -> Result<()> {
        match self {
            Self::Show => print!("{CONTENT}"),
            Self::Install(options) => {
                println!("{}", serde_json::to_string_pretty(&options.run()?)?)
            }
        }
        Ok(())
    }
}

fn detected_entry() -> Result<String> {
    if let Ok(entry) = env::var("AGENTMESH_ENTRY") {
        ensure!(
            native::CODEX.contains(&entry.as_str())
                || matches!(entry.as_str(), "claude" | "tclaude"),
            "unknown AGENTMESH_ENTRY, select --agent codex or --agent claude"
        );
        return Ok(entry);
    }
    let claude = env::var_os("CLAUDE_CODE_SESSION_ID").is_some();
    let codex = env::var_os("CODEX_THREAD_ID").is_some();
    ensure!(
        !(claude && codex),
        "both Claude and Codex are present, select --agent codex or --agent claude"
    );
    Ok(if claude { "claude" } else { "codex" }.into())
}

// Check each client-controlled directory below the chosen base before creating
// anything. In particular a project's .agents symlink must not redirect an install.
fn check_directory(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) => ensure!(
            meta.is_dir(),
            "expected a directory, refusing symlinks or files at {}",
            path.display()
        ),
        Err(e) if e.kind() == ErrorKind::NotFound => (),
        Err(e) => return Err(e.into()),
    }
    Ok(())
}

impl Install {
    fn root(&self) -> Result<PathBuf> {
        if let Some(path) = &self.dir {
            ensure!(
                !path.as_os_str().is_empty(),
                "a skills directory is required"
            );
            return Ok(std::path::absolute(path)?);
        }
        let entry = match self.agent {
            Some(Agent::Codex) => "codex".into(),
            Some(Agent::Claude) => "claude".into(),
            None => detected_entry()?,
        };
        let claude = matches!(entry.as_str(), "claude" | "tclaude");
        let base = if self.project {
            let base = env::current_dir()?.join(if claude { ".claude" } else { ".agents" });
            check_directory(&base)?;
            base
        } else {
            let var = if claude {
                "CLAUDE_CONFIG_DIR"
            } else {
                "CODEX_HOME"
            };
            if let Some(home) = env::var_os(var).filter(|s| !s.is_empty()) {
                let path = PathBuf::from(home);
                ensure!(path.is_absolute(), "{var} must be absolute or use --dir");
                path
            } else {
                dirs::home_dir()
                    .context("home directory unavailable, use --dir")?
                    .join(format!(".{entry}"))
            }
        };
        Ok(base.join("skills"))
    }

    fn run(&self) -> Result<Value> {
        let root = self.root()?;
        ensure!(root.to_str().is_some(), "expected a UTF-8 skills directory");
        let folder = root.join("agentmesh");
        let path = root.join(FILE);
        check_directory(&root)?;
        check_directory(&folder)?;
        let existing = match fs::symlink_metadata(&path) {
            Ok(meta) => {
                ensure!(
                    meta.is_file(),
                    "refusing symlink or special file at {}",
                    path.display()
                );
                let base = root.canonicalize()?;
                Some(files::read(
                    base.to_str().context("expected a UTF-8 directory")?,
                    FILE,
                )?)
            }
            Err(e) if e.kind() == ErrorKind::NotFound => None,
            Err(e) => return Err(e.into()),
        };
        let action = match &existing {
            None => "install",
            Some(old) if old["content"] == CONTENT => "unchanged",
            Some(_) if self.force => "update",
            Some(_) if self.dry_run => "conflict",
            Some(_) => bail!(
                "{} differs from the bundled skill, use --force to back up and replace it",
                path.display()
            ),
        };
        let mut backup = None;
        let mut changed = false;
        if !self.dry_run && action != "unchanged" {
            fs::create_dir_all(&folder)
                .with_context(|| format!("cannot create {}", folder.display()))?;
            let base = root.canonicalize()?;
            let base = base.to_str().context("expected a UTF-8 directory")?;
            let expected = if let Some(old) = &existing {
                let name = format!("agentmesh/SKILL.md.bak-{}", uuid::Uuid::new_v4());
                files::write(
                    base,
                    &name,
                    old["content"].as_str().context("missing content")?,
                    None,
                )?;
                backup = Some(root.join(name));
                old["sha256"].as_str()
            } else {
                None
            };
            // The workspace writer checks the original contents, refuses
            // symlinks and atomically publishes a fully written file.
            changed = files::write(base, FILE, CONTENT, expected)?["changed"] == true;
        }
        Ok(
            json!({"skill":"agentmesh","path":path,"action":action,"changed":changed,
            "dry_run":self.dry_run,"backup":backup}),
        )
    }
}
