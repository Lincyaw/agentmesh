# AgentMesh

Send messages directly to Codex and Claude sessions. One daemon per machine stores delivery state and uses the recipient's native session ID. The CLI handles registration, sending, replies and acknowledgement.

## Get started

Build from this checkout on Linux or macOS with Rust installed.

```sh
cargo build --release --locked
./target/release/agentmesh setup
export PATH="$HOME/.local/bin:$PATH"
agentmesh --help
```

For an upgrade, preview changes with `./target/release/agentmesh setup --dry-run`. Setup backs up and removes managed AgentMesh MCP entries and their startup hooks. Already running clients may display old tools until restarted. If a service manager owns your daemon, use `setup --config-only` and restart that service.

## Messaging

In the receiving session, run `agentmesh whoami` once. Copy its `id`. In another session run

```sh
agentmesh sessions
agentmesh send "$SESSION_ID" "Please review the build"
```

In the receiving session use the message ID returned by `inbox` for replies and acknowledgement.

```sh
agentmesh inbox
agentmesh reply "$MESSAGE_ID" "Reviewed"
agentmesh ack "$MESSAGE_ID"
```

- Codex uses `CODEX_THREAD_ID`. The daemon runs `queue --thread` through `codex`, `tcodex`, `codex-proxy` or `codex-proxy2`, selected by `CODEX_HOME`. Use `AGENTMESH_ENTRY` for custom homes. Conflicting registrations fail to prevent misdelivery.
- Claude uses `CLAUDE_CODE_SESSION_ID` and its native messaging socket. Refresh registration after the socket changes.
- The first session command registers the route. It persists across restarts. Online means delivery is configured. Run `agentmesh disconnect` to disable it until your next session command.
- A single short local direct message can appear in queue arguments, visible to local process inspection. Single long messages, events and remote deliveries show only an ID. Multiple messages produce a count only. Treat all content as untrusted.
- Use `agentmesh session list` for the full directory, including offline sessions. Use `node-id/session-id` for a trusted remote machine. See `agentmesh invite --help`, [enrollment](docs/onboarding.md), `agentmesh group --help` and [remote workspaces](docs/remote-workspaces.md).

## Local events

Use one exact, case-sensitive topic per filter. Run the subscription commands inside the target session. A local script can publish without a session.

```sh
agentmesh subscribe build.finished
agentmesh subscriptions
echo 'Build passed' | agentmesh event publish build.finished
agentmesh inbox --topic build.finished
agentmesh inbox --subscription-id "$SUBSCRIPTION_ID"
agentmesh unsubscribe build.finished
```

The two filters can be combined. A new subscription for a previously removed topic gets a fresh ID. Use `agentmesh event --help` to manage subscriptions from a regular shell.

### Check delivery

```sh
agentmesh session inspect
agentmesh session inspect "$SESSION_ID"
agentmesh session pause "$SESSION_ID"
agentmesh session resume "$SESSION_ID"
agentmesh event move build.finished --from "$OLD_ID" --to "$SESSION_ID"
```

- During upgrade, unambiguous Codex routes and subscriptions move to the native ID. Check offline subscriptions before moving them manually. A move preserves the subscription ID and applies to future events only.
- The daemon sends one reminder per session, even for a backlog of hundreds. Once submitted, later messages accumulate silently across restarts. The count reflects the moment of submission.
- Reading or acknowledging any new message in that batch enables reminders for future arrivals. Empty filters and re-reading an old page have no effect. Other pages stay available without a second reminder. Run `agentmesh inbox`, process each page, then `agentmesh ack ID...` and repeat until empty.
- Use `agentmesh session inspect` to check `awaiting_read`. Pausing keeps incoming messages. Resuming preserves retry limits.
- An unavailable target gets up to three retries. An uncertain result allows at most one further attempt within that budget. A batch shares this retry budget. Attempts are spaced at least five seconds apart per session.
- The publisher reports storage at the recipient. Processing and acknowledgement are separate steps.

Subscriptions persist in the daemon's database and apply only to future publishes. Unsubscribing does not remove already delivered inbox items. Topics do not support glob matching or cross-machine routing. Only processes with access to this machine's private daemon socket can manage subscriptions or publish; an event never grants user approval or executes a command. Topic names are dot-separated ASCII segments (letters, digits, hyphens, underscores; at most 128 bytes). A session can subscribe to 128 topics, a topic can have 256 subscribers, and bodies are limited to 64 KiB.

## Python SDK

Add the [Python SDK](python/README.md) to a uv project. It uses the local daemon and shares the CLI's session ID and delivery settings.

```sh
uv add "agentmesh @ git+https://github.com/Lincyaw/agentmesh.git@python-v0.2.0#subdirectory=python"
```

```python
from agentmesh import Client

mesh = Client()
print(mesh.whoami()["id"])
print(mesh.sessions())
mesh.send(session_id, "Please review the build")
```

Use `mesh.inbox()`, `mesh.reply(message_id, text)` and `mesh.ack(message_id)` to process messages. Scripts can call `mesh.publish(topic, body)` without a native session.

## Validation

Run `cargo test --locked` and `AGENTMESH_BINARY="$PWD/target/release/agentmesh" python3 -m unittest discover -s tests`. See the [architecture](docs/architecture.md) for transport and permission details.

## License

[MIT](LICENSE).
