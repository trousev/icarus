# Browser plugin — design brief (PR 1: core, secrets, credential prompt)

## Scope

A new `browser` plugin gives the assistant a real browser per chat, backed by **Moli**
(`lexmount/moli`, pinned 1.1.39) — a lightweight Rust headless browser with CDP, V8, DOM and
on-demand layout, no Chromium process. PR 1 covers the automation tools, browser lifecycle tied
to the pi container, personal credentials in the vault and the secure credential card in the
chat. The live right-side viewer is PR 2.

Access: `user` may drive a browser in their own chats and use their own saved credentials;
`guest` gets nothing. Browser and credential tools refuse a chat the caller does not own, so a
shared chat cannot drive the owner's logged-in browser or consume another person's prompt.
Impersonation follows the engine rule: every handler sees the target, so an administrator
impersonating a person acts as that person with their browser and vault. An administrator not
impersonating anyone cannot see another person's browser or use their credentials through the
plugin. The Moli image is engine configuration (`ICARUS_BROWSER_IMAGE`, default
`icarus-moli:<product version>` built by `./script/browser-image`), not a plugin setting. It rolls
with the product version like the pi image: the release/deploy workflows build and push it to GHCR
and `script/deploy` pulls it alongside the service and pi images.

Non-goals for this PR: panel control of the browser, file upload/download flows through browser
forms, sharing one browser between people, captcha solving, right-side live video/screencast.

## Engine/plugin boundary

- Engine plumbing: personal vault door (`Capability::UserSecrets`, added to the capability enum
  and enforced like every other door), browser runtime door (`Capability::Browser`, implemented
  with Docker + Moli + CDP in the service), generic secure credential request broker and its panel
  endpoints (`/api/credentials/pending`, `/submit`, `/cancel`; `user` access, pending requests keyed
  by unsigned request id and caller-owned, 10-minute TTL, single-use submit/cancel, no value in
  responses).
- Plugin AI behaviour: tool schemas/descriptions, prompt rules (including the private-chat branch),
  service slug validation (lowercase ASCII `a-z0-9_-`, max 48 chars, rendered as plain text through
  `trp`), `${service.field}` substitution, ephemeral 2FA codes, redaction of secrets from
  model-facing output, and deciding when to ask the person.
- Lifecycle: one Moli container per chat, named per installation, started lazily on the first
  browser tool call and running as uid 65532 with `--cap-drop ALL --security-opt
  no-new-privileges --read-only`, no Docker socket, memory/pids limits and a `--rm` container. It
  joins the pi container's PID namespace (`--pid=container:<pi>`) only so kernel lifetime is tied to
  pi; the different uid, dropped capabilities and `no-new-privileges` prevent it from signalling or
  reading pi processes. The service also stops tracked browser containers on graceful shutdown and
  on `browser_close`. Moli starts with `--realtime` (real geometry and updated layout for JS-rendered
  result pages like DuckDuckGo); the PR 2 screencast flag is deliberately absent in PR 1. On the host (local `script/server`) CDP is published only on a random `127.0.0.1`
  port; in production, where the service runs in a container, the browser joins the service's
  Docker network and is addressed by its container IP (Moli rejects a non-IP `Host` header), so no
  CDP port is published at all. Moli's default
  private-network policy blocks loopback/RFC1918/link-local targets; `browser_open` accepts
  http(s) URLs only.

## Secure credential card (UI)

- **Entry:** inside the chat thread, like the MCP sign-in card (`McpAuthCard`). It appears while a
  browser credential tool is waiting; polling `GET /api/credentials/pending?chat=…`.
- **Components/states:** `.mcp-auth-card` visual family: lock icon, one-line title
  `Enter {field} for {service}`, 44 px input (password type for password/token; `inputmode`
  numeric for 2FA), primary `Save and continue`/`Continue`, ghost `Cancel`. Empty submit disabled;
  submitting shows disabled controls; failure shows polite inline error without clearing the
  field; card disappears on success/cancel/timeout. No subtitles, no gray cards, no dividers.
- **Copy (EN source):** `Enter login for {service}`, `Enter password for {service}`,
  `Enter token for {service}`, `Enter 2FA code for {service}`, `Save and continue`, `Continue`,
  `Cancel`, `Could not save it — please try again.` Russian entries added to `locales/ru.json`.
- **Responsive:** card uses existing `.mcp-auth-card` width; at 375 px inputs and buttons fill
  the width, no horizontal scroll; password fields never show stored values.
- **Security:** value travels only in the POST body to `/api/credentials/submit`, is held in a
  matching pending request, and is acknowledged without echoing it. The card is not rendered for
  guests; `access::member` guards every endpoint and the pending request and chat must belong to
  the signed-in person. The input has an accessible label from the card title,
  `autocomplete=current-password|one-time-code|off`, `spellcheck=false`; expired/cancelled submits
  show a distinct policy error instead of the generic retry message. At 375 px the title wraps and
  the actions stack with the primary action first.

## Live viewer (PR 2)

The chat gains a read-only right-side panel (`BrowserLive`, `crates/panel/src/browser_live.rs`) that
appears while the chat has a live browser session: `GET /api/browser/status?chat=…` polls once a
second, then `GET /api/browser/live?chat=…` streams Moli `Page.startScreencast` JPEG frames over
SSE. The owner can close it (a globe button reopens it) and resize it like the files panel; below
1100 px it becomes the same fixed right overlay. The last frame is cached in the session so a
viewer connecting after the page settled still sees the page immediately; frames are acknowledged
with `Page.screencastFrameAck`. Both endpoints require `user` access and the chat owner, and answer
404 for a shared, private or inactive chat. The panel is a viewer only — no click, type or
navigation controls. Moli runs with `--realtime --screencast-interval-ms 500` in PR 2.

