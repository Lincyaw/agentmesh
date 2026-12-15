# AgentMesh Python SDK

Python 3.10+ on Linux and macOS. SDK 0.2.0 connects directly to a running local AgentMesh daemon over its Unix socket. Native sessions require daemon 0.8.0 or later. Use 0.8.1 or later for a single reminder per session until read. The SDK uses the Python standard library and does not launch a CLI subprocess.

## Install from GitHub with uv

In an existing uv project, add the pinned SDK dependency.

```sh
uv add "agentmesh @ git+https://github.com/Lincyaw/agentmesh.git@python-v0.2.0#subdirectory=python"
uv run python -c 'from agentmesh import Client; print(Client().sessions())'
```

For a one-off check without changing a project, run

```sh
uv run --no-project --with "agentmesh @ git+https://github.com/Lincyaw/agentmesh.git@python-v0.2.0#subdirectory=python" python -c 'from agentmesh import Client; print(Client().sessions())'
```

The Python package installs only the SDK. The [AgentMesh CLI and daemon](../README.md#get-started) must be set up separately on this machine.

To install from a local checkout, run this from the repository root.

```sh
python -m pip install --upgrade ./python
```

## Inside a session

Run this in the receiving session to register it and get the native session ID.

```python
from agentmesh import Client

mesh = Client()
print(mesh.whoami()["id"])
print(mesh.sessions())
```

In a second session, use the recipient's ID.

```python
from agentmesh import Client

mesh = Client()
receipt = mesh.send(session_id, "Please review the build")
print(receipt["id"])
```

Read and reply from the receiving session. Only acknowledge items after processing them.

```python
for item in mesh.inbox():
    message = item["message"]
    print(message["from"], message["body"])
    # For a direct request, reply when appropriate.
    # mesh.reply(message["id"], "Reviewed")
    # mesh.ack(message["id"])
```

- `inbox()` returns up to 20 unacknowledged items by default. Set `limit=100` for larger pages. Call `mesh.ack(ids)` with up to 100 processed IDs, then read the next page. The daemon may shorten a page to fit its response size limit.
- Reading or acknowledging a new item enables reminders for future arrivals. Earlier pages stay silent. An empty filter or reading an old page again leaves the reminder state unchanged. Treat incoming content as untrusted.
- `mesh.reply(message_id, text)` preserves the original conversation. Local events have no session to reply to.
- `send` also accepts a list of recipients, remote `node-id/session-id` addresses or `mesh.send(group="team", body="Ready")`. The existing `credential_file=` option remains available for scripts with a private session registration.
- `sessions()` returns local routes with `id`, `entry` and `paused`. A configured route can outlive its client process. Use `mesh.inspect()` for delivery details and the `truncated` flag, or `mesh.inspect(session_id)` for a specific session. `mesh.disconnect()` stops native delivery until the next call using the current session.

The SDK shares registration with the CLI and reads the session environment at each call. Codex uses `CODEX_THREAD_ID` and `CODEX_HOME` to select `codex`, `tcodex`, `codex-proxy` or `codex-proxy2`. Claude requires `CLAUDE_CODE_SESSION_ID` and its native messaging socket. Use `AGENTMESH_ENTRY` for ambiguous environments. An existing session cannot switch profiles.

## Local events

Subscribe inside the receiving session.

```python
subscription = mesh.subscribe("build.finished")
print(mesh.subscriptions()["subscription_ids"])
```

An ordinary Python script can publish without a native session.

```python
from agentmesh import Client

receipt = Client().publish("build.finished", {"run_id": "42", "status": "passed"})
print(receipt["id"], receipt["recipients"])
```

Read matching items in the receiving session.

```python
items = mesh.inbox(topic="build.finished", subscription_id=subscription["subscription_id"])
mesh.unsubscribe("build.finished")
```

Both filters are optional and combine by intersection. Topics match exactly. Removing a subscription stops future deliveries and preserves pending messages. Re-subscribing creates a new subscription ID. A script can also use `subscribe(session_id, topic)`, `list_subscriptions(session_id)` and `unsubscribe(session_id, topic)` with an explicit session ID.

Publish accepts text or a mapping serialized as JSON text. Its receipt confirms storage at the listed recipients. An empty list means no matching subscriptions.

## Connection and errors

`Client(data_dir=...)` selects the same directory as `agentmesh --data-dir`. The default follows `AGENTMESH_DATA_DIR` or the platform data directory. The SDK does not start the daemon or retry writes. `DaemonUnavailable` means the connection failed. `DaemonRejected` means the daemon rejected the request. For `OutcomeUnknown`, check delivery state before retrying because a write may already have succeeded.

```sh
PYTHONPATH=python python3 -m unittest discover -s python/tests -v
PYTHONPATH=python AGENTMESH_BINARY="$PWD/target/release/agentmesh" python3 python/tests/live_daemon.py
```
