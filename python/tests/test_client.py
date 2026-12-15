import json
import os
import socket
import tempfile
import threading
import unittest
from pathlib import Path
from unittest.mock import patch
from uuid import uuid4

from agentmesh import Client, DaemonRejected, DaemonUnavailable, OutcomeUnknown


class ConnectedSocket:
    """Use a real byte stream but replace pathname connection in this fixture."""

    def __init__(self, stream):
        self.stream = stream
        self.path = None

    def connect(self, path):
        self.path = path

    def __enter__(self):
        return self

    def __exit__(self, *_):
        self.stream.close()

    def __getattr__(self, name):
        return getattr(self.stream, name)


class ProtocolTest(unittest.TestCase):
    def exercise(self, call, response):
        captured = []
        local, peer = socket.socketpair()
        local.settimeout(3)
        peer.settimeout(3)
        transport = ConnectedSocket(local)

        def daemon():
            try:
                with peer, peer.makefile("rb") as file:
                    captured.append(json.loads(file.readline()))
                    if response:
                        peer.sendall(response[:5])
                        peer.sendall(response[5:])
            except (OSError, ValueError) as exc:
                captured.append(exc)

        thread = threading.Thread(target=daemon, daemon=True)
        thread.start()
        try:
            with patch("agentmesh.socket.socket", return_value=transport):
                result = call(Client("/path/to/local/data"))
        finally:
            local.close()
            thread.join(4)
        self.assertFalse(thread.is_alive())
        self.assertEqual(transport.path, "/path/to/local/data/daemon.sock")
        self.assertEqual(len(captured), 1)
        self.assertIsInstance(captured[0], dict)
        return result, captured[0]

    def test_publish_encodes_json_and_returns_receipt(self):
        response = b'{"ok":true,"result":{"id":"event-id","recipients":["node/session"]}}\n'
        receipt, request = self.exercise(
            lambda c: c.publish("build.finished", {"status": "成功"}), response,
        )
        self.assertEqual(receipt["recipients"], ["node/session"])
        self.assertEqual(request["op"], "event")
        self.assertEqual(request["command"]["action"], "publish")
        self.assertEqual(request["command"]["topic"], "build.finished")
        self.assertEqual(json.loads(request["command"]["body"]), {"status": "成功"})

    def test_subscribe_unsubscribe_and_list_requests(self):
        session = str(uuid4())
        for op, method in (
            ("subscribe", lambda c: c.subscribe(session, "build.finished")),
            ("subscribe", lambda c: c.subscribe(session, topic="build.finished")),
            ("subscribe", lambda c: c.subscribe("build.finished", session=session)),
            ("subscribe", lambda c: c.subscribe(session=session, topic="build.finished")),
            ("unsubscribe", lambda c: c.unsubscribe(session, "build.finished")),
            ("list", lambda c: c.list_subscriptions(session)),
        ):
            with self.subTest(action=op):
                response = b'{"ok":true,"result":{"topics":["build.finished"]}}\n'
                result, request = self.exercise(method, response)
                expected = {"action": op, "session": session}
                if op == "list":
                    self.assertEqual(result, ["build.finished"])
                else:
                    expected["topic"] = "build.finished"
                self.assertEqual(request, {"op": "event", "command": expected})

    def test_send_uses_private_live_session_credential(self):
        with tempfile.TemporaryDirectory() as temp:
            path = Path(temp) / "session.json"
            sender, execution = map(str, (uuid4(), uuid4()))
            path.write_text(json.dumps({"session": {"id": sender}, "execution": execution}))
            path.chmod(0o600)
            result, request = self.exercise(
                lambda c: c.send(credential_file=path, to="node/session", body="Hello"),
                b'{"ok":true,"result":{"status":"queued"}}\n',
            )
            self.assertEqual(result, {"status": "queued"})
            self.assertEqual(request, {
                "op": "send", "from": sender, "execution": execution, "to": ["node/session"],
                "body": "Hello", "group": None, "conversation": None, "reply_to": None,
            })
            path.chmod(0o644)
            with self.assertRaisesRegex(ValueError, "private regular file"):
                Client().send(credential_file=path, to=["node/session"], body="Hello")
            path.chmod(0o600)
            link = path.with_name("symlink")
            link.symlink_to(path)
            with self.assertRaises(OSError):
                Client().send(credential_file=link, to=["node/session"], body="Hello")

    def test_rejected_distinct_from_uncertain_and_not_retried(self):
        responses = [
            (b'{"ok":false,"error":"unknown local recipient"}\n', DaemonRejected),
            (b'{"ok":false,"error":"request timed out","error_code":"outcome_unknown"}\n', OutcomeUnknown),
            (b'{"ok":false,"error":"request timed out"}\n', OutcomeUnknown),
            (b"", OutcomeUnknown),
            (b'{"ok":true', OutcomeUnknown),
            (b'traceback\n', OutcomeUnknown),
        ]
        for response, error in responses:
            with self.subTest(response=response):
                def call(client):
                    with self.assertRaises(error):
                        client.publish("build.finished", "done")
                _, request = self.exercise(call, response)
                self.assertEqual(request["command"]["action"], "publish")

    def test_unavailable_and_input_validation(self):
        with tempfile.TemporaryDirectory() as temp:
            with self.assertRaises(DaemonUnavailable):
                Client(temp).publish("build.finished", "done")
        client = Client()
        for bad_body in ("", "nul\0byte", "é" * 32769):
            with self.assertRaises(ValueError):
                client.publish("build.finished", bad_body)
        with self.assertRaises(ValueError):
            client.send(credential_file="/unused", body="hello", to="node/session", group="g")

    def test_session_and_input_errors_precede_registration(self):
        with patch.dict(os.environ, {}, clear=True):
            mesh = Client()
            with self.assertRaisesRegex(ValueError, "inside a Codex or Claude"):
                mesh.whoami()
            with self.assertRaisesRegex(ValueError, "topic"):
                mesh.subscribe(session=str(uuid4()))
            for limit in [0, 101, 1.5, True]:
                with self.assertRaisesRegex(ValueError, "limit"):
                    mesh.inbox(limit=limit)
            for ids in [[], [str(uuid4())] * 101]:
                with self.assertRaisesRegex(ValueError, "message IDs"):
                    mesh.ack(ids)
            with patch.dict(os.environ, {"CODEX_THREAD_ID": str(uuid4()),
                                         "CLAUDE_CODE_SESSION_ID": str(uuid4())}):
                with self.assertRaisesRegex(ValueError, "AGENTMESH_ENTRY"):
                    mesh.whoami()
            with patch.dict(os.environ, {"CODEX_THREAD_ID": str(uuid4()), "CODEX_HOME": "/tmp/.tcodex",
                                         "AGENTMESH_ENTRY": "codex"}):
                with self.assertRaisesRegex(ValueError, "disagrees"):
                    mesh.whoami()

    def test_modern_explicit_credential_and_local_id(self):
        with tempfile.TemporaryDirectory() as temp:
            path = Path(temp) / "session.json"
            sender, execution, dest = (str(uuid4()) for _ in range(3))
            path.write_text(json.dumps({"id": sender, "execution": execution}))
            path.chmod(0o600)
            mesh = Client(temp)
            with patch.object(mesh, "_request", side_effect=[{"node": "local"}, {"status": "queued"}]) as call:
                self.assertEqual(mesh.send(dest, "hello", credential_file=path)["status"], "queued")
            self.assertEqual(call.call_args.args[0]["to"], ["local/" + dest])
            self.assertEqual(call.call_args.args[0]["from"], sender)

    def test_explicit_data_dir_wins_and_environment_is_read_at_creation(self):
        with patch.dict(os.environ, {"AGENTMESH_DATA_DIR": "/tmp/example"}):
            self.assertEqual(Client().socket_path, Path("/tmp/example/daemon.sock"))
            self.assertEqual(Client("/tmp/other").socket_path, Path("/tmp/other/daemon.sock"))
