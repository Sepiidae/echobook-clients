# EchoBook clients

The native [EchoBook](https://github.com/Sepiidae/echobook) apps, written in Rust with a
[Slint](https://slint.dev) Material Design UI.

| Path | What |
|---|---|
| `crates/echobook-core` | Shared core: API types, server compatibility, feature gates (entitlements). Later: API client, offline cache, progress sync |
| `apps/desktop` | Windows, macOS and Linux app |
| `apps/mobile` | Android and iOS app |

The apps are **read-only**: browse, read, listen, and download books or whole series for offline
use. They sync reading and listening progress to the server. Uploads and metadata editing happen in
[echobook-web](https://github.com/Sepiidae/echobook-web).

> **Status:** scaffolding (milestone M0). The plan is in
> [echobook/docs/ARCHITECTURE.md](https://github.com/Sepiidae/echobook/blob/main/docs/ARCHITECTURE.md).

## Build

```sh
cargo run -p echobook-desktop
cargo test --workspace

# Android (needs the NDK, an SDK platform and a JDK)
cargo install cargo-ndk
cargo ndk -t arm64-v8a -P 26 build -p echobook-mobile --lib
```

## Supporting the project

Everything here is MIT licensed. A few client features (such as downloading a whole series
offline) are unlocked by supporting the project. See `crates/echobook-core/src/features.rs`.

## License

MIT. See [LICENSE](LICENSE).
