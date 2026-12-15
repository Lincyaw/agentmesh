"""Native identity and private registration shared with src/native.rs."""

from __future__ import annotations

import fcntl
import hashlib
import json
import os
import shutil
import stat
import tempfile
from pathlib import Path
from typing import Any
from uuid import UUID, uuid4

_CODEX = ("codex", "tcodex", "codex-proxy", "codex-proxy2")
_MAX_CREDENTIAL = 16 * 1024


def _identity() -> tuple[str, str, dict[str, Any]]:
    env = os.environ
    entry = env.get("AGENTMESH_ENTRY")
    claude = env.get("CLAUDE_CODE_SESSION_ID")
    codex = env.get("CODEX_THREAD_ID")
    if entry is None and codex and claude:
        raise ValueError("both Claude and Codex are present, select AGENTMESH_ENTRY")
    if entry in ("claude", "tclaude") or (entry is None and claude):
        socket = env.get("CLAUDE_CODE_MESSAGING_SOCKET")
        if not claude or not socket:
            raise ValueError("run inside Claude with native messaging enabled")
        return str(UUID(claude)), entry or "claude", {
            "kind": "claude", "socket": socket, "token": env.get("CLAUDE_CODE_MESSAGING_TOKEN"),
        }
    if not codex:
        raise ValueError("run inside a Codex or Claude session")
    session = str(UUID(codex))
    home = Path(env.get("CODEX_HOME", Path.home() / f".{entry or 'codex'}"))
    detected = next((name for name in _CODEX if home.name == "." + name), None)
    if entry is None:
        entry = detected or "codex"
    if entry not in _CODEX:
        raise ValueError("unknown Codex entry")
    if detected and entry != detected:
        raise ValueError("AGENTMESH_ENTRY disagrees with CODEX_HOME")
    if not home.is_dir():
        raise ValueError("CODEX_HOME must be a directory")
    variable = f"AGENTMESH_{entry.upper().replace('-', '_')}_BINARY"
    binary = env.get(variable) or shutil.which(entry)
    if not binary:
        candidates = [Path.home() / ".local/bin" / entry]
        if entry == "codex":
            candidates.append(Path("/Applications/ChatGPT.app/Contents/Resources/"
                                   "codex-cli/CodexCLI.app/Contents/MacOS/codex"))
        binary = next((str(p) for p in candidates if p.is_file()), None)
    if not binary:
        raise ValueError(f"cannot find {entry} on PATH")
    return session, entry, {
        "kind": "codex", "thread": session, "home": str(home.resolve(strict=True)),
        "binary": os.path.abspath(binary),
    }


def _private_dir(path: Path) -> None:
    meta = path.lstat()
    if not stat.S_ISDIR(meta.st_mode) or meta.st_uid != os.geteuid() or meta.st_mode & 0o077:
        raise ValueError("expected a private AgentMesh directory owned by this user")


def _credential(path: str | os.PathLike[str]) -> tuple[str, str]:
    fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    with os.fdopen(fd, "rb") as file:
        meta = os.fstat(file.fileno())
        if not stat.S_ISREG(meta.st_mode) or meta.st_uid != os.geteuid() or meta.st_mode & 0o077:
            raise ValueError("credential file must be a private regular file owned by this user")
        raw = file.read(_MAX_CREDENTIAL + 1)
    if len(raw) > _MAX_CREDENTIAL:
        raise ValueError("credential file is too large")
    try:
        data = json.loads(raw)
        session = data["session"]["id"] if "session" in data else data["id"]
        execution = data["execution"]
        UUID(session)
        UUID(execution)
    except (ValueError, TypeError, KeyError, AttributeError):
        raise ValueError("invalid AgentMesh session credential") from None
    return session, execution


def _registration(directory: Path) -> dict[str, Any]:
    """Return a native request using the CLI's per-profile registration file."""
    session, entry, target = _identity()
    _private_dir(directory)
    root = directory / "native"
    root.mkdir(mode=0o700, exist_ok=True)
    _private_dir(root)
    scope = target.get("home", "")
    key = hashlib.sha256(f"{entry}/{scope}/{session}".encode()).hexdigest()
    path = root / f"{key}.json"
    lock = os.open(root / f"{key}.lock", os.O_WRONLY | os.O_CREAT | os.O_NOFOLLOW, 0o600)
    try:
        fcntl.flock(lock, fcntl.LOCK_EX)
        try:
            stored, execution = _credential(path)
        except FileNotFoundError:
            execution = str(uuid4())
            with tempfile.NamedTemporaryFile(dir=root, mode="w", delete=False) as tmp:
                try:
                    json.dump({"id": session, "execution": execution}, tmp)
                    tmp.flush()
                    os.fsync(tmp.fileno())
                    os.replace(tmp.name, path)
                finally:
                    Path(tmp.name).unlink(missing_ok=True)
        else:
            if stored != session:
                raise ValueError("registration does not match this session")
    finally:
        os.close(lock)
    return {"op": "native", "lease": {"id": session, "execution": execution},
            "entry": entry, "target": target}
