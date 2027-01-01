# EchoBook clients

The native [EchoBook](https://github.com/Sepiidae/echobook) apps, written in Rust with a
Material Design 3 UI drawn with [egui](https://github.com/emilk/egui) (MIT/Apache-2.0).

| Path | What |
|---|---|
| `crates/echobook-core` | Shared core: API types, server compatibility, feature gates (entitlements). Later: API client, offline cache, progress sync |
| `crates/echobook-ui` | The egui UI and Material 3 theme shared by desktop and mobile |
| `apps/desktop` | Windows, macOS and Linux app |
| `apps/mobile` | Android and iOS app |
| `tools/echobook-license` | Maintainer tool that issues supporter licence keys |

The apps are **read-only**: browse, read, listen, and download books or whole series for offline
use. They sync reading and listening progress to the server. Uploads and metadata editing happen in
[echobook-web](https://github.com/Sepiidae/echobook-web).

> **Status:** scaffolding (milestone M0). The plan is in
> [echobook/docs/ARCHITECTURE.md](https://github.com/Sepiidae/echobook/blob/main/docs/ARCHITECTURE.md).

## Build

```sh
cargo run -p echobook-desktop
cargo test --workspace

# macOS app: builds target/macos/EchoBook.app (then drag it to /Applications)
cargo build --release -p echobook-desktop
packaging/macos/bundle.sh target/release/echobook 0.1.0 target/macos

# Android library (needs the Android NDK)
cargo install cargo-ndk
cargo ndk -t arm64-v8a -P 26 rustc -p echobook-mobile --lib --crate-type cdylib
```

## Supporting the project

Everything here is MIT licensed. Reading, listening, streaming, progress sync, single-book offline
downloads and read-along are free. A few nice-to-have features (whole-series downloads, unlimited
devices, DLNA casting, themes, stats and others: `cargo run -p echobook-license -- features`) are
unlocked for [GitHub Sponsors](https://github.com/sponsors/Sepiidae) with a licence key.

A key is an Ed25519 signature over the sponsor's email, a 128-bit feature mask and an expiry date,
so it only works for the account with that email. The format is in
`crates/echobook-core/src/license.rs`, and the guards are in `crates/echobook-core/src/features.rs`.

```sh
# maintainer, once: create the signing key (keep it out of the repo, back it up)
cargo run -p echobook-license -- keygen --out ~/.config/echobook/license-signing.key
# (already done: the public key is in crates/echobook-core/src/license.rs; keys for sponsors
# are issued by the maintainer's private echobook-licensing repository)

# per sponsor
cargo run -p echobook-license -- issue --key ~/.config/echobook/license-signing.key \
    --email sponsor@example.com --all --days 400
```

## Release announcements

Each release is announced on [sepiidae.com](https://www.sepiidae.com) (Software category) by the
release workflow, using `packaging/wordpress/announce.py` (the same file in echobook-server,
echobook-web and echobook-clients). It needs the Actions variables `WP_URL` and `WP_USER` and the
secret `WP_APP_PASSWORD` (an application password for that WordPress user). If they're missing or
the site is down, the release still succeeds with a warning. Preview a post with `--dry-run`.

## License

MIT. See [LICENSE](LICENSE).
