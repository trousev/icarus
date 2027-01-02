# Tailscale plugin: give Icarus an in-process tailnet node

## Problem and scope

Icarus needs to reach services on a tailnet (the next consumer is the IMAP/SMTP plugin, whose
server address and port are configured per person in "AI capabilities"). Today the service has no
way to connect to a tailnet host: the pi container is not an Icarus component and has no tailnet
identity.

In scope:

- a new compiled plugin `tailscale` with an embedded userspace node (`geiserx_tailscale = =0.77.2`,
  the maintained fork of `tailscale/tailscale-rs`) that joins a tailnet through interactive login;
- an administrator-only page that connects the node, shows its state and the visible tailnet hosts,
  and leaves the tailnet;
- a generic host network door (`Capability::Network`, `Call::network().connect(host, port)`) that
  any plugin uses without naming tailscale; the tailscale plugin contributes a `NetworkProvider`
  route so enabled providers are tried before plain TCP.

Out of scope: exposing Icarus's panel through the node (Serve/Funnel), advertising subnet routes or
exit nodes, Taildrop, auth-key configuration, per-user settings, AI tools for tailnet access, and
periodic key rotation. Those are later extensions on the same node.

## Access

- Every route under `/api/plugins/tailscale/data` calls `env.call("tailscale", &headers)` and then
  `call.require_page(Access::Admin)`. A guest or user gets 403, not a hidden control.
- The page is declared `PageDef::admin("tailscale")`; the host filters `/api/plugin-pages` by level.
- The plugin declares no `Settings`: there is nothing to show through the generic settings endpoint,
  and everything this plugin configures is the node lifecycle on the admin page.
- The network provider is only reachable from other compiled plugins through the host network
  door; the container and the model never see credentials or raw tailnet sockets. A plugin that
  exposes tailnet reachability to users still enforces its own access checks.

## Screen

Entry: "AI capabilities" → "Tailscale", administrator only. One column (`--content-w`), same shell
as other plugin pages (`cap-head`, `cap-title`). Nothing is rendered until the first status snapshot
arrives, so a connected node never flashes "Connect to tailnet".

States:

| State | What the page shows |
|---|---|
| `disconnected` | Primary button **Connect to tailnet**. |
| `connecting` | Muted line "Connecting…"; ghost **Cancel** (local teardown: stop the node and remove keys). |
| `authorizing` | "Confirm the device in Tailscale." + primary link **Open Tailscale** (`authUrl`, `target=_blank`, `rel="noopener noreferrer"`) + ghost **Cancel**. |
| `approving` | "Waiting for approval in Tailscale." + ghost **Cancel**. |
| `connected` | Node line (name, tailnet IPv4, optional tailnet name) with ghost **Leave tailnet** on its right; a flat list of visible tailnet hosts (online dot, name, IPv4). |
| `error` | Short error line; primary **Connect again** (tears down the failed node and starts a new join) + ghost **Leave tailnet**. |

`Connecting…` covers both startup and transient registration retries (`DeviceState::Failed` whose
reason is not permanent); the crate retries by itself, so no destructive action is required.
Permanent states (expired key, removed node, permanent failure) show `error`. The watcher's
`DeviceState` mapping is covered by a unit test per branch.

Clicking **Connect to tailnet** starts the node, opens a blank browser tab synchronously in the
click handler, and navigates it to the Tailscale confirmation URL as soon as the control plane
returns it ("Add device" / "Yes, add"). If no URL arrives before the request times out, the blank
tab is closed, the page stays in `connecting` and polls; once `authUrl` appears it shows
**Open Tailscale**. If a popup is blocked, the link in `authorizing` is the fallback. `authUrl` is
accepted only from the control response (https), never echoed from request input.

The host list is a flat list of rows with a 1 px divider, reusing the plugin-row rhythm: solid
7 px online dot (`--ok` online, `--border` offline, accessible `title`/`aria-label` "Online" /
"Offline", no pulse or text badge), name that truncates, IPv4 in mono on the right; at 375 px the
name truncates and the IPv4 stays inline, with no horizontal scroll. The node line wraps and its
button stays reachable. The page adds 36 px of top clearance on narrow screens so the floating menu
button does not cover its heading, without changing the shared admin padding. Actions wrap with
10 px gaps and never overflow. The hosts list is sorted by name and excludes the self node (it is
already shown on the node line); an empty list is plain muted text "No other devices on this
tailnet." with no box. The node line shows the tailnet name when known. Copy is English source,
Russian in `crates/panel/locales/ru.json`.

The page polls `/status` every 2 seconds while mounted and clears the interval on cleanup.

## Server behaviour

