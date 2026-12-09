# AgentMesh Python SDK

A standard-library-only client for the [AgentMesh daemon](../README.md) on
macOS and Linux. Requires Python 3.10+ and a running daemon that supports
`agentmesh event`. No CLI subprocess, broker, or Python runtime dependency.

From the repository root:

```sh
python -m pip install ./python
```

Install from this checkout, preferably in a fresh virtual environment. The
[`agentmesh` package on PyPI](https://pypi.org/project/agentmesh/) is unrelated;
`pip install agentmesh` does not install this SDK.

Use the same data directory as `agentmesh --data-dir`. Omit `data_dir` to
use `AGENTMESH_DATA_DIR` or AgentMesh's platform default. Use the local
session **UUID** from `agentmesh session list` (or MCP `whoami`) to subscribe.

```python
from agentmesh import Client

mesh = Client()
mesh.subscribe("<local-session-uuid>", "build.finished")  # only needed once per session
receipt = mesh.publish("build.finished", {"run_id": "42", "status": "passed"})
print(receipt["id"], receipt["recipients"])
```

Publish accepts plain text or a mapping serialized as JSON text; the session
receives it in the existing inbox `body` field. Publish is local and matches
exact topics. An empty recipient list means no matching subscriptions. A
receipt confirms the inbox update, not that the agent woke or processed it.

Use `mesh.list_subscriptions(session_id)` to inspect current subscriptions and
`mesh.unsubscribe(session_id, "build.finished")` to stop future delivery.

For direct messages, use the private `credential_file` reported in the
sending MCP bridge's `session_registered` diagnostic. It must represent a
currently live execution; don't copy it to another machine or commit it.
Use full `node-id/session-uuid` recipient addresses:

```python
mesh.send(
    credential_file="/path/to/private/session-credential.json",
    to="<node-id>/<session-uuid>",
    body="The build report is ready.",
)
```

`send` supports multiple recipient addresses, or a named `group` instead of
`to`. It queues ordinary mail using the existing daemon policy and transport;
only topic events are local-only. An event publisher does not need a session
credential because it uses the private local daemon socket.

The SDK does not start a daemon or retry writes. `DaemonUnavailable` means
the connection failed; `DaemonRejected` means the daemon returned an error.
If you get `OutcomeUnknown`, check the inbox or delivery state before
retrying: the request may have been applied before the connection dropped.

```sh
PYTHONPATH=python python -m unittest discover -s python/tests -v
```
