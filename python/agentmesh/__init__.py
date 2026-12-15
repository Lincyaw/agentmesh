"""Publish events and send messages through the local AgentMesh daemon."""

from __future__ import annotations

import json
import math
import os
import socket
import sys
from collections.abc import Mapping, Sequence
from pathlib import Path
from time import monotonic
from typing import Any
from uuid import UUID

from ._native import _credential, _registration

__all__ = [
    "AgentMeshError", "DaemonRejected", "DaemonUnavailable", "OutcomeUnknown", "Client",
]

_MAX_FRAME = 2 * 1024 * 1024
_MAX_BODY = 64 * 1024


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

    def _current(self) -> tuple[dict[str, Any], dict[str, str]]:
        try:
            request = _registration(self.data_dir)
        except FileNotFoundError as exc:
            raise DaemonUnavailable(f"missing AgentMesh data directory at {self.data_dir}") from exc
        session = self._request(request)
        return session, request["lease"]

    def whoami(self) -> dict[str, Any]:
        """Register this native session and return its public identity."""
        return self._current()[0]

    def inspect(self, session: str | None = None) -> dict[str, Any]:
        """Return the daemon's local delivery report, including pending counts."""
        return self._request({"op": "inspect", "session": session})

    def sessions(self) -> list[dict[str, Any]]:
        """List configured local delivery routes, most recently active first."""
        return [
            {"id": row["session"], "entry": row["harness"], "paused": row["paused"]}
            for row in self.inspect()["sessions"] if row["online"] and row["attached"]
        ]

    def disconnect(self) -> dict[str, Any]:
        """Disable delivery until the next command using this native session."""
        _, lease = self._current()
        return self._request({"op": "retire", **lease})

    def _session_id(self, session: str | None) -> str:
        return self.whoami()["id"] if session is None else session

    def _subscription(self, action: str, first: str | None, topic: str | None,
                      session: str | None) -> dict[str, Any]:
        # Keep subscribe(session, topic) and add subscribe(topic) inside a session.
        if first is not None:
            if topic is None:
                topic = first
            elif session is None:
                session = first
            else:
                raise TypeError("session supplied twice")
        if not topic:
            raise ValueError("a topic is required")
        return self._event(action, session=self._session_id(session), topic=topic)

    def subscribe(
        self, session_or_topic: str | None = None, topic: str | None = None, *, session: str | None = None,
    ) -> dict[str, Any]:
        """Subscribe the current session with subscribe(topic), or use subscribe(session, topic)."""
        return self._subscription("subscribe", session_or_topic, topic, session)

    def unsubscribe(
        self, session_or_topic: str | None = None, topic: str | None = None, *, session: str | None = None,
    ) -> dict[str, Any]:
        """Stop future delivery of a topic. Existing messages remain available."""
        return self._subscription("unsubscribe", session_or_topic, topic, session)

    def subscriptions(self, session: str | None = None) -> dict[str, Any]:
        """Return topics and their subscription IDs for the given or current session."""
        return self._event("list", session=self._session_id(session))

    def list_subscriptions(self, session: str | None = None) -> list[str]:
        """Return only the subscribed topic names."""
        return self.subscriptions(session)["topics"]

    def send(
        self, to: str | Sequence[str] | None = None, body: str = "", *,
        credential_file: str | os.PathLike[str] | None = None, group: str | None = None,
        conversation: str | None = None, reply_to: str | None = None,
    ) -> dict[str, Any]:
        """Queue text for local session IDs, remote node/session addresses, or a group."""
        recipients = [to] if isinstance(to, str) else list(to or ())
        if bool(recipients) == (group is not None) or group == "":
            raise ValueError("provide either recipient addresses (to) or one group")
        body = _body(body)
        local = [i for i, dest in enumerate(recipients) if "/" not in dest]
        for i in local:
            recipients[i] = str(UUID(recipients[i]))
        if credential_file is None:
            session, lease = self._current()
            sender, execution = lease["id"], lease["execution"]
            node = session["address"].split("/", 1)[0]
        else:
            sender, execution = _credential(credential_file)
            node = self._request({"op": "status"})["node"] if local else None
        for i in local:
            recipients[i] = f"{node}/{recipients[i]}"
        return self._request({
            "op": "send", "from": sender, "execution": execution, "to": recipients,
            "group": group, "body": body, "conversation": conversation, "reply_to": reply_to,
        })

    def inbox(
        self, *, topic: str | None = None, subscription_id: str | None = None, limit: int = 20,
    ) -> list[dict[str, Any]]:
        """Read up to 100 pending items. Use ack after processing each page."""
        if type(limit) is not int or not 1 <= limit <= 100:
            raise ValueError("limit must be an integer from 1 to 100")
        _, lease = self._current()
        return self._exchange({"op": "inbox", **lease, "topic": topic,
                               "subscription_id": subscription_id, "limit": limit}, list)

    def reply(self, message_id: str, body: str) -> dict[str, Any]:
        """Reply to a received direct message in its original conversation."""
        message, text = str(UUID(message_id)), _body(body)
        _, lease = self._current()
        return self._request({"op": "reply", "lease": lease, "message": message, "body": text})

    def ack(self, message_id: str | Sequence[str], *more: str) -> dict[str, Any]:
        """Confirm one ID, multiple positional IDs or a sequence of up to 100 IDs."""
        ids = [message_id] if isinstance(message_id, str) else list(message_id)
        ids.extend(more)
        if not 1 <= len(ids) <= 100:
            raise ValueError("provide 1 to 100 message IDs")
        messages = [str(UUID(mid)) for mid in ids]
        _, lease = self._current()
        return self._request({"op": "ack", **lease, "messages": messages})

    def _event(self, action: str, **fields: Any) -> dict[str, Any]:
        return self._request({"op": "event", "command": {"action": action, **fields}})

    def _request(self, request: dict[str, Any]) -> dict[str, Any]:
        return self._exchange(request, dict)

    def _exchange(self, request: dict[str, Any], expected: type) -> Any:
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
            if reply.get("ok") is True and isinstance(reply.get("result"), expected):
                return reply["result"]
        raise OutcomeUnknown("invalid AgentMesh receipt; check before retrying")
