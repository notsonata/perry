# Building and running without GTK (macOS + Windows)

Perry (a fork of lan-mouse) works with no GTK at all: build with `--no-default-features`,
run `lan-mouse daemon`, and manage it with `config.toml` and `lan-mouse cli`.
Without the `gtk` feature, running bare `lan-mouse` also starts the daemon (`src/main.rs`).

## Prerequisites

| | macOS (Apple Silicon) | Windows (x86_64) |
|---|---|---|
| Rust | stable via rustup (verified with 1.98.1) | rustup, default host `x86_64-pc-windows-msvc` |
| C toolchain | Xcode Command Line Tools (`xcode-select --install`) | Visual Studio Build Tools, workload "Desktop development with C++" (linker and `cl.exe` for `ring`) |
| git | recommended | recommended |
| GTK / libadwaita / pkg-config | **not needed** | **not needed** (no gvsbuild, no GTK DLLs) |

`build.rs` runs `shadow-rs`, which embeds the git commit. Build from a git checkout so both
machines report a real commit. Peers exchange it in `Hello`, but only to inform: a mismatch does not block the connection.

## macOS: verified commands

Run from the repo root on macOS 27 (arm64), rustc 1.98.1, with GTK not installed, on 2026-12-07.

| Command | Result | Time |
|---|---|---|
| `cargo build --no-default-features` | PASS, 1 warning (`start_service` unused) | 1m 26s (cold) |
| `cargo build --release --no-default-features` | PASS → `target/release/lan-mouse` (3.9 MB) | 1m 54s |
| `cargo test --workspace --exclude lan-mouse-gtk --no-default-features` | PASS, **0 tests** run (the only macOS tests are in lan-mouse-gtk) | 12s |
| `cargo clippy --workspace --exclude lan-mouse-gtk --all-targets --no-default-features` | PASS, 1 warning | 10s |
| `cargo clippy --workspace --exclude lan-mouse-gtk --all-targets --no-default-features -- -D warnings` | **FAIL**: `function start_service is never used` (`src/main.rs:129`) | 28s |
| `cargo check --workspace --exclude lan-mouse-gtk` (default features) | **FAIL**: `gtk` is a default feature, so `graphene-sys`/`gdk4-sys` call pkg-config | – |
| `cargo fmt --check` | PASS | – |
| `target/release/lan-mouse --help`, `--version`, `cli help` | PASS | – |

Notes:
- Both flags are required: `--no-default-features` drops the `gtk` feature of the root crate,
  and `--exclude lan-mouse-gtk` keeps `--workspace` from compiling the GTK crate anyway.
  Upstream CI uses `--all-features`, which needs GTK.
- On macOS the Linux backend features are compiled out by `build.rs`, so `--no-default-features`
  loses nothing. The binary links only system frameworks (`otool -L`).
- Backends in this build: `mac-os` and `dummy`.

Install (optional): `cp target/release/lan-mouse ~/.local/bin/` (or anywhere on `PATH`).

## macOS app (Perry.app)

Daily use goes through `Perry.app`: the menu bar app `perry` (crate `perry-tray`) plus the daemon
`lan-mouse` (built GTK-free) in `Contents/MacOS/`. `perry` starts it as `lan-mouse daemon`.
Scripts live in `scripts/macos/`. Bundle identifier `io.github.notsonata.perry`, daemon identifier
`io.github.notsonata.perry.daemon`. `build-app.sh` makes the app
icon from `design/icons/platypus`.

**Why a signing identity.** macOS ties Accessibility and Input Monitoring grants to the app's
*designated requirement*. Ad-hoc signatures change it on every build, so each rebuild would look like
a new app. A local self-signed certificate keeps it fixed:
`identifier "io.github.notsonata.perry" and certificate leaf = H"<cert SHA-1>"`.

### One-time setup: the signing identity

```sh
scripts/macos/create-signing-identity.sh
```

- Creates the dedicated keychain `~/Library/Application Support/Perry/signing/perry-signing.keychain-db`,
  with a random password in `perry-signing.password` (mode 0600) next to it.
- `PERRY_SIGNING_DIR=<absolute path>` uses another directory. It must not exist yet (it is then created
  with mode 0700), or be a real directory (not a symlink) of yours that is empty or already holds Perry's
  keychain or password file. The mode of an existing directory is never changed. The keychain and the
  password file must be regular files of yours, not symlinks, and the password file must have no second
  hard link; both scripts refuse them otherwise. The mode of an existing password file is not changed.
