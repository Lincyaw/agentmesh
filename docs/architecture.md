# Agentmesh architecture

Agentmesh is a single Rust executable for macOS and Linux.
Each machine runs one daemon with one persistent iroh identity and one local SQLite database.

The short-lived CLI registers the native session ID and delivery entry with the daemon over a private Unix socket.
The same OS account is the local trust boundary. A private registration file lets subsequent commands use the same route without a background process per session.
The daemon stores the profile and invokes its queue command or the Claude messaging socket.
Registration survives daemon restarts until disconnect. Delivery state and subscriptions are keyed by session ID.
On first upgrade, known Codex thread IDs replace generated IDs in routing tables. Stored historical message envelopes retain their original attribution.

## Identity and discovery

A machine persists its secret key across restarts.
A pairing ticket contains only its public identity, display name and connection addresses.
Manual pairing imports both public tickets.
The normal enrollment flow uses an expiring, single-use invitation containing the inviter ticket and a random 256-bit bearer secret.
The inviter stores only its digest and validates expiry from its own database.
Redemption atomically persists membership and binds the invitation to the authenticated joining endpoint, permitting retries only from that same endpoint.
The encrypted response supplies the network credential and public member tickets.
Members authenticate membership synchronization with that credential and update peer allowlists, without synchronizing harness credentials or message histories.
Any member can invite another machine; the first inviter is not a persistent coordinator.
A network is a mutually trusted fleet with at most 256 machines, and a data directory holds one network.
Manual peers do not automatically become network members.
An iroh identity proves which machine connected; it does not automatically authorize that machine.
Session addresses are `<endpoint-id>/<session-uuid>`.
A claimed native ID is pinned to its entry and home.
Remote directory queries fetch only the directly trusted peer's public session metadata.
Socket paths, harness credentials and wake tokens stay on the local machine.

## Message protocol

The custom ALPN is `agentmesh/messages/1`.
Bounded JSON requests use one bidirectional QUIC stream per operation.
Remote operations cover invitation redemption, authenticated network-member synchronization, session-directory queries and message delivery.
Remote callers cannot invoke local administrative operations.
Workspace operations additionally require explicit per-peer grants on the executor.
An execute grant permits shell commands with that daemon account's permissions.
The receiver verifies that the message sender's machine matches the authenticated connection identity.
The message recipient must be an existing local session.

The sender transactionally persists the message and recipient deliveries before reporting acceptance.
The receiver persists each delivery before returning a transport receipt.
Messages are deduplicated by sender identity, message ID and recipient.
Retries after a lost receipt reuse the same immutable message.
Transport delivery, application acknowledgement and a reply are distinct concepts.
An offline recipient machine has no relay mailbox: messages remain in the sender's outbox and retry when both daemons are online.
The iroh transport uses explicit peer addresses and an optionally configured self-hosted relay.
The Minimal endpoint preset has no public node address lookup or publication.
No public relay is selected by default, and DNS fallback resolvers are disabled.
The system resolver (or an explicit private DNS server) resolves only required hostnames, such as the configured relay.
Every outgoing call filters peer addresses against the configured relay URL, even
when a persisted ticket, invitation or synchronized member advertises another relay.
Relay-only mode also filters direct addresses; a peer with no permitted address fails
before a network dial. Invalid relay-only or DNS profiles fail before daemon upgrade
can stop the previous version.
The application has no central server.
An optional custom relay can use a shared token supplied through a private, owner-controlled file.
The token stays on the local machine and is excluded from pairing tickets and error output.

## Session reminders

The daemon selects one pending row per session to track submission and retries. A backlog produces a single count, regardless of page size. While a reminder is in flight or awaiting a read, later arrivals stay quiet. The state survives restarts.

A read or acknowledgement that includes a new message from this batch ends the reminder. The transaction suppresses further reminders for the current backlog while preserving the read and acknowledgement state of every other item. Empty filters and repeated reads of older pages do not end a newer reminder. Only later arrivals can start the next batch.

Failed submissions share a retry budget across the batch. If a worker finishes after a read, its result cannot suppress newer arrivals.

## Local session tasks

Monitor and cron requests travel over the same private Unix socket as session registration. They require a claimed native route and the current execution lease. The daemon always takes the owner from that lease. There is no peer task operation or arbitrary notification destination. A resource ID alone grants no access.

Monitors share the executor's process groups, bounded pipe drains, capture files and shutdown handling. A bounded channel decouples stdout and WebSocket reads from SQLite writes. Batches contain selected events and loss counts. A separate terminal notification records the result even when the queue fills. The mailbox database stores a fingerprint for retries and never replays commands or reconnects streams on startup.

The scheduler sleeps until the earliest due minute or a schedule change, with periodic clock checks while schedules exist. It advances each due schedule and inserts its prompt in a single mailbox transaction. An unread prompt suppresses duplicates. The scheduler has no shell execution path.

Each delivery carries daemon-generated `task` metadata alongside the message. It goes directly to the owner's inbox. Topic filters work on the envelope and subscriptions never fan these events out. A batch from one monitor keeps its label and ID in the native reminder. Mixed batches use a count. The client controls how reminders appear and when a turn starts. See [Session tasks](session-tasks.md).

## Remote workspaces and jobs

The executor uses a separate private `execution.sqlite` database for workspace roots,
per-machine grants, and durable job records; mailbox delivery never replays execution.
Only owner-side Unix IPC exposes workspace administration. An iroh peer is always
identified from its authenticated connection, and authenticated session requests carry their
execution lease. Enrollment, membership gossip, and messages do not add grants.

Read/write tools resolve paths relative to directory descriptors with `O_NOFOLLOW`.
They reject parent traversal, special files and oversized or non-UTF-8 text.
File replacement checks the previous content hash and publishes by atomic rename;
create-only writes use no-replace publication. This serializes Agentmesh writers,
while independent local writers and shell jobs must coordinate their own edits.

Command admission persists `(caller machine, request ID, inputs)` before spawning.
The detached admission task completes even if its RPC caller disconnects.
Repeated inputs return the same job, while conflicting reuse fails.
Each job has a process group, a timeout, separate bounded output files and byte cursors.
Pipe drains run concurrently. After a process ends or is killed, inherited pipes have
a bounded drain grace period, then are closed with explicit incomplete-output flags.
Output chunks retain incomplete UTF-8 suffixes for the next read.
Daemon restart marks unfinished jobs interrupted and never respawns them.

Execute permission grants account-level access, rather than a directory sandbox.
Revocation cancels that machine's active jobs and rejects future workspace requests.
Jobs are shared by sessions on their originating machine and hidden from other machines.
See [Remote workspaces](remote-workspaces.md).

## Groups

A group is an explicitly managed local address list.
Sending to a group snapshots its members and persists one delivery per recipient in the same local transaction.
Members can span trusted machines and local sessions.
Every message carries a conversation ID, optional reply ID and original sender address.
The first version provides reliable group fanout rather than replicated membership or total ordering across writers.
