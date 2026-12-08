# AGENTS.md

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
