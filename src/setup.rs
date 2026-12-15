use crate::{daemon, local, protocol::Request};

struct ReapedChild(Option<std::process::Child>);

impl Drop for ReapedChild {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            std::thread::spawn(move || {
                if let Err(error) = child.wait() {
                    eprintln!("daemon child cleanup failed: {error}");
                }
            });
        }
    }
}
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    fs::OpenOptions,
    io::Write,
    os::unix::{fs::OpenOptionsExt, process::CommandExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};

fn read(path: &Path) -> Result<Option<String>> {
    if !path.exists() {
        return Ok(None);
    }
    ensure!(
        !std::fs::symlink_metadata(path)?.file_type().is_symlink(),
        "configuration is a symlink; resolve its target explicitly before setup: {}",
        path.display()
    );
    Ok(Some(std::fs::read_to_string(path)?))
}

pub(crate) fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path.parent().context("configuration has no parent")?;
    std::fs::create_dir_all(parent)?;
    let temporary = parent.join(format!(".agentmesh-{}.tmp", uuid::Uuid::new_v4()));
    let result = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        std::fs::rename(&temporary, path)?;
        Ok(())
    })();
    if temporary.exists() {
        std::fs::remove_file(temporary)?;
    }
    result
}

pub fn harness_binary(harness: &str) -> Option<PathBuf> {
    let variable = match harness {
        "codex" => "AGENTMESH_CODEX_BINARY",
        "tcodex" => "AGENTMESH_TCODEX_BINARY",
        "codex-proxy" => "AGENTMESH_CODEX_PROXY_BINARY",
        "codex-proxy2" => "AGENTMESH_CODEX_PROXY2_BINARY",
        _ => return None,
    };
    if let Some(path) = std::env::var_os(variable) {
        return Some(PathBuf::from(path));
    }
    if let Some(path) = std::env::var_os("PATH").and_then(|paths| {
        std::env::split_paths(&paths)
            .map(|p| p.join(harness))
            .find(|p| p.is_file())
    }) {
        return Some(path);
    }
    let home = dirs::home_dir()?;
    let local = home.join(".local/bin").join(harness);
    if local.is_file() {
        return Some(local);
    }
    if harness == "codex" {
        let app = PathBuf::from(
            "/Applications/ChatGPT.app/Contents/Resources/codex-cli/CodexCLI.app/Contents/MacOS/codex",
        );
        if app.is_file() {
            return Some(app);
        }
    }
    let mut versions = std::fs::read_dir(home.join(".nvm/versions/node"))
        .ok()?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .collect::<Vec<_>>();
    versions.sort();
    versions
        .into_iter()
        .rev()
        .map(|p| p.join("bin").join(harness))
        .find(|p| p.is_file())
}

// One-way cleanup of entries written by previous AgentMesh installers.
fn cleanup_codex(path: &Path, old: &str, binary: &Path) -> Result<Vec<u8>> {
    let mut doc = old
        .parse::<toml_edit::DocumentMut>()
        .context("invalid Codex-family TOML; setup made no changes")?;
    if doc
        .get("mcp_servers")
        .and_then(|m| m.get("agentmesh"))
        .and_then(|s| s.get("command"))
        .and_then(|v| v.as_str())
        != binary.to_str()
    {
        return Ok(old.as_bytes().to_vec());
    }
    doc["mcp_servers"]
        .as_table_like_mut()
        .unwrap()
        .remove("agentmesh");
    if let Some(hooks) = doc.get_mut("hooks").and_then(|h| h.as_table_like_mut()) {
        let mut remove = Vec::new();
        if let Some(groups) = hooks
            .get_mut("SessionStart")
            .and_then(|v| v.as_array_of_tables_mut())
        {
            for (idx, group) in groups.iter().enumerate() {
                if let Some(list) = group.get("hooks").and_then(|v| v.as_array())
                    && list.len() == 1
                    && let Some(h) = list.get(0).and_then(|v| v.as_inline_table())
                    && h.get("type").and_then(|v| v.as_str()) == Some("mcp_tool")
                    && h.get("server").and_then(|v| v.as_str()) == Some("agentmesh")
                    && h.get("tool").and_then(|v| v.as_str()) == Some("whoami")
                {
                    remove.push(idx);
                }
            }
            for &idx in remove.iter().rev() {
                groups.remove(idx);
            }
        }
        if let Some(state) = hooks.get_mut("state").and_then(|v| v.as_table_like_mut()) {
            for idx in remove {
                state.remove(&format!("{}:session_start:{idx}:0", path.display()));
            }
        }
    }
    Ok(doc.to_string().into_bytes())
}

