# EchoBook clients

EchoBook exists to give people a great reading experience, a great listening experience, and the
two together, whatever their eyes, ears or devices. These are the native apps for that: a reader,
an audiobook player and read-along, for Windows, macOS, Linux and Android, that keep working
offline. You don't need the EchoBook server to use them: they also connect to Audiobookshelf,
Kavita, Komga, Calibre, Jellyfin and any OPDS catalog, and they open EPUB, comic and audiobook
files from your device. Why we build them: [the EchoBook
Manifesto](https://github.com/Sepiidae/echobook/blob/main/MANIFESTO.md). User guides are in
[echobook/docs/guide](https://github.com/Sepiidae/echobook/tree/main/docs/guide).

The apps are written in Rust with a Material Design 3 UI drawn with
[egui](https://github.com/emilk/egui) (MIT/Apache-2.0). They are **read-only**: uploads and
metadata editing happen in [echobook-web](https://github.com/Sepiidae/echobook-web).

## Features

**Available now**

- **Reader** for EPUB books and CBZ comics: light, dark and sepia pages, text size from 0.6x to
  3x, a table of contents, and keyboard shortcuts. Comics fit the page or the width, show two
  pages side by side, and read right to left for manga.
- **Audiobook player** for MP3, M4B/M4A, FLAC, Ogg Vorbis and Opus: chapters, 30-second skips,
  speed from 0.5x to 3x with the pitch kept, a sleep timer, and keyboard shortcuts. On Android it
  keeps playing in the background, with lock-screen controls, and pauses for calls and unplugged
  headphones.
- **Read-along:** the sentence being spoken is highlighted and the pages follow the narration,
  from a book's own EPUB 3 Media Overlays or an EchoBook `alignment.json`. Tap a sentence to jump
  the audio there.
- **Library servers:** Audiobookshelf (browse, search, read, listen, progress both ways,
  bookmarks), Kavita and Komga (browse, search, read, reading progress), Jellyfin (books and
  audiobooks, listening progress), the Calibre content server (browse, search, read), and any
  OPDS 1.2 or 2.0 catalog, which also covers calibre-web. "Detect automatically" works out the
  server type from its address.
- **EchoBook server:** sign in (with two-factor codes), then browse your libraries as cover
  shelves and grids (books, authors, series, search), with a Home page of "Continue listening",
  "Continue reading" and "Recently added", a book page with chapters and bookmarks, and Read and
  Listen. Your devices can be listed and signed out. Progress and bookmarks sync with the server
  once it supports them ([echobook-server#76](https://github.com/Sepiidae/echobook-server/pull/76));
  until then progress is kept on the device.
- **Offline first:** download a book from its page to read or listen without a network, and find
  it under Downloads. Books opened from a server are cached too, and progress made offline is
  queued and sent later.
- **Your own files:** open EPUB, CBZ and audio files from your device; they stay under Recent.
- **Windows installer:** each release has an `.msi` (per-user, no administrator needed; see
  [Install on Windows](#install-on-windows)) next to the portable `.zip`.
- **Accessible by design:** readable contrast checked by tests (reader text meets WCAG AAA),
  dark (the default), light or system appearance, labels for screen readers through AccessKit on desktop, and
  keyboard control of the reader and player.

**Planned** (see the [plan](https://github.com/Sepiidae/echobook/blob/main/docs/ARCHITECTURE.md))

- PDF reading, installers (dmg, deb, rpm) and automatic updates, and iOS.
- Screen-reader support on Android, and reader typography (fonts, margins, spacing).

## Code layout

| Path | What |
|---|---|
| `crates/echobook-core` | Shared core: API client, sign-in and token storage, server compatibility, feature gates (entitlements). Later: offline cache, progress sync |
| `crates/echobook-reader` | Reading engine: safe zip access, EPUB (spine, contents, chapters as blocks), CBZ comics, text locators. No UI |
| `crates/echobook-player` | Listening engine: symphonia decoding (MP3, M4B/M4A, FLAC, Ogg Vorbis/Opus), chapters, speed with pitch kept, sleep timer, cpal output. No UI |
| `crates/echobook-ui` | The egui UI and Material 3 theme shared by desktop and mobile |
| `apps/desktop` | Windows, macOS and Linux app |
| `apps/mobile` | Android and iOS app |
| `tools/echobook-license` | Maintainer tool that issues supporter licence keys |

## Install on Windows

Download `echobook-desktop-<version>-windows-x86_64.msi` from the
[latest release](https://github.com/Sepiidae/echobook-clients/releases/latest) and open it.

1. Windows may show a blue **"Windows protected your PC"** (SmartScreen) box, because the installer
   isn't code-signed yet. Choose **More info**, then **Run anyway**. You can compare the file's
   SHA-256 with `SHA256SUMS` on the release page first.
2. The installer has no questions. It installs for your user only (no administrator password) into
   `%LOCALAPPDATA%\Programs\EchoBook` and adds **EchoBook** to the Start menu.
3. To update, run the newer `.msi`: it replaces the old version and keeps your accounts and
   downloads. To remove EchoBook, use **Settings → Apps → Installed apps → EchoBook → Uninstall**.
   Your data in `%APPDATA%\EchoBook` is kept.

Prefer no installer? The `.zip` is portable: unpack it anywhere and run `echobook.exe`.

Admins: the MSI is per-user (`Scope="perUser"`), so it can be deployed silently in the user's
context with `msiexec /i echobook-desktop-<version>-windows-x86_64.msi /qn`, and removed with
`msiexec /x <same file> /qn`. Add `/l*v install.log` for a log. Machine-wide installs aren't
offered yet. The upgrade code is fixed in `packaging/windows/EchoBook.wxs`; don't change it.

### Building the MSI

Needs [WiX Toolset 7](https://wixtoolset.org) (`dotnet tool install --global wix --version "7.*"`,
then `wix eula accept wix7`; WiX 7 is under the OSMF EULA, accepted by the maintainer), PowerShell
and Python 3:

```powershell
cargo build --release -p echobook-desktop
packaging/windows/build-msi.ps1 -Exe target/release/echobook.exe -OutDir dist
packaging/windows/smoke-test-msi.ps1 -Msi dist/echobook-desktop-v0.1.0-windows-x86_64.msi   # installs for you!
```

The version comes from `Cargo.toml`, the icon is drawn by `packaging/windows/make_ico.py`. CI
builds and tests the MSI on pull requests that touch packaging (`.github/workflows/msi.yml`) and
the release workflow attaches it. WiX runs as a separate tool and nothing from it is linked into
the app.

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
| Android | SharedPreferences encrypted with a key in the Android Keystore (checked on a phone: sign-ins survive an app restart and an update) |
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

# Android library only (needs the Android NDK)
cargo install cargo-ndk
cargo ndk -t arm64-v8a -P 26 rustc -p echobook-mobile --lib --crate-type cdylib
```

### Android app

`packaging/android/build-apk.sh` builds the APK without Gradle. It needs `ANDROID_HOME` (an SDK
with build-tools and a platform), `ANDROID_NDK_HOME`, `cargo-ndk` and a JDK.

```sh
packaging/android/build-apk.sh --debug          # dist/echobook-android-arm64-debug.apk
adb install -r dist/echobook-android-arm64-debug.apk
adb logcat -s EchoBook                          # the app's log (Rust log records and stderr)
```

Without `ANDROID_KEYSTORE`/`ANDROID_KEYSTORE_PASSWORD` it is signed with the debug key. `--debug`
builds are debuggable (`adb shell run-as com.sepiidae.echobook`) and keep the screen on while the
app is in front.

The app is a NativeActivity: the UI and all logic are Rust (`apps/mobile`). A small Java shim in
`packaging/android/java` covers what NativeActivity can't do. The script compiles it with `javac`
against the platform's `android.jar`, converts it with `d8`, and puts `classes.dex` beside the
library. Rust reaches it through JNI (`apps/mobile/src/android.rs`):

| Java | Does |
|---|---|
| `EchoBookActivity` | System bar, cutout and keyboard insets; the system file picker (Storage Access Framework); Back on the top screen; ends the process when Android destroys the activity (eframe can't start twice in one process) |
| `TextInput` | An invisible text editor that the on-screen keyboard types into. NativeActivity's own view isn't one, so Android would close the keyboard and drop what is typed. Rust turns what it queues into egui IME events (`apps/mobile/src/ime.rs`) |
| `PlaybackService` | Background listening: a media-playback foreground service with a media notification and lock-screen controls, audio focus (pause for a call, lower the volume under a navigation prompt) and a pause when headphones are unplugged. The player stays in Rust; `echobook_player::remote` applies the commands |

Files opened from the picker are copied into the app's storage (`files/books`), so they reopen
from recent items after the picker's permission lapses. Picking the same file again reuses the
copy.

To try the reader and player on a phone, `packaging/android/make-test-media.py DIR` (macOS: it uses
`say` and ffmpeg) makes an EPUB with narration (read-along), a CBZ and an M4B with chapters, all
original content. Push them with `adb push DIR/. /sdcard/Download/echobook-test/`. To sign in to a
server on your computer, run it on a port (`echobook serve --port 18080`), then
`adb reverse tcp:18080 tcp:18080`, and use `http://127.0.0.1:18080` in the app.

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
