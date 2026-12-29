# Hushbox

Hushbox is an ultra-lightweight desktop webmail client built with Rust and Tauri v2. It splits the app into two processes: a small resident daemon written in pure Rust (~10 MB idle) and windows that run only when needed. A light native list of your unread mail can stay open all day; Gmail itself opens for a mail, a reply or the full view, and leaves memory when you close it.

Hushbox currently supports Gmail and Google Workspace. Service-specific endpoints, hosts, and feed parsing are isolated so additional webmail providers can be added later.

## Features

- Multi-account support the Google way: one shared WebView profile holds a Google multi-login session. Add an account in Gmail's own account menu ("Add another account"); sign out in Gmail to remove it.
- Light inbox window: accounts, a searchable list of their unread mails and a preview of the selected one, drawn with native controls instead of a WebView. A smaller window shows two panes or only the list. Closing it minimizes it, so it stays in the dock or taskbar and comes back at once. 「Gmail에서 열기」 opens the mail in Gmail, 「답장」 a draft to its sender. Keys: `J`/`K` move, `Enter` or `O` opens, `R` replies, `/` searches, `1`-`9` pick an account and `0` all of them, `Esc` clears the search or minimizes. `from:` and `account:` narrow a search. A notification of one new mail opens that mail. Notifications can be turned off for a sender or a domain, accounts can have short names, and the windows and the split reopen as you left them.
- System tray that shows the inbox window, lists every signed-in account with its unread count, switches the open window to that account (`/mail/u/N/`), checks mail now, opens the settings, and quits.
- Background notifications via lightweight Atom feed polling while the viewer is not running.
- Safe external links: only Google/Gmail pages, and your company's sign-in pages while you sign in, stay in the app; other links are validated and opened in the system browser.
- Mail links: as the default mail app, Hushbox opens a `mailto:` link as a Gmail draft in a window of its own, without disturbing the main window.
- Update notice with one-click install: signed releases from GitHub, both programs replaced together, automatic return to the previous version if the new one does not start.
- Settings window: the running version, a check for updates, the daily check, notifications, start at login and the grace period. Changes are saved at once and need no restart.
- Minimal idle footprint: closing Gmail stops its viewer and all WebKit/WebView helper processes. The daemon and the inbox window together use about 50 MB on Linux.

## Architecture

```text
crates/hushbox-core     Shared types and logic with no GUI dependencies:
                        IPC framing, Atom parser, new-mail tracking, config,
                        paths, cookie types, navigation and sign-in rules.
crates/hushbox-daemon   Resident pure-Rust daemon: system tray, notifications,
                        Atom polling, account/settings state, IPC server, viewer
                        lifecycle, and an in-memory cookie jar. It never links
                        GTK, WebKit, Tauri, or other GUI toolkits.
crates/hushbox-update   Updater logic with no GUI dependencies: release check,
                        signature and checksum verification, file swap,
                        rollback and recovery.
src-tauri               hushbox-viewer (Tauri v2): the WebView child process.
                        It handles login, cookies, navigation/download rules,
                        and hidden `fetch` mode fallback, and exits when the
                        window is closed or the daemon goes away. `settings`
                        mode is a separate process with the settings window,
                        `inbox` mode one with the inbox window (GTK or Win32,
                        no WebView).
```

The daemon spawns the viewer on demand and communicates over a Unix domain socket on Linux or a Windows named pipe on Windows. Only one Gmail viewer exists at a time; switching accounts navigates that viewer to the other account's `/mail/u/N/`. The daemon finds the signed-in accounts by reading `/mail/u/0/feed/atom`, `/mail/u/1/feed/atom`, ... until Gmail repeats an account or asks for sign-in, and drops an account that no longer appears. After the Gmail window is closed, the daemon waits for a grace period (10 seconds by default), then shuts the viewer down and reclaims its memory. Opening Gmail again before then keeps the viewer running. A minimized Gmail window stays as it is. 「Gmail 닫기」 in the inbox window closes Gmail without going to its window; an open draft stays and comes to the front.

The inbox window shows what the regular check of the Atom feeds brings, up to 20 unread mails for each account. A mail you have read leaves the list with the next check. The list is kept in memory only and is dropped when you sign out. Hushbox started at login stays in the tray until you open it; `hushbox-daemon --gmail` opens Gmail directly.

The settings window is a second viewer process with its own WebView profile (`profiles/settings`) that shows only the page in `dist/`. It is independent of the Gmail viewer: opening it does not start Gmail, and it neither keeps a hidden Gmail viewer alive nor ends with it. Closing it ends its process at once.