- The plugin declares `Files`, `Ui` and `NetworkProvider`. `HostApi::plugin_dir(plugin)` returns
  `Result<PathBuf>` and refuses a plugin without `Files`; the plugin creates its directory 0700 and
  keeps `keys.json` (0600, written atomically by `tailscale::config::save_key_file`) and a small
  `accepted` marker in it.
- The node is configured with `ephemeral = false`, `client_name = Some("icarus")`,
  `requested_hostname = Some("icarus")`, `accept_dns = true` (take tailnet DNS from control), and no
  stored auth key.
- `keys.json` is created by `load_key_file` before approval, so existence alone is not "joined".
  A background watcher marks `accepted` when the device reaches `DeviceState::Running` and saves
  every rotated key from `watch_key_state`. `start(host)` auto-starts the node after a restart only
  when `accepted` exists; an interrupted unapproved join does not silently start a node on boot.
- Concurrency is serialized by a lifecycle mutex plus one `Mutex<NodeState>` with a generation
  counter, and a device `RwLock` gate: status/dials hold a read guard, teardown takes the write
  guard and waits, so no `Arc<Device>` clone can survive and defeat the final shutdown. `start_node`
  is single-flight; `connect`, a restart reconnect and repeated clicks cannot create two devices.
  `shutdown` bumps the generation, stops the watcher and awaits its current write, aborts and awaits
  the start task, logs out when requested (logging a failure or timeout because the device may
  linger until expiry), shuts the runtime down, then removes the acceptance marker and keys
  unconditionally and reports a removal failure instead of pretending to be disconnected.
  `connect` only tears down a device in a permanent state (`Expired`, `NodeRemoved`, permanent
  `Failed`); a transient status or registration error keeps retrying.
- `POST /connect` tears down a node in `error` first, starts the node when none is running, then
  waits up to 15 s for a settled state (auth URL, connected, or error) and returns the snapshot.
  `GET /status` returns `{ state, authUrl?, error?, node?, tailnet?, hosts }` from
  `Device::status()`. `POST /leave` is logout + shutdown + key deletion; **Cancel** in pending states
  calls the same route (the node was not registered yet; logout is a no-op).
- `Plugin::stop()` is a new host lifecycle hook called when the administrator switches a plugin off. For tailscale it stops the node, watcher and start task but keeps
  `keys.json` and `accepted`, so enabling the plugin again reconnects the same tailnet device; the
  page's **Leave tailnet** is the explicit logout that forgets it. Disabling never leaves an
  orphan node running without a reachable page.
- `Plugin::network_provider()` returns the `NetworkProvider`: when the node is `Running`, a name is
  resolved through the node's in-memory netmap/MagicDNS lookup and an IP is claimed only when it is
  the node itself, a peer, or a routed subnet; otherwise `Ok(None)` lets the host try the next
  provider or plain TCP. Only `https` login URLs are exposed. Consumers declare `Capability::Network` and call
  `call.network()?.connect(host, port)`; the host wraps the stream in `NetStream` (tokio
  `AsyncRead`/`AsyncWrite`, so `tokio-rustls` and IMAP/SMTP clients accept it) and never exposes the
  tailscale crate or stream type. IPv4 is the default; IPv6 addresses from status are filtered when
  unspecified (`::`). `authUrl` is accepted only when the control server returns an `https` URL.

## Risks and tests

- `geiserx_tailscale` is an unofficial, pre-audit fork pinned exactly to `0.77.2` with default
  features off; its MSRV is 1.94.1, matching the workspace `rust-version`. The plugin isolates it
  and its stream type behind one crate and the generic network door. It requires
  `TS_RS_EXPERIMENT=this_is_unstable_software`, set once in `main` before the tokio runtime starts;
  tests that exercise a real `Device` set it before building their runtime or run the service as a
  subprocess (the current tests never start a device except the live verification).
- Unit tests in the plugin cover every `DeviceState` branch and the JSON view shape (including
  camelCase and omitted fields). Integration tests cover admin-only access (admin 200, user/guest
  403), the disconnected snapshot without starting a node, and the generic network door using an
  enabled provider before falling back to plain TCP. Live verification joins a real tailnet through
  the page, sees peers, opens a TCP stream through the door to a tailnet host, leaves, and confirms
  the node is gone.
- No conversational evals: the plugin has no prompt, tool, extension, model call or setting, so
  there is no model behaviour to judge. It is infrastructure with deterministic server contracts,
  covered by integration tests. The read-only-inspector exemption wording in `AGENTS.md` does not
  name this case; this design treats "no AI surface" as the reason not to create a fake dataset,
  and the architecture doc should be read that way for non-AI infrastructure plugins.
- The host still starts jobs for disabled plugins? No: switching a plugin off calls `stop()` and
  disables its routes and provider registration on the next call; the network provider is only
  collected while the plugin is marked enabled.
