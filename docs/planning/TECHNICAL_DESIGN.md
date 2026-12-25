# Perry: Technical Design

Related: [SPEC.md](SPEC.md), [IMPLEMENTATION_PLAN.md](IMPLEMENTATION_PLAN.md).

## Architecture

Keep additions modular so upstream rebases stay cheap. Prefer new crates and narrow hooks over edits spread across core files.

```
Mac (sender while cursor is on PC)                          Windows (receiver)
──────────────────────────────────                          ──────────────────
input-capture (existing, CGEventTap)  ──Pointer/Key/Scroll──▶ input-emulation (existing, SendInput)
                                                              ▲   └─ NEW: remap + scroll-invert layer
NEW gesture-capture (macOS)                                   │
  └─ touch source (see Spike S1)                              │
NEW gesture-recognizer (pure Rust, no OS deps)                │
  └─ emits GestureEvent  ─────────────Gesture──────────────────┤
                                                              └─ NEW gesture-actions (Windows)
                                                                  config lookup → SendInput key combos
                                                                  / Ctrl+wheel steps
NEW clipboard (both OSes) ◀──────────Clipboard─────────────▶ NEW clipboard (both OSes)
```

### New and changed units

| Unit | Kind | Responsibility |
|---|---|---|
| `input-event` | changed | Add `Event::Gesture(GestureEvent)` and `Event::Clipboard(ClipboardEvent)` |
| `lan-mouse-proto` | changed | Encode/decode the new events; bump the protocol version |
| `gesture-recognizer` | new crate | Pure state machine: touch frames in, `GestureEvent`s out. No OS dependencies, fully unit-testable |
| `gesture-capture` | new crate | macOS touch source feeding the recognizer; only active while capture is sending to a peer |
| `gesture-actions` | new crate | Receiver side: maps `GestureEvent` → configured action and runs it via OS input APIs (Windows first) |
| `input-emulation` (`transform.rs`) | new module | Receiver side: per-peer modifier remap and scroll inversion, applied before emulation |
| `clipboard-sync` | new crate | Watch the local clipboard, send on change, apply incoming, suppress loops. Uses its own messages on the input connection, see [ADR 0004](../decisions/0004-clipboard-text.md) |
| `input-stream` | new crate | Numbered, confirmed input over the lossy connection, see [ADR 0003](../decisions/0003-reliable-input-stream.md) |
| `perry-tray` | new crate, bin `perry` | Menu bar / notification-area app: spawns or attaches to `lan-mouse daemon`, drives it over `lan-mouse-ipc`, handles pairing dialogs, logs, launch at login. See [ADR 0001](../decisions/0001-app-shell.md) |
| `tools/gesture-recorder` | new bin (dev only) | Records touch-frame traces to JSON for test fixtures |
| `tools/gesture-probe` | new bin (dev only, Phase 0) | Spike S1/S2 probe: logs event-tap and MultitouchSupport output; may grow into `gesture-recorder` |

### Event shapes (initial; refine in Phase 2)

```rust
enum GestureEvent {
    Swipe { fingers: u8, direction: Direction },   // Left | Right | Up | Down
    PinchBegin,
    PinchDelta { scale_delta: f32 },               // continuous during pinch
    PinchEnd,
}

enum ClipboardEvent {
    Text { seq: u64, content: String },
}
```

The `ClipboardEvent` sketched above was not used: clipboard text has its own messages next to the input ([ADR 0004](../decisions/0004-clipboard-text.md)).

### Key design rules

- **Mapping lives on the receiver.** The sender reports what the fingers did; the receiver decides what that means on its OS. Windows shortcuts are configured on the Windows machine.
- **Remap and scroll inversion also live on the receiver**, keyed by the sending peer, so each pair of machines can differ.
- **Every key combo a gesture presses is released in the same action.** No action may leave a modifier held.
- **The recognizer is pure and deterministic.** Given the same trace, it emits the same events. This is what makes it testable without hardware.

## Upstream baseline (v0.12.0, `77d6a20`)

Facts from the code that the phases build on. Re-check after each merge. The first base was `69958c6`; v0.12.0 was merged on 2026-12-25.

- Pipeline: `input-capture` → `lan-mouse-proto` → `input-emulation`. Peers talk over DTLS on UDP only (default port 4242; `src/connect.rs`, `src/listen.rs`); upstream's AGENTS.md mention of TCP connection requests is outdated. The local CLI reaches the daemon over a Unix socket (macOS) or TCP `127.0.0.1:5252` (Windows). Shared types live in `input-event` (`PointerEvent`, `KeyboardEvent`, scancodes).
- macOS capture (`input-capture/src/macos.rs`) uses one active `CGEventTap` at `Session` / `HeadInsertEventTap`. Its mask covers mouse buttons, moves and drags, `ScrollWheel`, `KeyDown`/`KeyUp` and `FlagsChanged` only. Gesture-family event types are not in the mask. While the cursor is on a remote client, matched events are dropped locally.
- macOS scroll capture already reads field 137 (natural scrolling) and normalizes the sign; continuous (trackpad) scroll becomes `PointerEvent::Axis`, line scroll becomes `AxisDiscrete120`. Spike S2 checks whether any extra inversion is needed by default.
- Emulation tracks pressed keys per client and releases them on disconnect; the README roadmap marks liveness-based key release as done. Phase 1 still has to verify release on edge-cross, not only on disconnect.
- Upstream defects that affect a Mac ↔ Windows pair, fixed in Perry on 2026-12-15. Upstream has fixed some of them since in its own way; Perry's versions were kept in the merge:
  - Outgoing DTLS connections did not verify the peer. Both directions now share one fingerprint check inside the handshake (`src/crypto.rs`).
  - Windows capture could drop key releases through a 10-slot channel. It now uses a queue that only merges consecutive motion (`input-capture/src/coalesce.rs`).
  - Windows emulation retried `SendInput` forever when refused. It now tries once and remembers refused releases (`input-emulation/src/held_input.rs`).
  - Held mouse buttons were not released when control left (`input-emulation/src/transform.rs`).
