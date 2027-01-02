# Instructions for AI agents (Claude Code, Codex, Copilot, Cursor and others)

This is **EchoBook clients**: the Rust desktop app (Windows, macOS, Linux) and mobile app (Android,
iOS), with an egui/eframe UI in a **Material 3** style. Repository: <https://github.com/Sepiidae/echobook-clients>.
Use the `gh` CLI. Read the plan first:
<https://github.com/Sepiidae/echobook/blob/main/docs/ARCHITECTURE.md>.
`CLAUDE.md` points here: this file is the single source of agent instructions.

## Track every change with a GitHub issue

1. Before you start, find or create the issue:
   `gh issue list -R Sepiidae/echobook-clients --state open --search "<keywords>"`, else
   `gh issue create -R Sepiidae/echobook-clients --title "<what will change>" --label <bug|enhancement|documentation> --body "<what, why, acceptance criteria>"`.
   If the change needs server support, open the matching issue in `Sepiidae/echobook-server`
   and link the two.
2. Comment on the issue with decisions, trade-offs and test results as you go.
3. Put `Fixes #<n>` (or `Refs #<n>`) in every commit and pull request.
4. When you stop, the issue says what shipped or what is left.

Never put secrets, tokens, personal data or anyone's library contents in issues, commits or logs.

## Commands

- Before every commit, all of these must pass:
  `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace`.
- Run the desktop app: `cargo run -p echobook-desktop`.
- Android: `cargo ndk -t arm64-v8a -P 26 rustc -p echobook-mobile --lib --crate-type cdylib`
  (set `ANDROID_HOME` and `ANDROID_NDK_HOME`). The library is an eframe NativeActivity with
  `android_main`; keep `crate-type = ["lib"]` in `Cargo.toml` so desktop tests still link.
  The APK: `packaging/android/build-apk.sh --debug` (no Gradle; the README's "Android app" section
  explains the Java shim in `packaging/android/java`). Keep Android logic that isn't JNI in the
  shared crates or `apps/mobile/src/ime.rs`, where it can be tested without a device.

## Rules

- **Read-only clients.** The only writes to the server are progress, bookmarks and device
  registration. No uploads, metadata edits or admin actions: those belong in `echobook-web`.
- **Logic lives in `crates/echobook-core`**, shared by desktop and mobile. The screens live in
  `crates/echobook-ui`; the apps are thin eframe shells. Core code must not depend on egui.
- **Feature gates live only in `echobook-core::features`.** Call `Entitlements::guard(Feature::X)`
  before a supporter feature starts and show the `Locked` message. Never scatter tier checks
  anywhere else. Only nice-to-have, top-level features may be gated. Reading, listening, streaming,
  progress sync, bookmarks, speed, basic sleep timer, single-book offline and read-along are always
  free. Don't gate anything new without the maintainer's explicit approval. Guards must never
  interrupt reading or playback in progress.
- **Licence bits are permanent.** Each `Feature` has a fixed bit in the 128-bit mask that issued keys
  rely on: never renumber or reuse one, and don't edit the `bits_are_permanent` test except to add
  a line.
- **Never commit or ask for the licence signing key.** Only `license::PUBLIC_KEY` belongs in the
  repository. The `issuer` cargo feature is for `tools/echobook-license` only. The apps must not
  enable it.
- **Check compatibility before syncing.** Call `ServerMeta::compatibility` after connecting. If the
  client is too old, stop writing progress and ask the user to update.
- **Offline first.** Anything the user downloaded must keep working without a network. Progress made
  offline is queued and sent later. Never drop it.
- **Material style:** colours, spacing and type come from `echobook_ui::theme` (Material 3, light
  and dark). Don't hard-code colours in screens; keep the contrast test passing, keep text readable
  at 200% scale, and give every icon-only control an accessible label (AccessKit is enabled).
- **No paid or copyleft UI toolkits.** The maintainer chose egui over Slint for its licence (ADR 0006
  in the echobook repository).
- Tokens go in the OS keychain through `echobook_core::store` (keyring-rs). Its only fallback is the encrypted file there. Never plain files, logs or `Debug` output (wrap them in `Secret`).
- Only use dependencies under permissive licences (MIT, Apache-2.0, BSD, ISC, Zlib). `cargo deny check`
  enforces this.

## Documentation is part of the change