- Creates the self-signed certificate "Perry Local Code Signing" (RSA 2048, EKU codeSigning,
  10 years, no personal data). It imports the certificate with `-T /usr/bin/codesign` and sets the
  key partition list, so `codesign` signs without a GUI prompt.
- Signs a throwaway copy of `/usr/bin/true` with the identity and verifies it, also when it reuses one.
  If that fails, setup fails and prints how to recover. If macOS ever shows a keychain prompt here,
  choose **Always Allow**.
- Prints the SHA-1 and SHA-256.
- Leaves the login keychain, the keychain search list and trust settings alone. The scripts never read
  or write the search list: `codesign --keychain <path>` finds the identity without it.
- Running it again reuses the existing identity and re-applies the key partition list, so it also
  repairs a run that failed at that step.
- Reuse needs exactly one certificate named "Perry Local Code Signing" and exactly one codesigning
  identity (certificate + private key) of that name, for the same certificate. Items with other names are
  not counted. With such a certificate without a key, or with more than one, both scripts stop;
  `create-signing-identity.sh` prints how to recover by hand. Nothing is deleted automatically.
- Passwords are passed on stdin (`security -i`, `openssl -passout stdin`), not as arguments, so they do
  not show up in `ps`; xtrace is off while they are handled.
- `security find-identity` reports it as `CSSMERR_TP_NOT_TRUSTED`. That is expected (it is not trusted
  system-wide), and `codesign` signs with it anyway.

Back up the `signing/` directory if you want to keep the identity across a reinstall of macOS.
A new certificate gives a new designated requirement, so you would have to grant the permissions again.

### Build and install

```sh
scripts/macos/build-app.sh             # -> target/macos/Perry.app (signed, verified)
scripts/macos/build-app.sh --install   # ... and replace /Applications/Perry.app in place
```

