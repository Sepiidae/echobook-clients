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

## Git, CI and releases

- `main` is protected. Work on a branch and open a PR with `Fixes #<n>`. Merge when the
  **CI passed** check is green.
- Releases: bump `version` in the root `Cargo.toml`, then push `v<version>`. **Ask the user first.**
  A tag publishes installers and, once Velopack is wired up, the update feed that installed apps
  download from.
