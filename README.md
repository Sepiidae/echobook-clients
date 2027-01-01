# EchoBook clients

The native [EchoBook](https://github.com/Sepiidae/echobook) apps, written in Rust with a
Material Design 3 UI drawn with [egui](https://github.com/emilk/egui) (MIT/Apache-2.0).

| Path | What |
|---|---|
| `crates/echobook-core` | Shared core: API client, sign-in and token storage, server compatibility, feature gates (entitlements). Later: offline cache, progress sync |
| `crates/echobook-reader` | Reading engine: safe zip access, EPUB (spine, contents, chapters as blocks), CBZ comics, text locators. No UI |
| `crates/echobook-player` | Listening engine: symphonia decoding (MP3, M4B/M4A, FLAC, Ogg Vorbis/Opus), chapters, speed with pitch kept, sleep timer, cpal output. No UI |
| `crates/echobook-ui` | The egui UI and Material 3 theme shared by desktop and mobile |
| `apps/desktop` | Windows, macOS and Linux app |
| `apps/mobile` | Android and iOS app |
| `tools/echobook-license` | Maintainer tool that issues supporter licence keys |

The apps are **read-only**: browse, read, listen, and download books or whole series for offline
use. They sync reading and listening progress to the server. Uploads and metadata editing happen in
[echobook-web](https://github.com/Sepiidae/echobook-web).

> **Status:** milestone M1: connect to an EchoBook server, sign in (with two-factor codes), list
> your libraries, see and sign out your devices. Audiobookshelf servers can be browsed, read and
> listened to (see below). The plan is in
> [echobook/docs/ARCHITECTURE.md](https://github.com/Sepiidae/echobook/blob/main/docs/ARCHITECTURE.md).

## Sign-in and tokens

The apps sign in with username, password and (if it's on) a code from an authenticator app or a
recovery code. The server returns a 15-minute access token, kept only in memory, and a refresh
token that **works once**: each refresh returns a new one. `echobook-core` serialises refreshes
(concurrent requests share one) and saves the new refresh token before using the new access token.

Refresh tokens are kept in the system's secure store through
[keyring-rs](https://github.com/open-source-cooperative/keyring-rs) (MIT OR Apache-2.0):

| Platform | Where |
|---|---|
| macOS | Keychain |
| Windows | Credential Manager |
| Linux | Secret Service (GNOME Keyring, KWallet) |
| Android | SharedPreferences encrypted with a key in the Android Keystore |
| No usable store (a Linux desktop without a keyring; iOS for now) | `secrets.json` in the app's data folder, encrypted with ChaCha20-Poly1305. The key is in `secrets.key` beside it, readable only by you, so this guards a copied file or a backup, not someone who can read your data folder |

The list of servers and accounts (no secrets) is `accounts.json` in the data folder:
`~/Library/Application Support/EchoBook` (macOS), `%APPDATA%\EchoBook` (Windows),
`~/.local/share/echobook` (Linux) or the app's private storage (Android). Tokens are never logged.

Tests run against a mock server. To try a real one (an account without two-factor sign-in):

```sh
ECHOBOOK_TEST_URL=https://echobook.example.com ECHOBOOK_TEST_USER=… ECHOBOOK_TEST_PASSWORD=… \
  cargo test -p echobook-core --test echobook_api -- --ignored
```

## Audiobookshelf

The apps can also connect to an [Audiobookshelf](https://www.audiobookshelf.org) server,
**version 2.26.0 or newer** (written against 3.0.1). Pick "Audiobookshelf" on the add-server
screen, or leave "Detect automatically" on. Sign in with your password (the refresh token goes in
the secure store, as above) or with an API key made in Audiobookshelf under Settings → API Keys.

You can browse libraries, books, authors, series and collections, search, read the ebook
(EPUB and CBZ; PDF downloads but doesn't open yet) and listen. Listening opens an Audiobookshelf
play session and reports your position every 15 seconds. The audio is downloaded to the offline
cache in listening order, and playback starts once the first track needed is in. Reading and
listening progress sync both ways: the latest update wins. Bookmarks can be read, added and
deleted. Podcast libraries are hidden for now. Nothing in the library itself is ever changed.

To test against a real server:

```sh
ECHOBOOK_ABS_URL=https://abs.example.com ECHOBOOK_ABS_USER=… ECHOBOOK_ABS_PASSWORD=… \
  cargo test -p echobook-core --test abs_api -- --ignored
```

(or `ECHOBOOK_ABS_API_KEY=…` instead of the user and password).

## Build

Linux needs `libxkbcommon-dev libgl1-mesa-dev libasound2-dev` (ALSA, for sound).

```sh
cargo run -p echobook-desktop
cargo test --workspace
# Real audio files (needs ffmpeg) and the sound card:
cargo test -p echobook-player --test formats --test device -- --ignored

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