## Security model and known limitations

- All accounts share one WebView profile directory (`profiles/main`). On Linux the directory is `0700`; on Windows it inherits the default per-user ACL of `%APPDATA%`.
- Trade-off of the shared session: accounts are no longer isolated from each other. One cookie store (and one in-memory jar in the daemon) holds the sessions of every signed-in account, so a leak of that profile or jar exposes all of them, as with multi-login in an ordinary browser. In return, adding and switching accounts uses Google's standard flow. If accounts must be isolated, use separate OS user accounts.
- On Linux, the daemon IPC socket is `0600` inside a `0700` runtime directory, and peers are verified with `SO_PEERCRED` to match the current user.
- On Windows, the named pipe is named after the user SID, uses a current-user-only DACL, is created as the first instance, and rejects remote clients. Clients check that the process serving the pipe runs as the same user before sending anything.
- The daemon authenticates the viewer with a random 32-byte token passed over stdin, not through argv or environment variables.
- The daemon keeps cookies in memory only, wraps secret values to avoid accidental debug output, and does not log cookies, tokens, or feed contents.
- Remote pages cannot invoke Tauri commands or change settings. The Gmail process registers no commands, its capability has no permissions, and no capability has `remote.urls`. The settings commands are granted only to the bundled page in the settings window, which cannot navigate anywhere else. The daemon accepts settings messages only from the process it started for that window, with that process's own token, and checks every value itself.
- Release builds reject mock endpoint overrides; debug builds allow only loopback HTTP(S) mock endpoints. The daemon's `--mock` and `--mock-nocookies` flags are diagnostics used by CI: they start a loopback mock feed with fake accounts and never touch real cookies.
- Only HTTPS pages on an explicit list of Google hosts stay in the app, with one exception: company sign-in (SAML or OIDC single sign-on) for Google Workspace. It opens only when a sign-in that the app itself started is sent on by Google with a sign-in request. HTTPS pages on any host then stay in the app, and the window title shows the host, until Gmail opens or 15 minutes pass. Links in a mail, popups and plain HTTP never use it. Details are in [docs/SECURITY.md](docs/SECURITY.md) (Korean). External URLs are validated before being handed to the OS browser; unsupported schemes and control characters are rejected.
- Only the daemon opens extra windows, for the draft of a mail link. A mail link can fill in recipients, subject and text, but it cannot attach files or send anything. Pages cannot open extra app windows: a popup to an allowed Google page loads in the main window, and any other popup follows the same rules as a link click.
- Downloads are saved to the Downloads folder without a prompt. File names are cleaned (no path separators, colons, reserved device names, or control characters), and an existing file is never overwritten: `name (1).ext` is used instead.
- Sign-in happens inside the app's WebView, and the daemon reuses that session's cookies to read the Gmail Atom feed. Google may treat sign-in from an embedded WebView differently from a regular browser, for example with extra security prompts.
- Known limitation: the WebView (WebKitGTK on Linux, WebView2 on Windows) stores session cookies inside the profile directory. Protection is limited to that per-user directory, which is the same level as an ordinary OS browser. It does not protect against a malicious process running as the same user. Keyring-backed cookie storage is not currently included.

## Reporting a vulnerability

