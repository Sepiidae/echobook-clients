# Instructions for AI agents (Claude Code, Codex, Copilot, Cursor and others)

This is **EchoBook clients**: the Rust desktop app (Windows, macOS, Linux) and mobile app (Android,
iOS), with a Slint UI in the **Material** style. Repository: <https://github.com/Sepiidae/echobook-clients>.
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
- Android: `cargo ndk -t arm64-v8a -P 26 build -p echobook-mobile --lib`. Set `ANDROID_HOME`,
  `ANDROID_NDK_HOME`, and `ANDROID_JAR` if the Slint build script can't find `android.jar`.

## Rules

- **Read-only clients.** The only writes to the server are progress, bookmarks and device
  registration. No uploads, metadata edits or admin actions: those belong in `echobook-web`.
- **Logic lives in `crates/echobook-core`**, shared by desktop and mobile. The apps are thin UI
  shells. Core code must not depend on Slint.
- **Feature gates live only in `echobook-core::features`.** Check `Entitlements::allows(...)`;
  never scatter tier checks or hard-code "paid" logic anywhere else. Free features stay free: don't
  move a feature behind a gate without the maintainer's explicit approval. Gates must never
  interrupt playback or reading in progress.
- **Check compatibility before syncing.** Call `ServerMeta::compatibility` after connecting. If the
  client is too old, stop writing progress and ask the user to update.
- **Offline first.** Anything the user downloaded must keep working without a network. Progress made
  offline is queued and sent later. Never drop it.
- **Material style:** the Slint `material` style is set in each `build.rs`. Use std-widgets, keep
  text readable at 200% scale, and label every icon-only control for screen readers.
- Tokens go in the OS keychain (`keyring`), never in plain files.
- Only use dependencies under permissive licences (MIT, Apache-2.0, BSD, ISC, Zlib). `cargo deny check`
  enforces this.

## Git, CI and releases

- `main` is protected. Work on a branch and open a PR with `Fixes #<n>`. Merge when the
  **CI passed** check is green.
- Releases: bump `version` in the root `Cargo.toml`, then push `v<version>`. **Ask the user first.**
  A tag publishes installers and, once Velopack is wired up, the update feed that installed apps
  download from.
