# Hushbox

Hushbox is an ultra-lightweight desktop webmail client built with Rust and Tauri v2. It splits the app into two processes: a small resident daemon written in pure Rust (~10 MB idle) and a WebView viewer that exits completely, along with its helper processes, when you close or minimize the window.

Hushbox currently supports Gmail and Google Workspace. Service-specific endpoints, hosts, and feed parsing are isolated so additional webmail providers can be added later.

## Features

- Multi-account support the Google way: one shared WebView profile holds a Google multi-login session. Add an account in Gmail's own account menu ("Add another account"); sign out in Gmail to remove it.
- System tray that lists every signed-in account with its unread count, switches the open window to that account (`/mail/u/N/`), checks mail now, and quits.
- Background notifications via lightweight Atom feed polling while the viewer is not running.
- Safe external links: only Google/Gmail pages stay in the app; other links are validated and opened in the system browser.
- Minimal idle footprint: closing the window stops the viewer and all WebKit/WebView helper processes; only the small daemon remains.

## Architecture

```text
crates/hushbox-core     Shared types and logic with no GUI dependencies:
                        IPC framing, Atom parser, new-mail tracking, config,
                        paths, cookie types, navigation rules.
crates/hushbox-daemon   Resident pure-Rust daemon: system tray, notifications,
                        Atom polling, account/settings state, IPC server, viewer
                        lifecycle, and an in-memory cookie jar. It never links
                        GTK, WebKit, Tauri, or other GUI toolkits.
src-tauri               hushbox-viewer (Tauri v2): the WebView child process.
                        It handles login, cookies, navigation/download rules,
                        and hidden `fetch` mode fallback, and exits when the
                        window is closed or the daemon goes away.
```

The daemon spawns the viewer on demand and communicates over a Unix domain socket on Linux or a Windows named pipe on Windows. Only one viewer exists at a time; switching accounts navigates that viewer to the other account's `/mail/u/N/`. The daemon finds the signed-in accounts by reading `/mail/u/0/feed/atom`, `/mail/u/1/feed/atom`, ... until Gmail repeats an account or asks for sign-in, and drops an account that no longer appears. After the window is closed or minimized, the daemon waits for a grace period (180 seconds by default), then shuts the viewer down and reclaims its memory. Restoring a minimized window before then keeps the viewer running. On Wayland, most compositors do not report the minimized state, so only closing the window retires the viewer.

## Security model and known limitations

- All accounts share one WebView profile directory (`profiles/main`). On Linux the directory is `0700`; on Windows it inherits the default per-user ACL of `%APPDATA%`.
- Trade-off of the shared session: accounts are no longer isolated from each other. One cookie store (and one in-memory jar in the daemon) holds the sessions of every signed-in account, so a leak of that profile or jar exposes all of them, as with multi-login in an ordinary browser. In return, adding and switching accounts uses Google's standard flow. If accounts must be isolated, use separate OS user accounts.
- On Linux, the daemon IPC socket is `0600` inside a `0700` runtime directory, and peers are verified with `SO_PEERCRED` to match the current user.
- On Windows, the named pipe is named after the user SID, uses a current-user-only DACL, is created as the first instance, and rejects remote clients. Clients check that the process serving the pipe runs as the same user before sending anything.
- The daemon authenticates the viewer with a random 32-byte token passed over stdin, not through argv or environment variables.
- The daemon keeps cookies in memory only, wraps secret values to avoid accidental debug output, and does not log cookies, tokens, or feed contents.
- Remote pages cannot invoke Tauri commands: the viewer capability has no permissions and no `remote.urls`.
- Release builds reject mock endpoint overrides; debug builds allow only loopback HTTP(S) mock endpoints. The daemon's `--mock` and `--mock-nocookies` flags are diagnostics used by CI: they start a loopback mock feed with fake accounts and never touch real cookies.
- Only HTTPS pages on an explicit list of Google hosts stay in the app. External URLs are validated before being handed to the OS browser; unsupported schemes and control characters are rejected.
- Pages cannot open extra app windows: a popup to an allowed Google page loads in the main window, and any other popup follows the same rules as a link click.
- Downloads are saved to the Downloads folder without a prompt. File names are cleaned (no path separators, colons, reserved device names, or control characters), and an existing file is never overwritten: `name (1).ext` is used instead.
- Sign-in happens inside the app's WebView, and the daemon reuses that session's cookies to read the Gmail Atom feed. Google may treat sign-in from an embedded WebView differently from a regular browser, for example with extra security prompts.
- Known limitation: the WebView (WebKitGTK on Linux, WebView2 on Windows) stores session cookies inside the profile directory. Protection is limited to that per-user directory, which is the same level as an ordinary OS browser. It does not protect against a malicious process running as the same user. Keyring-backed cookie storage is not currently included.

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

Linux desktop launcher: install `packaging/linux/hushbox.desktop` into your application menu and make sure `hushbox-daemon` is on `PATH`.

### Files and runtime paths

- Config: `~/.config/hushbox/config.toml` (`%APPDATA%\hushbox\config.toml` on Windows)
- Profile: `~/.local/share/hushbox/profiles/main/` (`%APPDATA%\hushbox\profiles\main\` on Windows). Upgrading from per-account profiles copies the first account's profile to `main` (that account stays signed in), moves every old profile to `profiles/old/`, and needs one sign-in through Gmail's "Add another account" for each other account.
- Windows daemon log: release builds have no console, so the daemon writes `daemon.log` in its data directory (`%APPDATA%\hushbox`)
- Linux socket: `$XDG_RUNTIME_DIR/hushbox/daemon.sock`
- Windows pipe: `\\.\pipe\hushbox-<user SID>`

Environment variables: `HUSHBOX_NO_NOTIFY=1` disables notifications in every build. Debug builds only: `HUSHBOX_VIEWER_PATH` and `HUSHBOX_DAEMON_PATH` override sibling binary lookup; `HUSHBOX_ENTRY_URL` and `HUSHBOX_FEED_URL` point to loopback mock endpoints.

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

## License

MIT. See [LICENSE](LICENSE). Third-party crates keep their own licenses: the list is in [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) and the full texts are in [THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md). Ship both files with any binary distribution.

Gmail and Google Workspace are trademarks of Google LLC. Hushbox is not affiliated with, endorsed by, or sponsored by Google LLC.
