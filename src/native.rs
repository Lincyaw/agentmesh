//! Native CLI registration. No long-running session process is needed.
use crate::{local, protocol::*, setup};
use anyhow::{Context, Result, ensure};
use fs2::FileExt;
use std::{
    env,
    fs::OpenOptions,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

pub const CODEX: [&str; 4] = ["codex", "tcodex", "codex-proxy", "codex-proxy2"];

fn identity() -> Result<(String, String, WakeTarget)> {
    let entry = env::var("AGENTMESH_ENTRY").ok();
    let claude = env::var("CLAUDE_CODE_SESSION_ID").ok();
    let codex = env::var("CODEX_THREAD_ID").ok();
    ensure!(
        entry.is_some() || claude.is_none() || codex.is_none(),
        "both Claude and Codex are present, select AGENTMESH_ENTRY"
    );
    if entry
        .as_deref()
        .is_some_and(|s| matches!(s, "claude" | "tclaude"))
        || (entry.is_none() && claude.is_some())
    {
        let id =
            uuid::Uuid::parse_str(&claude.context("missing CLAUDE_CODE_SESSION_ID")?)?.to_string();
        let target = WakeTarget::Claude {
            socket: env::var("CLAUDE_CODE_MESSAGING_SOCKET")
                .context("run inside Claude with native messaging enabled")?,
            token: env::var("CLAUDE_CODE_MESSAGING_TOKEN").ok(),
        };
        return Ok((id, entry.unwrap_or_else(|| "claude".into()), target));
    }
    let id =
        uuid::Uuid::parse_str(&codex.context("run inside a Codex or Claude session")?)?.to_string();
    let home = env::var_os("CODEX_HOME").map(PathBuf::from).unwrap_or(
        dirs::home_dir()
            .context("missing home")?
            .join(format!(".{}", entry.as_deref().unwrap_or("codex"))),
    );
    let detected = home
        .file_name()
        .and_then(|s| s.to_str())
        .and_then(|s| s.strip_prefix('.'))
        .filter(|s| CODEX.contains(s));
    let entry = entry.unwrap_or_else(|| detected.unwrap_or("codex").to_string());
    ensure!(CODEX.contains(&entry.as_str()), "unknown Codex entry");
    ensure!(
        detected.is_none_or(|s| s == entry),
        "AGENTMESH_ENTRY disagrees with CODEX_HOME"
    );
    let binary =
        setup::harness_binary(&entry).with_context(|| format!("cannot find {entry} on PATH"))?;
    let target = WakeTarget::Codex {
        binary: binary.to_str().context("binary must be UTF-8")?.into(),
        thread: id.clone(),
        home: Some(
            home.canonicalize()?
                .to_str()
                .context("CODEX_HOME must be UTF-8")?
                .into(),
        ),
    };
    Ok((id, entry, target))
}

pub async fn current(dir: &Path) -> Result<Registration> {
    let (id, entry, target) = identity()?;
    crate::wake::validate(&target)?;
    let metadata = std::fs::symlink_metadata(dir)?;
    ensure!(
        metadata.is_dir()
            && metadata.uid() == unsafe { libc::geteuid() }
            && metadata.mode() & 0o077 == 0,
        "expected a private AgentMesh data directory owned by this user"
    );
    let root = dir.join("native");
    local::private_dir(&root)?;
    let scope = match &target {
        WakeTarget::Codex { home, .. } => home.as_deref().unwrap_or_default(),
        WakeTarget::Claude { .. } => "",
    };
    let key = crate::network::digest(&format!("{entry}/{scope}/{id}"));
    let path = root.join(format!("{key}.json"));
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(root.join(format!("{key}.lock")))?;
    lock.lock_exclusive()?;
    let execution = if path.try_exists()? {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&path)?;
        let stat = file.metadata()?;
        ensure!(
            stat.is_file() && stat.uid() == unsafe { libc::geteuid() } && stat.mode() & 0o077 == 0,
            "invalid private registration"
        );
        let lease: ExecutionLease = serde_json::from_reader(file)?;
        ensure!(lease.id == id, "registration does not match this session");
        lease.execution
    } else {
        let lease = ExecutionLease {
            id: id.clone(),
            execution: uuid::Uuid::new_v4().to_string(),
        };
        setup::atomic_write(&path, &serde_json::to_vec(&lease)?)?;
        lease.execution
    };
    let value = local::call(
        dir,
        Request::Native {
            lease: ExecutionLease {
                id,
                execution: execution.clone(),
            },
            entry,
            target,
        },
    )
    .await?;
    Ok(Registration {
        session: serde_json::from_value(value)?,
        execution,
    })
}
