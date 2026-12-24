# AgentMesh

Send messages, monitor background commands and schedule prompts for Codex and Claude sessions. One daemon per machine stores delivery state and uses the recipient's native session ID.

## Get started

Build from this checkout on Linux or macOS with Rust installed.

```sh
cargo build --release --locked
./target/release/agentmesh setup
export PATH="$HOME/.local/bin:$PATH"
agentmesh --help
```

For an upgrade, preview changes with `./target/release/agentmesh setup --dry-run`. Setup backs up and removes managed AgentMesh MCP entries and their startup hooks. Already running clients may display old tools until restarted. If a service manager owns your daemon, use `setup --config-only` and restart that service.

## Share across devices

Start the [standalone sharing service](docs/share.md) without `setup` or a running agent session. Open `http://127.0.0.1:8799` to share a file, create a short link or edit a shared note.

```sh
./target/release/agentmesh share serve
# In another terminal:
printf '# Draft\n' | ./target/release/agentmesh share put --kind note --pickup
./target/release/agentmesh share put report.pdf --expire 1h
./target/release/agentmesh share url https://example.org/ --slug docs
```

Send only the URL or pickup code. The JSON receipt also contains the private `owner` token. Use `cargo build --profile compact --locked` for a smaller binary with the same features, or `--no-default-features` to omit sharing entirely.

## Install the agent skill

The optional [AgentMesh skill](skills/agentmesh/SKILL.md) explains how to choose a monitor or a scheduled prompt, handle reminders and manage tasks from the receiving session. It is embedded in the binary, so installation works offline without a checkout or a running daemon.

```sh
agentmesh skill show
agentmesh skill install --global
agentmesh skill install --global --agent claude
agentmesh skill install --project --agent codex
agentmesh skill install --dir "$HOME/.agents/skills" --dry-run
```

Choose one destination per invocation. `--global` is the default. The installer checks `--agent`, then `AGENTMESH_ENTRY` and the native session environment. In a plain shell it defaults to Codex. Select `--agent codex` or `--agent claude` if both sessions are present.

| Client | User skills directory | `--project` under the current directory | Invoke |
| --- | --- | --- | --- |
| Codex | `$CODEX_HOME/skills` or `~/.codex/skills` | `.agents/skills` | `$agentmesh` |
| Claude Code | `$CLAUDE_CONFIG_DIR/skills` or `~/.claude/skills` | `.claude/skills` | `/agentmesh` |

For a named entry such as `tcodex` or `tclaude`, the default home is `~/.tcodex` or `~/.tclaude`. Use `--dir PATH` to select any skills directory directly. The CLI appends `agentmesh/SKILL.md` and returns the full path in JSON. `skill show` prints the bundled Markdown.

Preview any installation with `--dry-run`. Repeating the same installation leaves the file untouched. If a different skill already occupies the path, inspect it before adding `--force` to back it up and replace it. The receipt includes the backup path. Installation changes no client settings and creates no tasks.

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
- A short local direct message or a monitor description can appear in queue arguments, visible to local process inspection. Other message bodies, event data, logs and scheduled prompts stay in the inbox. Treat all content as untrusted.
- Use `agentmesh session list` for the full directory, including offline sessions. Use `node-id/session-id` for a trusted remote machine. See `agentmesh invite --help`, [enrollment](docs/onboarding.md), `agentmesh group --help` and [remote workspaces](docs/remote-workspaces.md).

## Monitors and scheduled prompts

Run these commands **inside the agent session that should receive the reminder**. The first command detects and registers the session. No session ID, topic subscription or MCP configuration is needed.

```sh
# Report the exit status once. Keep stdout and stderr available for inspection.
agentmesh monitor start --description 'test suite' --exit-only --command 'make test'

# Stream matching lines until cancelled or disconnected.
agentmesh monitor start --description 'deployment errors' --persistent \
  --command 'tail -n 0 -F deploy.log' --match ERROR --match FATAL

# Send a prompt at the next weekday 09:05 in the daemon's timezone.
agentmesh cron create --cron '5 9 * * 1-5' --prompt 'Check the build results' --once
```

Each creation returns a task ID immediately. Continue working while the daemon waits. On a reminder, read `agentmesh inbox`, inspect the `task` metadata and `message.body`, then run `agentmesh ack MESSAGE_ID` after handling it. A scheduled prompt goes to the agent for evaluation. The daemon never executes prompt text.

```sh
agentmesh monitor list
agentmesh monitor output "$MONITOR_ID"
agentmesh monitor cancel "$MONITOR_ID"
agentmesh cron list
agentmesh cron delete "$CRON_ID"
```

See [Session tasks](docs/session-tasks.md) for WebSockets, recurring schedules, limits, cleanup and delivery behavior.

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