fn cleanup_claude(old: &str, binary: &Path) -> Result<Vec<u8>> {
    let mut doc: Value = serde_json::from_str(old).context("invalid Claude settings JSON")?;
    let mut changed = false;
    if let Some(servers) = doc.get_mut("mcpServers").and_then(Value::as_object_mut)
        && servers.get("agentmesh").and_then(|v| v["command"].as_str()) == binary.to_str()
    {
        servers.remove("agentmesh");
        changed = true;
    }
    if let Some(allow) = doc
        .pointer_mut("/permissions/allow")
        .and_then(Value::as_array_mut)
    {
        let n = allow.len();
        allow.retain(|v| {
            !v.as_str()
                .is_some_and(|s| s.starts_with("mcp__agentmesh__"))
        });
        changed |= n != allow.len();
    }
    if changed {
        Ok(serde_json::to_vec_pretty(&doc)?)
    } else {
        Ok(old.as_bytes().to_vec())
    }
}

pub fn install(
    dir: &Path,
    config_root: Option<PathBuf>,
    name: Option<String>,
    dry_run: bool,
) -> Result<Value> {
    let root = config_root.unwrap_or_else(|| dirs::home_dir().expect("home directory unavailable"));
    let binary = dir.join("bin/agentmesh");
    let mut plans = Vec::new();
    for entry in crate::native::CODEX {
        let path = root.join(format!(".{entry}/config.toml"));
        if let Some(old) = read(&path)? {
            let bytes = cleanup_codex(&path, &old, &binary)?;
            if old.as_bytes() != bytes {
                plans.push((path, entry, Some(old), bytes));
            }
        }
    }
    for file in [
        ".claude.json",
        ".tclaude/.claude.json",
        ".claude/settings.json",
        ".tclaude/settings.json",
    ] {
        let path = root.join(file);
        if let Some(old) = read(&path)? {
            let bytes = cleanup_claude(&old, &binary)?;
            if old.as_bytes() != bytes {
                plans.push((path, "claude", Some(old), bytes));
            }
        }
    }
    let configurations = plans
        .iter()
        .map(|(path, harness, _, _)| json!({"path":path,"harnesses":[harness]}))
        .collect::<Vec<_>>();
    let mut result = json!({"dry_run":dry_run,"binary":binary,"configurations":configurations,"backups":[],"next":"Run agentmesh whoami inside each native session."});
    if dry_run {
        return Ok(result);
    }
    local::private_dir(dir)?;
    std::fs::create_dir_all(binary.parent().unwrap())?;
    let current = std::env::current_exe()?;
    if current != binary {
        let staged = binary.with_extension(format!("{}.new", uuid::Uuid::new_v4()));
        std::fs::copy(&current, &staged)?;
        std::fs::rename(staged, &binary)?;
    }
    for (path, _, old, new) in plans {
        if old.as_ref().is_some_and(|s| s.as_bytes() == new) {
            continue;
        }
        if let Some(old) = old {
            let backup = path.with_extension(format!("agentmesh-backup-{}", uuid::Uuid::new_v4()));
            atomic_write(&backup, old.as_bytes())?;
            result["backups"]
                .as_array_mut()
                .unwrap()
                .push(json!(backup));
        }
        atomic_write(&path, &new)?;
    }
    let profile = dir.join("daemon.json");
    if !profile.exists() {
        let name = name.unwrap_or_else(|| {
            Command::new("hostname")
                .output()
                .ok()
                .filter(|r| r.status.success())
                .map(|r| String::from_utf8_lossy(&r.stdout).trim().to_string())
                .unwrap_or_else(|| "machine".into())
        });
        atomic_write(
            &profile,
            &serde_json::to_vec(&json!({"name":name,"bind_addr":"0.0.0.0:43291"}))?,
        )?;
    }
    Ok(result)
}

async fn wait_for_daemon_exit(dir: &Path) -> Result<()> {
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .open(dir.join("daemon.lock"))
        .context("open daemon lock")?;
    for _ in 0..100 {
        match fs2::FileExt::try_lock_exclusive(&lock) {
            Ok(()) => return Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            Err(error) => return Err(error).context("could not check daemon lock"),
        }
    }
    anyhow::bail!("previous daemon has not stopped; retry setup");
}

