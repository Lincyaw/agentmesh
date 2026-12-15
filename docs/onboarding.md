# One-command enrollment

On a machine already connected to your private relay, create a private bootstrap invitation:

```sh
agentmesh invite create --bootstrap --ttl-seconds 3600
```

On the new machine, from this checkout with Rust installed, run

```sh
cargo build --release --locked
./target/release/agentmesh join
```

Paste the returned `amb1_` code when prompted. For unattended installation, supply it
through `AGENTMESH_INVITE_CODE` or `--code-file /private/path/invitation.txt`.
The installer never accepts invitation secrets as process arguments.

The join command performs these steps.

1. Installs AgentMesh and cleans up managed legacy integration settings with private backups.
2. Configures the private relay and its authentication token, forcing relay-only
   transport with public discovery and public DNS fallback disabled.
3. Redeems the expiring, single-use invitation and establishes mutual membership.
4. Publishes `~/agentmesh-workspace` as `workspace` and grants read, write and execute
   access to the **inviting machine**, so its sessions can connect immediately.
5. Installs a user service where systemd or launchd is available. Containers without
   a user service manager retain automatic daemon startup when the CLI connects.

Run `agentmesh whoami` inside each receiving session. Install and authenticate your model CLI separately.

The inviter must remain online during redemption. Each new machine needs its own
invitation. Repeating installation on the same admitted machine is safe while the
code remains valid. A new identity cannot reuse it. Existing installations with a
different relay, credential, transport, or explicit name are preserved and rejected
with an actionable error; use a separate data directory to join another network.

The bootstrap code contains the shared relay credential. Keep it private and share
it only with machines you trust. The network admission is single-use and expires;
the relay's shared credential remains valid independently of that expiry. Public
peer tickets and membership synchronization never include that credential.

Commands run as the remote Unix user. The dedicated workspace is a file-tool scope,
not an OS sandbox for shell commands. Revoke a controller's access locally with:

```sh
agentmesh workspace revoke --name workspace --peer <inviting-machine-id>
```

## Relay DNS without an extra daemon

When the relay certificate hostname needs an explicit address, a daemon profile can use:

```json
{
  "name": "server",
  "relay_url": "https://relay.example.com:9443",
  "relay_token_file": "/private/path/relay-token",
  "relay_only": true,
  "relay_resolve": "192.0.2.10"
}
```

The binary resolves only that relay hostname to the pinned IP internally. TLS still
checks the original hostname. No Python DNS helper, `/etc/hosts` edit, public DNS
service or public discovery is needed. `relay_resolve` and `dns_server` are mutually
exclusive. Configure and restart the inviter with this profile before exporting a
portable bootstrap invitation; a local `dns_server` address cannot be shared with
another machine.

## Supported platforms and prerequisites

On headless Linux, a user service stays active after logout when user lingering is
enabled; otherwise it follows the OS user-session lifecycle. The AgentMesh CLI can restart a configured daemon on demand.
