# AGENTS.md

## Scope

The project is being rewritten in Rust. Unless a request says otherwise, it is about the
Rust rewrite (`rust-rewrite/`), not the legacy TypeScript implementation.

## Access levels

Every panel endpoint and screen has an access level. The level is stored in `app_user.role` and
enforced in `rust-rewrite/crates/icarus/src/access.rs`:

- `guest` — no access: the panel shows the refusal screen, and chat and admin endpoints answer
  403. Only reading the profile (and `/api/health`) stays open, so the panel can read the level
  and render the screen.
- `user` — their own chats; may read the lists of people and groups.
- `admin` — everything, including groups, membership and other people's levels.

Before adding a feature, decide which level may use it and enforce it on the server with
`access::member` / `access::admin` (or an explicit `Access` comparison). If the answer is not
obvious, ask the user: "who should have which access level for this feature?" Hiding a control in
the panel is not a permission.

- `PATCH /api/users/{id}` is the only way to change a level, and it is administrator-only.
- Impersonation (`POST /api/impersonation/{id}`) is administrator-only. The middleware honors the
  cookie only when the real person is an administrator and makes every handler see the target, so
  the target's level applies; stopping needs no identity so a guest can leave the view.
- The development config pins the local profile: `panel.devUser` requires `panel.devRole`
  (`guest`, `user` or `admin`), and the service re-applies it on every request.
- The OpenAI-compatible `/v1` entry does not enforce panel levels yet: it has its own identity
  header and an `anonymous` fallback. Classify it together with its authentication before
  relying on it.

## Language

The project language is English: code, identifiers, comments, doc comments, test names,
documentation, and commit messages are written in English, even when the conversation with
the user is in Russian or another language.

Russian is allowed only in localization content and product text: locale files, the RU half
of the bilingual UI dictionary (`packages/service/src/control/strings.ts`), and the persona
with its embedded prompts (`icarus.md`).

Do not add Russian comments, identifiers, or test names anywhere else. If you edit a file
that still has Russian comments, translate the ones in the lines you touch; do not start a
repo-wide translation as part of an unrelated change.
