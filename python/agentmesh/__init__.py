"""Publish events and send messages through the local AgentMesh daemon."""

from __future__ import annotations

import json
import math
import os
import socket
import stat
import sys
from collections.abc import Mapping, Sequence
from pathlib import Path
from time import monotonic
from typing import Any
from uuid import UUID

__all__ = [
    "AgentMeshError", "DaemonRejected", "DaemonUnavailable", "OutcomeUnknown", "Client",
]

_MAX_FRAME = 2 * 1024 * 1024
_MAX_BODY = 64 * 1024
_MAX_CREDENTIAL = 16 * 1024


class AgentMeshError(RuntimeError):
    """The client could not complete the operation."""


class DaemonUnavailable(AgentMeshError):
    """No connection was established to the local daemon."""


class DaemonRejected(AgentMeshError):
    """The daemon returned an explicit error."""


class OutcomeUnknown(AgentMeshError):
    """No valid receipt arrived; the daemon may have applied the request."""


def _default_dir() -> Path:
    override = os.environ.get("AGENTMESH_DATA_DIR")
    if override is not None:
        return Path(override)
    if sys.platform == "darwin":
        return Path.home() / "Library" / "Application Support" / "agentmesh"
    xdg = Path(os.environ.get("XDG_DATA_HOME", ""))
    return (xdg if xdg.is_absolute() else Path.home() / ".local" / "share") / "agentmesh"


def _json(value: Any) -> str:
    return json.dumps(value, ensure_ascii=False, separators=(",", ":"), allow_nan=False)


def _body(text: str) -> str:
    if not isinstance(text, str):
        raise TypeError("message body must be str")
    if not text.strip() or "\0" in text or len(text.encode("utf-8")) > _MAX_BODY:
        raise ValueError("message body must be non-empty UTF-8, at most 64 KiB, with no NUL")
    return text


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
        session = data["session"]["id"]
        execution = data["execution"]
        UUID(session)
        UUID(execution)
    except (ValueError, TypeError, KeyError, AttributeError):
        raise ValueError("invalid AgentMesh session credential") from None
    return session, execution


class Client:
    """Synchronous client for an already running local daemon (macOS/Linux)."""

    def __init__(self, data_dir: str | os.PathLike[str] | None = None, *, timeout: float = 25.0):
        if not math.isfinite(timeout) or timeout <= 0:
            raise ValueError("timeout must be positive and finite")
        self.data_dir = (Path(data_dir) if data_dir is not None else _default_dir()).absolute()
        self.socket_path = self.data_dir / "daemon.sock"
        self.timeout = timeout

    def publish(self, topic: str, body: str | Mapping[str, Any]) -> dict[str, Any]:
        """Publish text or a JSON object; return the event ID and matched recipients."""
        if isinstance(body, Mapping):
            body = _json(dict(body))
        return self._event("publish", topic=topic, body=_body(body))

    def subscribe(self, session: str, topic: str) -> dict[str, Any]:
        """Subscribe a local session UUID to an exact topic."""
        return self._event("subscribe", session=session, topic=topic)

    def unsubscribe(self, session: str, topic: str) -> dict[str, Any]:
        """Stop future delivery for a topic without deleting old messages."""
        return self._event("unsubscribe", session=session, topic=topic)

    def list_subscriptions(self, session: str) -> list[str]:
        """Return the exact topics registered for a local session UUID."""
        return self._event("list", session=session)["topics"]

    def send(
        self, *, credential_file: str | os.PathLike[str], body: str,
        to: str | Sequence[str] | None = None, group: str | None = None,
        conversation: str | None = None, reply_to: str | None = None,
    ) -> dict[str, Any]:
        """Queue direct mail as an existing live session, not as the event publisher."""
        recipients = [to] if isinstance(to, str) else list(to or ())
        if bool(recipients) == (group is not None) or group == "":
            raise ValueError("provide either recipient addresses (to) or one group")
        body = _body(body)
        sender, execution = _credential(credential_file)
        return self._request({
            "op": "send", "from": sender, "execution": execution, "to": recipients,
            "group": group, "body": body, "conversation": conversation, "reply_to": reply_to,
        })

    def _event(self, action: str, **fields: Any) -> dict[str, Any]:
        return self._request({"op": "event", "command": {"action": action, **fields}})

    def _request(self, request: dict[str, Any]) -> dict[str, Any]:
        frame = _json(request).encode("utf-8") + b"\n"
        if len(frame) > _MAX_FRAME:
            raise ValueError("AgentMesh request frame is too large")
        deadline = monotonic() + self.timeout

        def set_deadline(conn: socket.socket) -> None:
            remaining = deadline - monotonic()
            if remaining <= 0:
                raise TimeoutError("AgentMesh request timed out")
            conn.settimeout(remaining)

        connected = False
        try:
            with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as conn:
                set_deadline(conn)
                conn.connect(os.fspath(self.socket_path))
                connected = True
                set_deadline(conn)
                conn.sendall(frame)
                received = bytearray()
                line_end = -1
                while len(received) < _MAX_FRAME:
                    set_deadline(conn)
                    chunk = conn.recv(min(65536, _MAX_FRAME - len(received)))
                    if not chunk:
                        break
                    received.extend(chunk)
                    line_end = received.find(b"\n", len(received) - len(chunk))
                    if line_end >= 0:
                        break
                else:
                    raise OutcomeUnknown("AgentMesh response frame is too large")
        except OSError as exc:
            if not connected:
                raise DaemonUnavailable(f"cannot connect to AgentMesh daemon at {self.socket_path}; check its data directory and start it") from exc
            raise OutcomeUnknown("no complete AgentMesh receipt; check before retrying") from exc
        if line_end < 0:
            raise OutcomeUnknown("incomplete AgentMesh response; check before retrying")
        try:
            reply = json.loads(received[:line_end])
        except (ValueError, RecursionError) as exc:
            raise OutcomeUnknown("invalid AgentMesh response; check before retrying") from exc
        if isinstance(reply, dict):
            if reply.get("ok") is False:
                error = reply.get("error")
                if reply.get("error_code") == "outcome_unknown" or error == "request timed out":
                    raise OutcomeUnknown(f"{error or 'AgentMesh outcome unknown'}; check before retrying")
                raise DaemonRejected(error or "AgentMesh daemon rejected the request")
            if reply.get("ok") is True and isinstance(reply.get("result"), dict):
                return reply["result"]
        raise OutcomeUnknown("invalid AgentMesh receipt; check before retrying")