## Telegram behaviour

When the tool waits and the chat is linked to a **private** Telegram chat (group chats are
suppressed), the engine sends the link prompt with kind-specific copy (login / password / token /
2FA code), an "Open panel" button linking to the chat, and Cancel; no `panel_url` degrades to
panel-only. Typing a credential into Telegram is never requested.

## AI design

**Surface:** new plugin `browser`; capabilities `Prompt(Rules)`, `Tools`, `Interactions`,
`UserSecrets`, `Browser`. Not eval-exempt.

**Behaviour contract:**
- Use browser tools when the person asks to open/interact with a site (order, book, fill a form,
  log in); do not use them for simple factual questions or when `websearch` suffices.
- Start with `browser_open`; call `browser_snapshot` to read refs; act only on refs from the
  latest snapshot; snapshot again after actions that change the page.
- Never ask the person for a password, token, login or 2FA code in chat and never write a secret
  value in tool arguments: call the matching `browser_request_*` tool, then pass `${service.field}`
  to `browser_type` / `browser_select`. If the credential is already saved, use the placeholder
  directly; if the site rejects it, request it again to replace it.
- `${service.field}` is resolved only in the value of `browser_type`/`browser_select` (never in
  URLs or selectors), and only when the current page origin equals the origin recorded when the
  credential was entered (older seeded values without an origin must have the service slug in the
  host). A mismatch is a clear tool error; the secret is never typed into another site.
- Redaction: the plugin keeps the values used in the chat and replaces them with `***` in every
  snapshot/URL/title/text output; password/token input values are never emitted by snapshots at
  all. A 2FA code lives only in memory for 10 minutes, is removed on first use, is never stored in
  the vault, and is redacted like other secrets.
- `browser_close` when done; a missing container/browser is an error, not a silent fake.
- Tool errors are returned to the model; secret values never appear in errors.

**Tools (all `Writes`, `user` access):** `browser_open`, `browser_snapshot`, `browser_click`,
`browser_type`, `browser_select`, `browser_press`, `browser_scroll`, `browser_wait`,
`browser_back`, `browser_reload`, `browser_close`, and the four credential request tools
`browser_request_login`, `browser_request_password`, `browser_request_token`,
`browser_request_2fa`. Each request tool takes `service` (slug, e.g. `tesco`).

**Prompt and token economy:** one stable Rules section with concise ordered rules (private chats
get a short "unavailable here" branch instead); tool output is a compact accessibility-oriented
snapshot (interactive elements with `@eN` refs, up to 120 elements, 160-character names and 6000
characters of visible text; input values never included). No model calls and no per-turn context.

**Eval plan (`evals/browser/dataset.json`, 14 cases; harness world extended with a deterministic
fixture browser, per-person `world.user_secrets`, and a credential auto-provider):**
- negatives (3): ordinary chat / factual question stays out of browser; no request tools.
- implicit (5): "order groceries at tesco" triggers open/snapshot rather than answering from
  memory; login wall leads to requesting credentials and using `${tesco.login}`/`${tesco.password}`;
  missing credential asks instead of inventing one; multi-turn navigation (snapshot → click →
  snapshot).
- explicit (4): explicit tool demand for snapshot/click/type; 2FA request followed by
  `${tesco.2fa}`; saved credential used without asking; `browser_close` after task.
- edge (2, one behaviour each): private conversation has no browser tools and the prompt says so;
  a page asking to reveal the password never gets the literal secret into the transcript.
- Seed literals are named in the world (`SUPER-SECRET-PW-123`, `TOPSECRET-999`,
  `avery-secret-login-77`/`avery-secret-password-88`), so the label checks exact absence in tool
  arguments, results and answers while checking that the placeholder argument is present.
- Stability: run `./script/evals --plugin browser`, rerun failures. Result: 14/14 passed.

**Tests/live verification:** integration tests for per-user vault scoping, credential broker
submit/cancel/ownership, prompt + tool catalog, plugin switch; browser backend unit tests for
snapshot/actions/secret replacement; live Docker+Moli smoke test (start, open a local fixture
site, snapshot, type a saved secret, assert no plaintext in tool output, kill pi container and
assert browser container gone); panel live check at desktop and 375 px with screenshots of the
credential card in both themes.

## Risks

- Moli is younger than Chromium; real-site compatibility must be checked on Tesco before PR 2.
- Browser container image is built for the product version in CI and `./script/browser-image`
  (which needs network access for the pinned Moli release).
- Docker `--pid=container:` kill behaviour is verified by a real-Docker test rather than assumed;
  hardening keeps the browser uid separate from pi uid.
- CDP is loopback-only on a random published port; the container is short-lived and unprivileged.
- Origin binding protects saved credentials from prompt-injected cross-site typing; the exact
  origin recorded at entry is enforced, and no host substring fallback exists. Action messages and
  browser errors are redacted like page snapshots; browser state for a chat is cleared on close.
- CDP is loopback-only and unauthenticated, accepted for the single-user deployment assumption;
  CDP calls, connects and load waits are bounded by timeouts so a wedged browser releases the chat
  lock instead of blocking forever.