- Both machines must run the same build: a current-`main` sender breaks a v0.11.0 receiver ([#559](https://github.com/feschber/lan-mouse/issues/559)).
- Taken over with v0.12.0:
  - **Windows capture from raw input.** Movement, buttons and wheel come from `WM_INPUT`, so before Windows' pointer speed and acceleration. The hook still swallows the events and sends its own only after 32 of them without raw input. Perry's difference: what programs inject, and input without a device (precision touchpads), always comes from the hook.
  - The listening side starts the version handshake; the connecting side only answers.
  - macOS crosses an edge only when the pointer moves towards it.
  - The names of some keys changed (`KeyRightalt` is now `KeyRightAlt`), which matters for `release_bind`.
  - Perry forwards a release whose press it never saw; upstream drops it.
- Config already has `release_bind`, per-client `enter_hook` / `leave_hook`, `activate_on_startup`, `ips`, `port`, and `authorized_fingerprints`.
- The GTK frontend is an optional feature (`gtk`); without it the binary runs as a daemon. A GTK-free build is verified on macOS (see [../reference/BUILD.md](../reference/BUILD.md)). Without GTK there are no macOS permission prompts (the daemon only logs) and no way to see TLS fingerprints except computing them with openssl.
- The daemon reloads `config.toml` on change and `Config::write_back` (`src/config.rs`) re-serializes `ConfigToml` over the file, dropping comments and any keys the structs don't know. Perry's `remap` / `scroll` / `gestures` sections must therefore be real fields of the config structs, or they get erased on the first write-back.

## Config (TOML, receiver side)

Extends the existing `config.toml`. Settled in Phase 1: receiver settings live in their own `[incoming]` table, not under `[[clients]]`. A sender is identified by its certificate fingerprint, while `[[clients]]` entries describe machines we connect *to* and are matched by address. `default` covers every sender without its own entry, so a two-machine setup never needs a fingerprint.

```toml
[incoming.default]
remap = { meta = "ctrl", ctrl = "meta" }   # sender's key = key produced here
invert_scroll_vertical = false
invert_scroll_horizontal = false
scroll_speed = 1.0                         # factor, 0.1 to 10
pointer_speed = 1.0                        # factor, 0.1 to 10

[incoming."<sender fingerprint>"]          # optional; replaces default for that sender
remap = { meta = "ctrl" }
```

Planned for Phase 2 (names may change; these also belong under `[incoming]`):

```toml
  [incoming.default.gestures]
  enabled = true
  swipe_suppresses_scroll = true   # a recognized 2-finger horizontal swipe does not also scroll

  [incoming.default.gestures.actions]
  "swipe.2.left"  = { keys = "Alt+Right" }      # direction convention confirmed in Spike S1
  "swipe.2.right" = { keys = "Alt+Left" }
  "swipe.3.up"    = { keys = "Win+Tab" }
  "swipe.3.down"  = { keys = "Win+D" }
  "swipe.3.left"  = { keys = "Ctrl+Win+Right" }
  "swipe.3.right" = { keys = "Ctrl+Win+Left" }
  "swipe.4.up"    = "none"
  "pinch"         = { zoom = "ctrl_wheel", step = 40 }

  [incoming.default.gestures.tuning]
  swipe_min_distance = 0.15      # fraction of trackpad width/height
  swipe_axis_ratio   = 2.0       # dominant axis must exceed the other by this factor
  swipe_max_duration_ms = 600
  pinch_min_scale = 0.08
  cooldown_ms = 400
```

Action grammar for the MVP: `{ keys = "<Mod>+<Mod>+<Key>" }`, `{ zoom = "ctrl_wheel", step = <int> }`, or `"none"`. Unknown keys or bad combos are a config error at load, not at gesture time.

## Risks

| Risk | Impact | Mitigation |
|---|---|---|
| macOS performs 3/4-finger gestures locally even while capture is active | The Mac switches Spaces while you meant to control the PC | Spike S1; the user disables those gestures in Trackpad settings if needed; document in README |
| `MultitouchSupport` is private and may change | Gestures break after a macOS update | Isolate behind `gesture-capture`; keep the recognizer source-agnostic; the ADR records the dependency |
| Swipe vs scroll ambiguity | Accidental back navigation while reading | Near-miss traces in tests; conservative defaults; `swipe_suppresses_scroll` toggle |
| Stuck modifiers after remap or gesture actions | Keyboard unusable until keys are pressed again | Release-all on edge cross, disconnect and after every action; explicit acceptance test |
| Upstream divergence | Painful rebases | New crates and narrow hooks; rebase on upstream at the start of each phase |
| macOS permissions (Accessibility, Input Monitoring) | Capture silently does nothing | Startup check with a clear log message naming the missing permission |