A feature, setting or behaviour change is not done until people can learn how to use it. Every PR
that changes what users, admins or app users see or do must include, in the same PR (or a linked PR
merged before release):

- **User documentation**: how to do the task, in plain language, in the user guide
  ([Sepiidae/echobook `docs/guide/`](https://github.com/Sepiidae/echobook/tree/main/docs/guide)).
  Write for readers, not developers: steps, what they will see, what to do when it goes wrong.
- **Admin documentation**: how to enable, configure, secure, back up and troubleshoot it
  (settings, environment variables, permissions, defaults, limits), in the admin pages of the guide.
- **App documentation**: help where the feature is used: clear labels, a short description or
  help text on the screen, helpful empty states and error messages, and a link to the guide page.
- **Accessibility notes** when the feature affects reading, listening, contrast, text size or
  keyboard/screen-reader use (`docs/guide/accessibility.md`).

Keep "Available now" and "Coming soon" in the README and guide accurate: move items when they
merge and release. A PR without the documentation it needs gets the `docs` follow-up done before
the next release; list any gap under **Known issues** in the release notes. Reviewers (people and
bots) check this like they check tests.

For the desktop and Android apps, every new screen or setting gets on-screen help text (and an
accessible label), and `docs/guide/apps.md` in the umbrella repo is updated for each server type it affects.

## Git, CI and releases

- `main` is protected. Work on a branch and open a PR with `Fixes #<n>`. Merge when the
  **CI passed** check is green.
- Releases: follow **Releases** below. Ask the maintainer before pushing any tag.

## Releases

These rules bind everyone who makes a release: people, Claude and other bots.

**Labels.** Every PR carries exactly one release-notes label: `feature`, `bug`, `security`,
`dependencies`, `docs` or `chore`. The **PR label** workflow adds one from the branch name or
title (`fix/...`, `docs: ...`, `Version x.y.z`) or from the issue the PR fixes, and fails when it
can't decide: then add it (`gh pr edit <n> --add-label bug`). `.github/release.yml` maps the labels
to the notes' sections.

**What the notes contain.** Every release has detailed notes, in these sections and this order:
Compatibility, Features, Bug fixes, Security, Other changes, Known issues, Issues closed.

- Each merged PR is one plain-language line that says what changed for the user, with its PR and
  issue links: `- Approve or reject many uploads at once (#75; fixes #74)`. Nothing is left out:
  dependency bumps, docs and chore PRs are grouped under Other changes (as `Dependencies: ...`,
  `Docs: ...`, `Chore: ...`).
- The notes are built from the PRs merged between the previous tag and the new one, then edited
  for clarity: reword lines and move misfiled ones, but don't drop or invent any.
- **Issues closed** lists every issue closed by the release.
- **Compatibility** states the API version (`/api/v1`) and the minimum server version, from
  `.github/release-notes.json` (update it in the version PR).
- **Known issues** lists the open bugs users may meet.
- No @-mentions of anyone (the script puts any `@name` in backticks), and no secrets, hostnames or
  personal data.

**How to release.**

1. Draft the notes from `main`:
   `GH_REPO=Sepiidae/echobook-clients scripts/release-notes.py --tag v<version> --head main --output docs/releases/v<version>.md`
   (it only reads GitHub through `gh api`; `--previous <tag>` overrides the range).
2. Open the `Version <version>` PR (label `chore`, `Fixes #<release issue>`): bump `version` in the
   root `Cargo.toml`, update `.github/release-notes.json` if compatibility changed, and commit the
   edited `docs/releases/v<version>.md` (add the version PR's own line to Other changes).
3. Merge it, then check **as a separate step** that CI passed on `main` for the commit you will
   tag: `gh run list -R Sepiidae/echobook-clients -w ci.yml -b main -L 1 --json headSha,conclusion`.
   Don't tag a commit whose CI is still running or failed.
4. **Ask the maintainer before pushing the tag**, then push `v<version>`. A tag publishes installers
   and, once Velopack is wired up, the update feed that installed apps download from. The release
   workflow uses `docs/releases/v<version>.md` as the GitHub Release body (and the website post);
   without that file it publishes the raw draft from `scripts/release-notes.py`. Read the published
   release and fix it by hand if needed.
5. Once the versions have been tested together, record the platform release in the umbrella
   repository (`docs/releases/COMPATIBILITY.md` in
   [Sepiidae/echobook](https://github.com/Sepiidae/echobook); its AGENTS.md explains how).
