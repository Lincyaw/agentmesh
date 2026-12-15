"""Smoke-test the Python SDK against a real daemon and local sessions."""

import json
import os
import socket
import sys
import unittest
from pathlib import Path

from unittest.mock import patch
from uuid import uuid4

from agentmesh import Client, DaemonRejected

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "tests"))
import test_interop as harness
import test_auto_binding


class SDKIntegration(unittest.TestCase):
    def test_sdk_to_session_inbox(self):
        fixture = harness.Interoperability()
        fixture.setUp()
        self.addCleanup(fixture.tearDown)
        node = fixture.start("sdk")
        producer = fixture.client(node, "producer")
        consumer = fixture.client(node, "consumer")
        sdk = Client(node["dir"])
        session = consumer.session["id"]
        topic = "run.finished"
        self.assertTrue(sdk.subscribe(session, topic)["changed"])
        self.assertEqual(sdk.list_subscriptions(session), [topic])
        receipt = sdk.publish(topic, {"state": "passed"})
        self.assertEqual(receipt["recipients"], [consumer.session["address"]])
        event = consumer.inbox()[0]["message"]
        self.assertEqual(event["id"], receipt["id"])
        self.assertEqual(json.loads(event["body"]), {"state": "passed"})
        self.assertTrue(sdk.unsubscribe(session, topic)["changed"])
        self.assertEqual(sdk.publish(topic, "no subscriber")["recipients"], [])
        credential = next(node["dir"].glob(f"session-{producer.session['id']}-*.json"))
        direct = sdk.send(credential_file=credential, to=consumer.session["address"], body="ready")
        self.assertEqual(direct["status"], "queued")
        delivered = harness.wait_for(
            lambda: next((m["message"] for m in consumer.inbox() if m["message"]["id"] == direct["id"]), None)
        )
        self.assertEqual(delivered["from"], producer.session["address"])
        self.assertEqual(delivered["body"], "ready")



class NativeSDKIntegration(unittest.TestCase):
    def setUp(self):
        self.fixture = test_auto_binding.NativeBinding()
        self.fixture.setUp()
        self.addCleanup(self.fixture.tearDown)
        self.mesh = Client(self.fixture.directory)

    def entry(self, name, **overrides):
        return patch.dict(os.environ, dict(self.fixture.entries[name], **overrides), clear=True)

    def test_native_cli_sdk_interop_and_routing(self):
        ids = {}
        for index, name in enumerate(self.fixture.entries):
            with self.subTest(entry=name), self.entry(name):
                if index % 2:
                    self.fixture.cli(name, "whoami")
                me = self.mesh.whoami()
                self.assertEqual(me, self.fixture.cli(name, "whoami"))
                self.assertEqual(me["id"], os.environ["CODEX_THREAD_ID"])
                self.assertNotIn("execution", me)
                ids[name] = me["id"]
        self.assertEqual({r["entry"]: r["id"] for r in self.mesh.sessions()}, ids)
        with self.entry("codex-proxy2", CODEX_THREAD_ID=ids["codex-proxy"]):
            with self.assertRaisesRegex(DaemonRejected, "pinned"):
                self.mesh.inbox()
        with self.entry("codex"):
            receipt = self.mesh.send(ids["tcodex"], "你好")
        log = self.fixture.root / ".tcodex" / "received"
        harness.wait_for(lambda: receipt["id"] in log.read_text())
        self.assertIn(ids["tcodex"], log.read_text())
        with self.entry("tcodex"):
            messages = self.mesh.inbox()
            self.assertEqual(messages[0]["message"]["body"], "你好")
            reply = self.mesh.reply(receipt["id"], "done")
            self.assertEqual(reply["conversation"], receipt["conversation"])
            self.assertEqual(self.mesh.ack(receipt["id"])["acknowledged"], 1)
            self.assertEqual(self.fixture.cli("tcodex", "inbox"), [])
        with self.entry("codex"):
            items = harness.wait_for(lambda: self.fixture.cli("codex", "inbox"))
            self.assertEqual(items[0]["message"]["reply_to"], receipt["id"])
            self.assertEqual(self.mesh.ack(reply["id"])["acknowledged"], 1)
            self.mesh.disconnect()
            self.assertNotIn(ids["codex"], [row["id"] for row in self.mesh.sessions()])
            self.assertEqual(self.mesh.whoami()["id"], ids["codex"])

    def test_subscription_filters_and_ack_pages(self):
        with self.entry("codex-proxy"):
            sub = self.mesh.subscribe("build.done")
            self.mesh.subscribe(topic="build.failed")
            sid = sub["session"]
            self.assertEqual(self.mesh.list_subscriptions(), ["build.done", "build.failed"])
            self.assertEqual(self.mesh.subscriptions()["subscription_ids"]["build.done"],
                             sub["subscription_id"])
        with patch.dict(os.environ, {}, clear=True):
            ids = [self.mesh.publish("build.done", {"index": i})["id"] for i in range(3)]
            failed = self.mesh.publish("build.failed", "boom")["id"]
            harness.wait_for(lambda: self.mesh.inspect(sid)["sessions"][0]["awaiting_read"])
        with self.entry("codex-proxy"):
            self.assertEqual(self.mesh.inbox(topic="build.failed",
                                             subscription_id=sub["subscription_id"]), [])
            self.assertTrue(self.mesh.inspect(sid)["sessions"][0]["awaiting_read"])
            page = self.mesh.inbox(subscription_id=sub["subscription_id"], limit=2)
            self.assertEqual([item["message"]["id"] for item in page], ids[:2])
            self.assertFalse(self.mesh.inspect(sid)["sessions"][0]["awaiting_read"])
            self.assertEqual(self.mesh.ack(ids[:2])["acknowledged"], 2)
            self.assertEqual(self.mesh.ack(ids[2], failed)["acknowledged"], 2)
            self.assertEqual(self.mesh.inbox(), [])
            self.assertTrue(self.mesh.unsubscribe("build.done")["changed"])
            self.assertEqual(self.mesh.list_subscriptions(), ["build.failed"])

    def test_claude_registration(self):
        path = self.fixture.root / "native.sock"
        with socket.socket(socket.AF_UNIX) as listener:
            listener.bind(str(path))
            path.chmod(0o600)
            listener.listen()
            env = {"CLAUDE_CODE_SESSION_ID": str(uuid4()),
                   "CLAUDE_CODE_MESSAGING_SOCKET": str(path)}
            with patch.dict(os.environ, env, clear=True):
                session = self.mesh.whoami()
                self.assertEqual(session["id"], env["CLAUDE_CODE_SESSION_ID"])
                self.assertEqual(session["harness"], "claude")
                self.assertEqual(self.mesh.inbox(), [])


if __name__ == "__main__":
    unittest.main(verbosity=2)