- The script runs `cargo build --release --no-default-features` and `cargo build --release -p perry-tray`.
- It assembles the bundle from `scripts/macos/Info.plist.in` (the version comes from perry-tray's `Cargo.toml`).
- It signs `lan-mouse` first, then the bundle, and runs `codesign --verify --deep --strict`. It fails
  unless the designated requirement of the bundle and of `lan-mouse` names the expected identifier and
  `certificate leaf = H"<SHA-1 of the identity>"` (not checked with `--adhoc`).
- The bundle is assembled in a fresh `target/.Perry.build.*` directory and replaces
  `target/macos/Perry.app` only once it is signed and checked.
- It refuses, before writing anything (with or without `--install`), when the build output and an install
  location (`/Applications`, and `PERRY_INSTALL_DIR` if set) overlap: `target/macos/Perry.app` and the
  installed `Perry.app` are the same or one contains the other (for example, the installed one is a symlink
  to the build output), the target directory and the install directory are the same or one contains the
  other, or `target/macos` is a symlink into the install directory. Symlinks and letter case do not get
  around this.
- Without the identity it stops and points to `create-signing-identity.sh`.
- `--install` refuses to run while a process named `perry` or `lan-mouse` runs from the installed app,
  even if it was started through a symlink or with different letter case. It finds processes by name,
  so a copy started under a different name (for example through a renamed launcher symlink) is not
  detected. Quit Perry first. The install keeps the same path, so the permission entries stay attached.
- `--install` copies the app to a temporary directory inside the install directory and verifies it
  (signature and bundle identifier) before touching the installed one. It then renames the old app aside,
  renames the new one into place, verifies it again and only then deletes the old copy. On a failure or
  Ctrl-C the old app is put back. It refuses to replace a `Perry.app` with another bundle identifier.
  It moves and deletes only the bundles it staged or backed up (checked by inode). If something else
  appears at `Perry.app` during the swap, it is left alone, the install fails and the previous app stays
  in `<install dir>/.Perry.backup.*/Perry.app`.
- `PERRY_INSTALL_DIR=<existing dir>` installs there instead of `/Applications` (for testing the script).
- Only one build per target directory and one install per install directory run at a time; a second one
  fails at once. The locks are `target/macos/.lock`, `<install dir>/.Perry.install.lock` and, for the
  identity script, `signing/.lock`. A killed run (`kill -9`, power loss) can leave one behind; the error
  message says how to remove it.
- `--adhoc` signs ad-hoc for throwaway tests (with a warning). Grants do not survive such a build,
  and `--install` refuses it.

### First launch and permissions

Start Perry from Finder, Launchpad or `open /Applications/Perry.app`. **Never run
`Perry.app/Contents/MacOS/perry` or `lan-mouse` from a terminal**: macOS would attribute them to the
terminal app and the grants would go to the terminal instead of Perry.

Under System Settings → Privacy & Security, grant **Perry** both **Accessibility** and **Input Monitoring**.
Capture (sending) needs both, and emulation (receiving) needs Accessibility. The daemon runs as a child of Perry,
so macOS attributes it to Perry (still to be confirmed, see the A0 checklist). The macOS firewall
may ask once to allow incoming connections for `lan-mouse` (UDP 4242).

**Virtual microphone:** the app has `Perry Microphone.driver` (crate `perry-microphone`) in its resources and installs it to `/Library/Audio/Plug-Ins/HAL` from the page Audio. After a change of the crate raise its version in `perry-microphone/Cargo.toml`; the page then offers "Update…". A plain `cargo build` has nothing to install.

**After a rebuild:** `build-app.sh --install`, then open Perry again. With the same identity the
grants should still apply, with no re-granting needed. If a permission stops working, remove Perry from the list and add it again.

### Removing the identity

```sh
security delete-keychain "$HOME/Library/Application Support/Perry/signing/perry-signing.keychain-db"
rm -rf "$HOME/Library/Application Support/Perry/signing"
```

The scripts never add the keychain to the search list. If you added it yourself, `delete-keychain`
also removes it from the list. Remove Perry from the Privacy & Security lists by hand.

### Accepted limitations of the scripts

- The keychain password is stored in a file readable by your user, so any process running as you can
  sign with this identity.
- While the identity is created, the unencrypted private key sits in a private temporary directory
  (`$TMPDIR/perry-signing.*`). It is removed on exit, errors and signals, but not after `kill -9` or a
  power loss; delete it by hand then.
- A TERM or HUP sent only to the script (not to its process group, as Ctrl-C is) takes effect after the
  running command returns: during `cargo build`, only once that build has finished.
- The install swap is two renames, not one atomic step. If the run is killed with `kill -9` (or power is
  lost) between them, `/Applications/Perry.app` is missing and the previous app is in
  `/Applications/.Perry.backup.*/Perry.app`; move it back, or run `--install` again.
- A first `create-signing-identity.sh` run killed with `kill -9` while it publishes the password file can
  leave a second link, `signing/.password.*`; the scripts then refuse the file until you delete that link.

### A0 checklist (for the user at the Mac)

All items **unverified** until the user runs them. Record the results in `docs/tasks.md`.

- [ ] (a) `build-app.sh --install`, `open /Applications/Perry.app`, grant **Accessibility** and
      **Input Monitoring** to Perry. Capture and emulation work.
- [ ] (b) Rebuild and reinstall (`build-app.sh --install` after any source change), open Perry again.
      The grants still apply, with no new prompt and no re-adding in System Settings.
- [ ] (c) The daemon child gets the grant: moving to the PC works (capture), and input from the PC
      moves the Mac cursor (emulation, a real event, not the dummy backend).
- [ ] (d) A daemon started after a grant works without relaunching the app: start Perry without the grants,
      grant them, make Perry start a fresh daemon (`pkill -x lan-mouse`; Perry restarts it), and capture
      works without quitting Perry.
- [ ] (e) Launch at login (perry-tray, separate unit) survives a reboot: Perry starts after login
      and still has its grants.

## Windows: NOT YET VERIFIED ON WINDOWS

These steps are derived from the code and `.github/workflows/release.yml`, with the GTK steps removed.
Run them in a normal (non-admin) PowerShell from the repo root:

```powershell
rustup show                       # host must be x86_64-pc-windows-msvc
cargo build --release --no-default-features
cargo test --workspace --exclude lan-mouse-gtk --no-default-features
cargo clippy --workspace --exclude lan-mouse-gtk --all-targets --no-default-features
.\target\release\lan-mouse.exe --help
.\target\release\lan-mouse.exe cli help
```

Expected: a standalone `target\release\lan-mouse.exe` that needs no DLLs next to it. The Windows
capture and emulation crates are pure Rust (`windows` crate). The only C dependency is `ring`, which needs MSVC.
Please report back the exact output and timings.

### Installing on Windows

```powershell
cargo build --release -p perry-tray -p perry-input-helper -p perry-camera
cargo build --release --no-default-features
.\scripts\windows\setup.ps1              # installs or updates; not elevated
```

- Perry goes to `%LOCALAPPDATA%\Programs\Perry`, with an entry in the Start menu and in Settings > Apps. Settings, pairing and logs stay where they are. Launch at login stays as it was and starts the installed copy.
- Windows asks for approval once, for the firewall rule `Perry`: UDP 4242 for the installed `lan-mouse.exe`, only from the local network, with any network profile. A rule of an older copy is replaced. If the prompt is declined, nothing changes.
- An update from another folder: `-From <folder>`. The programs before the update are kept next to the new ones as `*.old`.
- `-RemoveTestRules` also removes the rules that Windows made for test programs (`lan_mouse-<hash>.exe`). What is removed is listed in `%LOCALAPPDATA%\Perry\firewall-rules-removed-<time>.json`.
- Remove Perry in Settings > Apps, or with `setup.ps1 -Uninstall`. This also removes the firewall rule, the input helper and the virtual camera, and keeps the settings.
- **Virtual microphone:** `setup.ps1` downloads the installer of usbip-win2 0.9.8.1 into Perry's folder and checks its SHA-256. Without a network everything else is installed all the same. Perry runs it from the page Audio with "Install…", with one approval, and then the PC has to be restarted. For another version change version, name, size and hash in `perry-tray/src/usb_driver.rs` and `setup.ps1`, and the layouts in `perry-tray/src/windows/usbip.rs`.
- **Firewall rule for `perry.exe`** (`Perry-App-UDP-In`, UDP from the local network), so that two Windows machines can share sound, microphones, cameras and files: made by a first setup, or together with the virtual microphone. An update alone does not ask for it.
- The virtual camera (`perry_camera.dll`) is installed from Perry's page Camera: "Install…", with one approval by an administrator. It is copied to `C:\Program Files\Perry` and registered for the whole PC. After a change of the crate `perry-camera`, raise `VERSION` in `camera-stream/src/local.rs`; the page then offers "Update…".

## Runtime facts (from code)

| | macOS | Windows |
|---|---|---|
| Config file | `$XDG_CONFIG_HOME/lan-mouse/config.toml`, default `~/.config/lan-mouse/config.toml` | `%LOCALAPPDATA%\lan-mouse\config.toml` |
| TLS cert/key | `lan-mouse.pem` in the same directory (generated on first daemon start) | same |
| Daemon ⇄ CLI IPC | Unix socket `~/Library/Caches/lan-mouse-socket.sock` | TCP `127.0.0.1:5252` (local only) |
| Network | **UDP 4242 inbound** (DTLS). Outgoing uses an ephemeral UDP port. No TCP. | same |

- Override with `-c/--config <file>`, `-p/--port`, `--cert-path`, `--capture-backend`, `--emulation-backend`.
- Any command that loads the config (everything except `--help`/`--version`) creates the config dir
  and an empty `config.toml` if missing.
- The daemon **hot-reloads** `config.toml` on save (clients, `release_bind`, `authorized_fingerprints`, `incoming`).
  A file with an error is ignored on reload. At startup it is skipped, and a copy is kept as `config.toml.bak`.
- On exit (Ctrl+C) the daemon **rewrites `config.toml`** from its in-memory state, which **strips comments**.
- Default release chord: LeftCtrl+LeftShift+LeftMeta+LeftAlt (Mac: ⌃⇧⌘⌥; PC: Ctrl+Shift+Win+Alt).
- Backend names differ between the two places: config uses `"macos"`/`"windows"`/`"dummy"`, but the CLI flag uses `mac-os`/`windows`/`dummy`.

## Pairing with the Perry app

On each machine, use Perry's menu:

1. **Open config file** and add the other machine, then save (`position` is where it sits next to this one):
   ```toml
   [[clients]]
   position = "right"          # on the PC: "left"
   hostname = "windows-pc"     # optional
   ips = ["192.168.1.20"]
   activate_on_startup = true
   ```
2. Move the pointer across the edge. The other machine shows **Approve new device …** with the name of the first
   one, for example "Device ab:cd:ef:01". Compare the security code with the one in Perry's settings
   (**Settings… → Devices**, then click this computer in the grid) on the first machine, then allow it: any device can have the same name, but not the same code
   ([ADR 0006](../decisions/0006-device-names.md)).
3. Both machines must approve each other, so the first one asks as well. Perry sends nothing to a machine you have not approved.

**Three or more machines:** arrange them on one of them under **Settings… → Devices**; the others take it over ([ADR 0014](../decisions/0014-arrangement.md)). In the file, `cell = [2, 0]` is two columns to the right of this machine, `[0, -1]` is above it. Each pair that is approved for the first time asks once on both sides.

## Modifier remap and scrolling

Set these on the machine that **receives** the input, in Perry under **Settings… → Mouse & keyboard**, or in its `config.toml`. The window changes `[incoming.default]`; a sender with a section of its own is only changed in the file. **Sync settings…** on the same page gives other devices the same `[incoming.default]`, replacing theirs; both need this version. For Mac Cmd to act as Ctrl on the PC, in the PC's `config.toml`:

```toml
[incoming.default]                          # every machine without its own entry
remap = { meta = "ctrl", ctrl = "meta" }    # sender's key = key pressed here
invert_scroll_vertical = false
invert_scroll_horizontal = false
scroll_speed = 1.0                          # 0.1 to 10; 2.0 scrolls twice as far
pointer_speed = 1.0                         # 0.1 to 10; at 1.0 movement matches the sender
smooth_drag = false                         # Windows only; fill in movement while dragging

[incoming."aa:bb:...:99"]                   # optional: one sender, by certificate fingerprint
remap = { meta = "ctrl" }                   # replaces default for that sender
```

Names are `ctrl`, `shift`, `alt` and `meta` (Cmd or the Windows key); each covers the left and right key. Without
`[incoming]`, nothing changes. Saving the file applies it at once and releases any keys being held.

**Pointer speed on Windows:** Perry cancels out the PC's own pointer speed setting. Turn "Enhance pointer precision" off in the Windows mouse settings, or fast movements are accelerated twice.

**Smoother dragging on Windows:** a Mac reports movement only half as often while a button is held, so dragged windows can move unevenly. With `smooth_drag = true` ("Smoother dragging" in Settings, off by default) each such step is moved in two halves, the second 8 ms later ([ADR 0003](../decisions/0003-reliable-input-stream.md), decision 2). It applies on save, also during a connection; try both.

**Tuning trackpad scrolling on Windows:** at `scroll_speed = 1.0` a Mac trackpad scrolls a Chromium browser on the PC as far as on the Mac. Other apps turn the same wheel amount into different distances, so pick the value that suits the apps you use most: change it, save, scroll, repeat. If a browser also feels slow to react, its own smooth scrolling is animating every small step; in Chromium browsers it can be turned off under `chrome://flags/#smooth-scrolling`.

## Clipboard

Text copied on one machine can be pasted on the other, in both directions, as long as the machines are connected and have approved each other. Images, files and texts over 1 MB are not shared, nor is what password managers mark as private. Design: [ADR 0004](../decisions/0004-clipboard-text.md).

- **Switch:** "Share clipboard" in Perry under **Settings… → General**, or `clipboard = false` at the top of `config.toml`. It is on by default, and switching it off on one machine stops both directions there.
- **Passwords:** if a password manager does not mark a password as private, it is shared like any text. It travels encrypted, only between your approved machines, and is never logged or saved. On the machine it arrives at, it stays out of the Windows clipboard history (Win+V), the cloud clipboard and Universal Clipboard, so text from the Mac never appears under Win+V.
- **Clearing:** when a password manager (or anything else) empties the clipboard where a text was copied, the other machine's clipboard is emptied too, but only if it still holds exactly that text and nothing was copied there since; both machines need this version.
- **macOS permission:** macOS asks before Perry may read what other apps copied, possibly at every copy. Choose "Always Allow" for Perry under System Settings → Privacy & Security → Paste from Other Apps. If access is denied, text from the other machine still arrives, and the menu offers a way to the setting.

## Input helper for UAC prompts (Windows)

Windows refuses input from normal apps on UAC prompts and in administrator windows. `perry-input-helper` is a small service that injects the mouse and key events Windows refused from Perry, and nothing else. It is optional; without it Perry works as before. Design and limits: [ADR 0002](../decisions/0002-windows-input-helper.md).

**Security:** with the helper installed, the paired Mac and any program that can control Perry or runs under your Windows account can answer UAC prompts, and so get administrator rights. They cannot type a password they do not know. Don't install it on a PC you share with people you don't trust; the ADR has the details.

Build it into the same folder as `perry.exe`. Perry then has **Allow input on UAC prompts** under **Settings… → General**, which installs and removes it after a confirmation. The same from a terminal:

```powershell
cargo build --release -p perry-input-helper
.\target\release\perry-input-helper.exe install     # elevated PowerShell; also updates an installed copy
.\target\release\perry-input-helper.exe status      # no elevation needed
.\target\release\perry-input-helper.exe uninstall   # elevated PowerShell; removes the service and the files
```

- `install` copies the program to `C:\Program Files\Perry`, registers the service `PerryInputHelper` and waits until it answers. Rebuild and restart the daemon too: it has to be a build that knows the helper.
- Quit Perry before `status`. Only one program can use the helper at a time, so `status` cannot check it while Perry is connected.
- Perry's log says `input now goes through the input helper` when it is used.
- `PERRY_INPUT_HELPER` in the daemon's environment: `fallback` (default, only for refused events), `always` or `off`.
- While a prompt is up, the pointer cannot cross back to the other machine. Answer the prompt, or press the release shortcut on the machine you are typing on.

## Walkthrough: Mac ⇄ Windows pair without GTK

Layout: the PC sits to the **right** of the Mac. Placeholders: Mac `macbook.local` / `192.168.1.10`,
PC `windows-pc` / `192.168.1.20`.

**1. Generate each machine's certificate.** Start the daemon once (`lan-mouse daemon`), then stop it with Ctrl+C.

**2. Read each machine's own fingerprint.** The CLI has no command for this, and the daemon does not log it (the Perry menu can copy it).
The fingerprint is the lowercase, colon-separated SHA-256 of the DER certificate in `lan-mouse.pem`:

```sh
# macOS
openssl x509 -in ~/.config/lan-mouse/lan-mouse.pem -noout -fingerprint -sha256 | cut -d= -f2 | tr 'A-F' 'a-f'
```
```powershell
# Windows (unverified): uses the openssl that ships with Git for Windows
& "C:\Program Files\Git\usr\bin\openssl.exe" x509 -in "$env:LOCALAPPDATA\lan-mouse\lan-mouse.pem" -noout -fingerprint -sha256
# then lowercase the hex part (everything after '=')
```

**3. Write the configs.** Each side lists the other as a client **and** authorizes the other's fingerprint.
Both are needed. The machine you move *into* emulates and must have authorized the sender. The
machine you move *back* from only returns the cursor if it has its own client entry at that edge.
An incoming connection by itself only releases capture.

Mac, `~/.config/lan-mouse/config.toml`:
```toml
port = 4242

[authorized_fingerprints]
"<PC fingerprint, lowercase aa:bb:...>" = "windows-pc"

[[clients]]
position = "right"
hostname = "windows-pc"
ips = ["192.168.1.20"]
activate_on_startup = true
```

PC, `%LOCALAPPDATA%\lan-mouse\config.toml`:
```toml
port = 4242

[authorized_fingerprints]
"<Mac fingerprint, lowercase aa:bb:...>" = "macbook"

[[clients]]
position = "left"
hostname = "macbook.local"
ips = ["192.168.1.10"]
activate_on_startup = true
```

Keep `ips` even if hostnames resolve, so that DNS/mDNS failures don't break the link. Don't set `enter_hook`/`leave_hook` on
Windows: hooks run via `sh -c`, which Windows doesn't have unless `sh` is on `PATH`.

**4. Run** on both machines: `lan-mouse daemon` (debug logs: `LAN_MOUSE_LOG_LEVEL=debug lan-mouse daemon`;
in PowerShell use `$env:LAN_MOUSE_LOG_LEVEL="debug"`).

**5. CLI alternative** to editing the file (while the daemon runs):
```sh
lan-mouse cli add-client --hostname windows-pc --ips 192.168.1.20   # prints nothing; find the id with `list`
lan-mouse cli list                                                  # id 0: windows-pc:4242 (left) active: false ...
lan-mouse cli set-position 0 right                                  # add-client has no position flag (default left)
lan-mouse cli activate 0
lan-mouse cli authorize-key windows-pc <PC fingerprint>
lan-mouse cli save-config                                           # otherwise saved only on daemon exit
```
Other commands: `remove-client`, `deactivate`, `set-host`, `set-port`, `set-ips`,
`remove-authorized-key`, `enable-capture`, `enable-emulation` (re-enable after granting permissions).

## Permissions and firewall

**macOS.** Capture (sending side) needs **Accessibility + Input Monitoring**. Emulation (receiving
side) needs **Accessibility**, plus post-event access, which is granted through Accessibility.
In the GTK-free build these are **silent checks**: the daemon never shows a prompt (the prompt code
lives in `lan-mouse-gtk/src/macos_privacy.rs`). It only logs `accessibility permission is required` /
`input monitoring permission is required` and disables capture/emulation. Add the app yourself under
System Settings → Privacy & Security → Accessibility and Input Monitoring:
- Launched from a terminal: TCC attributes the daemon to the **terminal app** (Terminal, iTerm, …),
  so grant the permissions to that terminal app.
- Launched by launchd or another non-terminal parent: grant them to the `lan-mouse` binary itself (use "+" and ⇧⌘G to pick the path).
  A rebuilt binary has a new ad-hoc signature, so you may need to remove and re-add it.
- After granting, restart the daemon or run `lan-mouse cli enable-capture` / `enable-emulation`.
- A `.app` bundle gives a stable identity for TCC and login items: see "macOS app (Perry.app)" above.
  It is **not** required for terminal use.

The macOS application firewall (if enabled) asks once to allow incoming connections for `lan-mouse`.
Allow it, or add it under System Settings → Network → Firewall → Options.

**Windows.** Input injection needs no permission. Windows Defender Firewall asks on first run.
Allow **Private** networks, or run this in an admin PowerShell:
`New-NetFirewallRule -DisplayName "Lan Mouse" -Direction Inbound -Protocol UDP -LocalPort 4242 -Action Allow -Profile Private`.
Make sure the network profile is set to Private.

(`firewall/lan-mouse.xml` is a firewalld rule for Linux only. It opens UDP 4242, which matches the code.
AGENTS.md mentions TCP for connection requests, but the current code uses UDP/DTLS only.)

## Gaps compared with the GTK GUI

- **No way to see your own fingerprint** from the CLI or logs; compute it with openssl as above. An unapproved
  machine's fingerprint is logged only when this machine connects to it.
- **No macOS permission prompts** and no relaunch after granting them. See Permissions.
- No macOS menu-bar status item. Capture/emulation status and peer commit mismatch are visible only in logs.
- `cli add-client` cannot set a position, and the CLI only lists clients (no status stream).
- `config.toml` comments are lost when the daemon exits.
- Autostart is not provided for macOS or Windows (`service/` is a Linux systemd unit only). On Windows,
  use a Task Scheduler "At log on" task. A Windows *service* would run in session 0 and could not capture or inject input.

## Troubleshooting

- `could not connect: connection timed out - is the service running?`: the CLI found no daemon.
- `service already running!`: another daemon holds the IPC socket/port. Stop it first.
- Cursor enters the PC but never comes back: the PC has no `[[clients]]` entry at `position = "left"`,
  or the Mac hasn't authorized the PC's fingerprint.
- Nothing happens at the edge (macOS): check the permission errors in the log, and that the client is `active: true` (`cli list`).
- Handshake failures: compare the fingerprints (lowercase, colons) and check that UDP 4242 is open on the **receiving** side.
- Log says the peer presented an unapproved certificate: approve it in the Perry menu, or run `lan-mouse cli authorize-key <name> <fingerprint>`.
- Known Windows caveat (README): with no physical mouse attached, the cursor is invisible on the PC.
- UAC prompts and administrator windows on Windows don't accept emulated input without the input helper (see "Input helper for UAC prompts" above). The lock and login screens never do.
