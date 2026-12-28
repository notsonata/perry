# Perry

One keyboard, mouse and trackpad for a Mac and a Windows PC.

Perry shares your peripherals between a MacBook and a Windows PC on the same network. Move the pointer off the edge of one screen and it continues on the other. Whichever machine's keyboard, mouse or trackpad you touch takes over, so the PC's mouse can drive the Mac and the Mac's trackpad can drive the PC. The name comes from *peripherals*: Perry combines two machines' worth of them into one set.

Perry is a fork of [Lan Mouse](https://github.com/feschber/lan-mouse), the open-source software KVM by [feschber](https://github.com/feschber) and contributors. Lan Mouse does the input capture, emulation and encrypted networking. Perry focuses on the Mac + Windows pair and adds what that pair needs to feel native.

> [!Note]
> Perry is in early development. There are no releases yet; build it from source (see [Building](#building)).

## Features

| Feature | Status |
|---|---|
| Two-way mouse and keyboard sharing, encrypted with DTLS and approved by certificate fingerprint | Works (from Lan Mouse) |
| Menu bar app (macOS) and notification-area app (Windows): a short menu with status, devices, sound and start/stop, and a settings window with devices, input settings and logs | Being tested |
| macOS app bundle with stable code signing, permission prompts, launch at login | In progress |
| Windows: launch at login | Being tested |
| Windows packaging | Planned |
| Per-peer modifier remapping, e.g. Mac Cmd → Windows Ctrl | Works |
| Per-peer scroll direction and speed, and pointer speed | Works |
| Input over Wi-Fi that survives packet loss, and touchpad scrolling on Windows 11 24H2 or later | Being tested |
| Input on Windows UAC prompts (optional helper) | Works |
| Mac trackpad gestures as Windows shortcuts: back/forward, Task View, switching desktops, zoom | Planned, after a feasibility spike |
| Files dragged from one computer to the other, sound of one played on another | Works |
| The microphone of any device on any other, as "Perry Microphone" | Being tested |
| The camera of any device on any other, as "Perry Camera" on Windows 11 and through the virtual camera of OBS on a Mac | Being tested |
| Shared clipboard in both directions: text, formatted text, images and files | Text works, the rest is being tested |

Settings are made in Perry's window and live in a `config.toml` on each machine. Mappings are configured on the machine that receives the input, per sending peer, so each direction can behave differently.

## How it fits together

- **`perry`** is the app you run. It sits in the macOS menu bar or the Windows notification area, starts the background service, shows its status and peers, and asks you to approve a new device.
- **`lan-mouse`** is the Lan Mouse service and command-line tool. Perry builds it without the GTK interface and runs it as `lan-mouse daemon`.

## Building

You need a recent stable Rust toolchain. On Windows you also need the Visual Studio Build Tools (MSVC). GTK is not required.

```sh
cargo build --release --no-default-features   # lan-mouse service and CLI
cargo build --release -p perry-tray           # the perry app
```

On Windows, put `perry.exe` and `lan-mouse.exe` in the same folder and start `perry.exe`. On macOS, build and run the app bundle instead, so the Accessibility and Input Monitoring permissions go to Perry and not to your terminal:

```sh
scripts/macos/create-signing-identity.sh   # once per Mac: a local signing identity, so permissions survive rebuilds
scripts/macos/build-app.sh --install       # builds, signs and installs /Applications/Perry.app
```

[docs/reference/BUILD.md](docs/reference/BUILD.md) has the full steps for both machines: pairing, firewall, permissions and the macOS app.

### Known issues

- **Windows:** the pointer is invisible while another machine is controlling the PC if no physical mouse is connected to it (a Lan Mouse limitation).
- **Windows:** UAC prompts and administrator windows accept input from the other machine only with the optional [input helper](docs/reference/BUILD.md#input-helper-for-uac-prompts-windows) installed. The lock screen never does.
- **macOS:** permissions belong to the signed app. Rebuild with the same signing identity, or macOS will ask again.

## Project docs

- [Spec](docs/planning/SPEC.md): what Perry does and does not do.
- [Technical design](docs/planning/TECHNICAL_DESIGN.md): architecture, config format, upstream baseline and risks.
- [Implementation plan](docs/planning/IMPLEMENTATION_PLAN.md): phases and acceptance criteria.
- [Decisions](docs/decisions/): architecture decision records.
- [Tasks](docs/tasks.md), [testing](docs/testing.md) and [devlog](docs/devlog.md).
- [AGENTS.md](AGENTS.md): working rules for contributors and coding agents.

## Relationship to Lan Mouse

Perry tracks Lan Mouse as its `upstream` remote and rebases on it. Perry's additions live in their own crates and small hooks where possible, so staying current stays cheap. Fixes that help Lan Mouse in general are offered back upstream.

Linux, the GTK interface, Nix packaging and the other desktop backends come from Lan Mouse unchanged. Perry keeps them building but does not focus on them. For those, see the [Lan Mouse README](https://github.com/feschber/lan-mouse#readme).

## License

GPL-3.0-or-later, the same as Lan Mouse. See [LICENSE](LICENSE).