pub async fn ensure_daemon(dir: &Path) -> Result<()> {
    if local::call(dir, Request::Status)
        .await
        .is_ok_and(|status| status["version"] == env!("CARGO_PKG_VERSION"))
    {
        return Ok(());
    }
    let binary = dir.join("bin/agentmesh");
    ensure!(
        binary.is_file(),
        "daemon is unavailable; run agentmesh setup or daemon run"
    );
    let startup_lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .open(dir.join("startup.lock"))?;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(12);
    loop {
        match fs2::FileExt::try_lock_exclusive(&startup_lock) {
            Ok(()) => break,
            Err(error)
                if error.kind() == std::io::ErrorKind::WouldBlock
                    && tokio::time::Instant::now() < deadline =>
            {
                tokio::time::sleep(Duration::from_millis(50)).await
            }
            Err(error) => return Err(error).context("could not acquire daemon startup lock"),
        }
    }
    let profile: Value = serde_json::from_str(&std::fs::read_to_string(dir.join("daemon.json"))?)?;
    let name = profile["name"]
        .as_str()
        .context("daemon profile missing name")?;
    ensure!(
        profile.get("bind_addr").is_none_or(|v| v.is_string()),
        "daemon profile bind_addr must be a string"
    );
    let address = profile["bind_addr"].as_str().unwrap_or("0.0.0.0:43291");
    crate::protocol::validate_text(name, "machine name", 128)?;
    address
        .parse::<std::net::SocketAddr>()
        .context("invalid daemon bind address")?;
    for field in [
        "relay_url",
        "relay_token_file",
        "dns_server",
        "relay_resolve",
    ] {
        ensure!(
            profile.get(field).is_none_or(|v| v.is_string()),
            "daemon profile {field} must be a string"
        );
    }
    for field in ["no_relay", "relay_only"] {
        ensure!(
            profile.get(field).is_none_or(|v| v.is_boolean()),
            "daemon profile {field} must be a boolean"
        );
    }
    if let Some(url) = profile["relay_url"].as_str() {
        url.parse::<iroh::RelayUrl>().context("invalid relay URL")?;
    }
    if let Some(server) = profile["dns_server"].as_str() {
        server
            .parse::<std::net::SocketAddr>()
            .context("invalid daemon DNS server")?;
    }
    if let Some(address) = profile["relay_resolve"].as_str() {
        let address = address
            .parse::<std::net::IpAddr>()
            .context("invalid pinned relay IP")?;
        ensure!(
            profile.get("dns_server").is_none(),
            "relay_resolve conflicts with dns_server"
        );
        let relay = profile["relay_url"]
            .as_str()
            .context("relay_resolve requires relay_url")?
            .parse()?;
        crate::relay_dns::pinned(&relay, address)?;
    }
    ensure!(
        profile["relay_only"].as_bool() != Some(true) || profile.get("relay_url").is_some(),
        "relay_only requires an explicit relay_url"
    );
    ensure!(
        !(profile["no_relay"].as_bool() == Some(true)
            && (profile.get("relay_url").is_some()
                || profile["relay_only"].as_bool() == Some(true))),
        "no_relay conflicts with relay settings"
    );
    ensure!(
        profile.get("relay_token_file").is_none() || profile.get("relay_url").is_some(),
        "relay token requires relay URL"
    );
    if let Some(path) = profile["relay_token_file"].as_str() {
        daemon::read_relay_token(Path::new(path))?;
    }
    ensure!(
        std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(&binary)?.permissions()) & 0o111
            != 0,
        "installed daemon binary is not executable"
    );
    let installed = Command::new(&binary)
        .arg("--version")
        .output()
        .context("could not check installed daemon version")?;
    let expected = concat!("agentmesh ", env!("CARGO_PKG_VERSION"));
    ensure!(
        installed.status.success() && installed.stdout.trim_ascii() == expected.as_bytes(),
        "installed daemon version differs from this CLI; run agentmesh setup to upgrade"
    );
    let log = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(dir.join("daemon.log"))?;
    let mut command = Command::new(binary);
    command.args([
        "--data-dir",
        dir.to_str().context("invalid data directory")?,
        "daemon",
        "run",
        "--name",
        name,
        "--bind-addr",
        address,
    ]);
    for (field, flag) in [
        ("relay_url", "--relay-url"),
        ("relay_token_file", "--relay-token-file"),
        ("dns_server", "--dns-server"),
        ("relay_resolve", "--relay-resolve"),
    ] {
        if let Some(value) = profile[field].as_str() {
            command.args([flag, value]);
        }
    }
    for (field, flag) in [("no_relay", "--no-relay"), ("relay_only", "--relay-only")] {
        if profile[field].as_bool() == Some(true) {
            command.arg(flag);
        }
    }
    command
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log)
        .process_group(0);
    if let Ok(status) = local::call(dir, Request::Status).await {
        if status["version"] == env!("CARGO_PKG_VERSION") {
            return Ok(());
        }
        local::call(dir, Request::Shutdown)
            .await
            .context("could not stop previous daemon version")?;
        wait_for_daemon_exit(dir).await?;
    }
    let mut child = ReapedChild(Some(
        command.spawn().context("failed to start local daemon")?,
    ));
    for _ in 0..100 {
        if let Ok(status) = local::call(dir, Request::Status).await {
            ensure!(
                status["version"] == env!("CARGO_PKG_VERSION"),
                "running daemon version differs from this CLI"
            );
            return Ok(());
        }
        if let Some(status) = child.0.as_mut().unwrap().try_wait()? {
            anyhow::bail!("daemon exited during startup ({status}); inspect daemon.log");
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    if child.0.as_mut().unwrap().try_wait()?.is_none() {
        child.0.as_mut().unwrap().kill()?;
    }
    anyhow::bail!("daemon startup timed out; inspect daemon.log")
}
