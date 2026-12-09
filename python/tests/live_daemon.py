"""Smoke-test the Python SDK against a real daemon and MCP sessions."""

import json
import sys
import unittest
from pathlib import Path

from agentmesh_local import Client

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "tests"))
import test_interop as harness


class SDKIntegration(unittest.TestCase):
    def test_sdk_to_mcp_inbox(self):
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


if __name__ == "__main__":
    unittest.main(verbosity=2)