Please report security problems privately through [GitHub's private vulnerability reporting](https://github.com/minchopa/hushbox/security/advisories/new), not in a public issue. Leave out cookies, tokens and mail contents.

## Installing a release

Download a file from the [releases page](https://github.com/minchopa/hushbox/releases):

| System | File | Installs to | Updates itself |
|---|---|---|---|
| Windows 10/11 | `hushbox-<version>-setup.exe` | `%LOCALAPPDATA%\Programs\Hushbox`, no administrator rights | yes |
| Linux, any distribution | `hushbox-<version>-x86_64-unknown-linux-gnu.tar.gz`: unpack it and run `./install.sh` as your own user | `~/.local/bin` | yes |
| Debian 12+, Ubuntu 22.04+ | `hushbox-<version>-amd64.deb`: `sudo apt install ./hushbox-<version>-amd64.deb` | `/usr/bin` | no, it shows the release page |

- The Windows files have no code-signing certificate, so Windows SmartScreen may warn about an unknown publisher.
- Linux needs WebKitGTK 4.1 and, on GNOME, the AppIndicator extension for the tray icon. The package installs WebKitGTK itself.
- To remove Hushbox: the Windows settings, `./install.sh --uninstall`, or `sudo apt remove hushbox`. On Windows the uninstaller asks whether to delete your sign-in and settings too (a silent uninstall keeps them). On Linux they stay; delete the folders under [Files and runtime paths](#files-and-runtime-paths) to remove them.
- To end a running Hushbox from a script: `hushbox-daemon --quit`.

You can also unpack the archive and put `hushbox-daemon` and `hushbox-viewer` into any folder that belongs to you. The two programs must stay in the same folder. In a folder you can write to, Hushbox can update itself; elsewhere (for example `/usr/bin`) it only shows the release page.

A version marked "Pre-release" on the releases page is a beta. Hushbox never offers betas as updates, so you have to download them yourself.

## Opening mail links

Hushbox never makes itself the default mail app. Choose it in the settings of your system (Windows: Settings > Apps > Default apps > Hushbox), or on Linux run:

```bash
xdg-settings set default-url-scheme-handler mailto hushbox.desktop
```

A mail link then opens a draft in the first signed-in account. Hushbox passes on recipients, subject, text and the message being answered; other fields, such as attachments, are dropped. Links over 8 KiB are refused with a notice.

## Updates

The daemon asks GitHub once a day whether there is a newer release (one request to `api.github.com`, without any account data; GitHub sees your IP address and the Hushbox version). When there is one, you get a notification and a tray item. Nothing is downloaded or installed until you click it. Installing restarts Hushbox, so while Gmail or a draft is open the verified download waits and is installed after you close it. Without a tray, run:

```bash
hushbox-daemon --update
```

This passes the request to the running daemon. If no update is known yet, it checks first; run it again to install what it found.

The settings window shows the same state and has a button to check now and to install. To turn the check off, use the switch there. Hushbox then never contacts GitHub, and the check button and `--update` are off as well.

On Windows, Hushbox uses the proxy set in Windows, also one from a setup script. A proxy that asks for a password is not supported. If a check or an update fails, the settings window says why; 「릴리스 페이지 열기」 there opens the page where you can download the new version and install it by hand. Your sign-in and settings stay.

A downloaded update is installed only if the signature of its checksum file matches the public key built into the program, both checksums match, and both files report the expected version. If the new version does not start within a minute, the previous version is put back and keeps running. Builds from source that have no public key, and `target/` folders, never replace themselves.

## Settings

Choose 「설정」 in the tray menu. Without a tray, run:

```bash
hushbox-daemon --settings
```

| Setting | Stored in | Default |
|---|---|---|
| Daily update check | `update_check` in `config.toml` | on |
| Notifications for new mail, sign-in and updates | `notifications` in `config.toml` | on |
| What a new-mail notification shows: `full` (sender, subject and the start of the text), `subject` (sender and subject) or `hidden` (only that mail arrived) | `notification_preview` in `config.toml` | `full` |
| Senders that make no notification: addresses (`name@example.com`) and whole domains (`@example.com`). Right-click a mail in the inbox window to add one; remove it in the settings window | `mute` in `config.toml`, stored as plain text | none |
| Short name of an account, shown in the list and in notification titles (up to 12 characters) | the `[labels]` table at the end of `config.toml`, such as `"me@example.com" = "Work"` | none |
| Grace period before the memory of a closed Gmail window is freed | `grace_secs` in `config.toml` | 10 seconds |
| Start at login | Windows: the `Hushbox` value under `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`. Linux: `~/.config/autostart/hushbox.desktop` | off |

- Every change is saved and applied at once. A value edited in `config.toml` by hand still needs a restart of the daemon. Saving from the window rewrites the file without its comments.
- The notifications switch does not cover the "download finished" notice and the notices that a window or a mail link could not be opened.
- 「알림 미리보기(테스트)」 shows one notification made from an invented mail, in the chosen style.
- `poll_secs` (how often mail is checked, 60 seconds by default) can only be set in the file.
- Accounts are not managed here: add and remove them in Gmail's own account menu.

## Building

### Linux (Debian/Ubuntu)

Install the Rust toolchain and system dependencies:

```bash
sudo apt-get update
sudo apt-get install -y --no-install-recommends \
  pkg-config libwebkit2gtk-4.1-dev libsoup-3.0-dev libgtk-3-dev \
  libssl-dev librsvg2-dev libayatana-appindicator3-dev
```

Build the workspace:

```bash
cargo build --release --workspace
```

This produces:

```text
target/release/hushbox-daemon
target/release/hushbox-viewer
```

### Windows

Install the stable Rust toolchain. Build with:

```powershell
cargo build --release --workspace
```

This produces `target\release\hushbox-daemon.exe` and `target\release\hushbox-viewer.exe`. Hushbox uses the WebView2 runtime included with Windows 10/11.

## Running

```bash
./target/release/hushbox-viewer
```

Running the viewer with no arguments asks an existing daemon to show the window; if no daemon is running, it starts `hushbox-daemon --show` from the same directory.

You can also start the daemon directly:

```bash
./target/release/hushbox-daemon --show
```

To open a draft, add a mail link: `hushbox-daemon 'mailto:someone@example.com?subject=Hello'`.

### Files and runtime paths

- Config: `~/.config/hushbox/config.toml` (`%APPDATA%\hushbox\config.toml` on Windows)
- Profile: `~/.local/share/hushbox/profiles/main/` (`%APPDATA%\hushbox\profiles\main\` on Windows). Upgrading from per-account profiles copies the first account's profile to `main` (that account stays signed in), moves every old profile to `profiles/old/`, and needs one sign-in through Gmail's "Add another account" for each other account.
- Window sizes and places: `window.toml` in `~/.local/share/hushbox/` (`%APPDATA%\hushbox\` on Windows); numbers only
- Settings window profile: `profiles/settings/` next to `profiles/main/`; it holds no account data
- Update state: `~/.local/share/hushbox/update.json` (`%APPDATA%\hushbox\update.json` on Windows), and `.hushbox-update/` next to the programs while an update is installed
- Windows daemon log: release builds have no console, so the daemon writes `daemon.log` in its data directory (`%APPDATA%\hushbox`)
- Linux socket: `$XDG_RUNTIME_DIR/hushbox/daemon.sock`
- Windows pipe: `\\.\pipe\hushbox-<user SID>`

Environment variables: `HUSHBOX_NO_NOTIFY=1` disables notifications in every build. Debug builds only: `HUSHBOX_VIEWER_PATH` and `HUSHBOX_DAEMON_PATH` override sibling binary lookup; `HUSHBOX_MOCK_FEED` names a folder with the mails for `--mock` (`0.xml`, `1.xml`); `HUSHBOX_ENTRY_URL` and `HUSHBOX_FEED_URL` point to loopback mock endpoints; `HUSHBOX_UPDATE_BASE_URL` (loopback only) and `HUSHBOX_UPDATE_PUBKEY` point the updater to a test server and a test key; `HUSHBOX_TEST_DIR` (an absolute path) moves the config, data, socket or pipe, and the start-at-login entry of a run away from the installed Hushbox.

## Testing

```bash
cargo test --workspace
```

The resident daemon must stay free of GUI dependencies:

```bash
cargo tree -p hushbox-daemon | grep -Ei '(^|[ /])(gtk|gdk|glib|webkit2gtk|tauri|tao|wry)(-| |$)'
ldd target/release/hushbox-daemon | grep -Ei 'gtk|webkit|gallium|LLVM'
```

Both commands should produce no output.

## Releasing

A release is built by `.github/workflows/release.yml` when a tag `vX.Y.Z` is pushed. The tag, the workspace version in `Cargo.toml` and `src-tauri/tauri.conf.json` must agree. Running the workflow by hand is a trial: it builds, packages and signs with a throwaway key, and publishes nothing.

The tag publishes a beta, a GitHub pre-release that installed versions are not offered. Once it has proved itself, turn the same files into the regular release, which installed versions then find:

```bash
gh release edit vX.Y.Z --prerelease=false --latest
```

A beta that needs a fix gets a new version number.

Before the first release, create the signing key once, on a trusted computer:

1. Create an Ed25519 key pair without a password. Minisign 2 needs `-E`, because its default key type is not supported here; minisign 0.12 and older have no `-E` and always create Ed25519 keys.

   ```bash
   minisign -G -E -W -p hushbox.pub -s hushbox.key
   ```

2. Store the whole content of `hushbox.key` as the repository secret `MINISIGN_SECRET_KEY` (`gh secret set MINISIGN_SECRET_KEY < hushbox.key`), keep an offline backup, and delete the file. Never commit it.
3. Put the second line of `hushbox.pub` (it starts with `RW`) into `PRODUCTION_PUBKEY` in `crates/hushbox-update/src/sig.rs` and commit that. Check it with `cargo run -p hushbox-update --example verify_release -- --check-key`.

Without the key or the secret the workflow stops before it builds anything. Installed versions accept only releases signed with the key they were built with, so a lost key means that users have to install the next version by hand.

## License

MIT. See [LICENSE](LICENSE). Third-party crates keep their own licenses: the list is in [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) and the full texts are in [THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md). Ship both files with any binary distribution.

Gmail and Google Workspace are trademarks of Google LLC. Hushbox is not affiliated with, endorsed by, or sponsored by Google LLC.
