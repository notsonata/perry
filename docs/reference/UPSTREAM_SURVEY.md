# Upstream survey: feschber/lan-mouse

- **Date:** 2026-12-07
- **Upstream HEAD:** `69958c6` (2026-10-25), still the tip of [`main`](https://github.com/feschber/lan-mouse/tree/main) on survey day, so none of the open PRs below are in our tree. Last tagged release is v0.11.0 (`0d2190e`).
- **Method:** keyword searches of issues and PRs, open-PR listing, the [branch list](https://github.com/feschber/lan-mouse/branches), [discussions](https://github.com/feschber/lan-mouse/discussions) (titles, a few bodies) and fork comparisons. Keyword search is not exhaustive. No PR code was built or tested.

"Last" is the item's last update. `I` = issue, `PR` = pull request.

## 1. Clipboard

Nothing is merged. At least four competing implementations are open or in forks.

| Item | Type | State | Last | Summary | Relevance |
|---|---|---|---|---|---|
| [#105](https://github.com/feschber/lan-mouse/issues/105) | I | open | 10-17 | Main request; maintainer design notes; `enter_hook` + SSH workaround | Canonical thread |
| [#508](https://github.com/feschber/lan-mouse/issues/508) | I | open | 09-27 | TCP/TLS channel for text/HTML/images/files (Windows and Linux); maintainer replied with requirements | **Best statement of upstream design** |
| [#555](https://github.com/feschber/lan-mouse/pull/555) | PR | open, mergeable, no review | 11-12 | TLS/TCP on the same port, mutual fingerprint auth, `clipboard-rs`, echo and password-manager filtering, files; tested macOS and Windows 11. Bundled with Windows freeze fixes and a service | **Closest to Perry**; separate commits |
| [#544](https://github.com/feschber/lan-mouse/pull/544) | PR | open, mergeable | 11-29 | Text in 1 KB chunks over DTLS on screen switch; shells out to `pbcopy` etc. A [follow-up branch](https://github.com/ConsultingFuture4200/lan-mouse/compare/feat/deskflow-stream-chunker-clipboard...pr544-parity) reports an echo loop and an out-of-bounds panic in it | Avoid as a base |
| [#327](https://github.com/feschber/lan-mouse/pull/327) | PR | open, conflicting | 04-08 | Text up to 4 KB over DTLS; maintainer review comments | Reference only |
| [#438](https://github.com/feschber/lan-mouse/pull/438) | PR | closed, unmerged | 06-11 | Per-peer send/receive gates, built on #327, atop a large PR stack | Design ideas (per-peer gates) |
| [#561](https://github.com/feschber/lan-mouse/pull/561) | PR | closed by author | 11-20 | SSH on enter/leave; edge flapping caused a process storm | Debounce any enter/leave trigger |
| [#390](https://github.com/feschber/lan-mouse/issues/390) | I | open | 02-24 | Portal clipboard work ([WIP branch](https://github.com/whot/lan-mouse/tree/wip/inputcapture-clipboard)); maintainer on architecture | Linux-focused |
| [#258](https://github.com/feschber/lan-mouse/issues/258), [#459](https://github.com/feschber/lan-mouse/issues/459), [#477](https://github.com/feschber/lan-mouse/issues/477) | I | closed / open / open | 02-08 to 08-03 | How-to and duplicate requests | Demand only |
| [#249](https://github.com/feschber/lan-mouse/issues/249), [#359](https://github.com/feschber/lan-mouse/issues/359) | I | open / closed dup | 02-08 | File transfer | Out of Perry scope |

## 2. Key remapping, modifiers, layouts

No merged remapping. Open PRs remap on the **sender**, **globally**. None does per-peer remapping on the receiver.

| Item | Type | State | Last | Summary | Relevance |
|---|---|---|---|---|---|
| [#483](https://github.com/feschber/lan-mouse/pull/483) | PR | open, mergeable | 12-06 | `[input_pre_processing.remap_keys]`; handles modifier mask and synthesized key-ups; verified macOS to Windows Cmd to Ctrl | **Reuse the remap logic and tests** |
| [#538](https://github.com/feschber/lan-mouse/pull/538) | PR | open, mergeable | 10-24 | Smaller subset of #483 plus vertical/horizontal scroll inversion; releases keys before a config reload | Cleaner to cherry-pick |
| [#361](https://github.com/feschber/lan-mouse/issues/361) | I | open | 02-08 | Swap Alt/Meta per client pair | Our requirement |
| [#251](https://github.com/feschber/lan-mouse/issues/251) | I | open | 06-29 | Keyboard layouts: scancodes are sent, receiver layout applies | No layout translation exists |
| [#398](https://github.com/feschber/lan-mouse/issues/398) | I | open | 03-19 | Respect xkb remaps on the capture side | Linux only |
| [#320](https://github.com/feschber/lan-mouse/issues/320) | I | open | 01-09 | Karabiner on a macOS receiver is bypassed | Mac-side remappers will not see injected keys |
| [#474](https://github.com/feschber/lan-mouse/pull/474), [#524](https://github.com/feschber/lan-mouse/pull/524) | PR | open | 10-01, 10-25 | macOS emulation key fixes (Hangul, Fn flag on F-keys) | Windows to Mac typing |
| [#408](https://github.com/feschber/lan-mouse/issues/408), [#486](https://github.com/feschber/lan-mouse/issues/486) | I | open | 08-27, 08-28 | AltGr and NumLock mistranslated | Matters for non-US layouts |

## 3. Scroll direction and speed

Direction was fixed on main in October. Per-peer inversion is not there.

| Item | Type | State | Last | Summary | Relevance |
|---|---|---|---|---|---|
| [#498](https://github.com/feschber/lan-mouse/pull/498) | PR | merged | 10-25 | macOS backends respect Natural Scrolling | In HEAD; sets the baseline we invert from |
| [#513](https://github.com/feschber/lan-mouse/pull/513) | PR | merged (Windows part) | 10-25 | Fixes reversed horizontal scroll into Windows | In HEAD |
| [#471](https://github.com/feschber/lan-mouse/pull/471) | PR | open, conflicting | 09-21 | Receiver-side global `invert_scroll` (both axes) and sensitivity; follows maintainer's naming | **Upstream's preferred shape** |
| [#347](https://github.com/feschber/lan-mouse/pull/347) | PR | open, conflicting | 07-25 | Original of #471, with maintainer review | Design history |
| [#564](https://github.com/feschber/lan-mouse/pull/564) | PR | open, mergeable | 11-29 | Windows-receiver global vertical inversion | Too narrow |
| [#435](https://github.com/feschber/lan-mouse/pull/435) | PR | closed, unmerged, conflicting | 06-11 | **Receiver-side per-peer** scroll and sensitivity keyed by certificate fingerprint, in `InputEmulation::consume` | **Best design reference for per-peer settings** |
| [#500](https://github.com/feschber/lan-mouse/pull/500) | PR | open | 11-19 | High-resolution scroll lost to integer division (libei, portal); a commenter reports the same on macOS | Possible smooth-scroll bug |
| [#133](https://github.com/feschber/lan-mouse/issues/133) | I | open | 2025-01-27 | Wheel distance/speed (Linux) | Low |
| [#331](https://github.com/feschber/lan-mouse/issues/331) | I | open | 2025-11-04 | Jumping wheel and no double-click on macOS receiver | Check on current HEAD |
| [#455](https://github.com/feschber/lan-mouse/issues/455) | I | open | 06-11 | Mac to GNOME direction | Motivation for inversion |

## 4. Trackpad gestures

**Nothing upstream.** Searches for `gesture`, `pinch` and `swipe` found no issue or PR about trackpad gestures. `input-event` has no gesture type, and macOS capture handles keys, buttons, motion and scroll only.

| Item | Type | State | Last | Summary | Relevance |
|---|---|---|---|---|---|
| [#36](https://github.com/feschber/lan-mouse/issues/36) | I | open | 04-16 | Maintainer: Ctrl+arrow workspace switching on a macOS receiver is a known issue; also lists missing touch/high-precision events | Adjacent only |
| [#216](https://github.com/feschber/lan-mouse/issues/216) | I | open | 2024-10-18 | Touchscreen events | Not gestures |

## 5. Stuck keys, release on leave or disconnect

Main already releases peer keys on release-bind ([#371](https://github.com/feschber/lan-mouse/pull/371), `src/capture.rs`), and the receiver releases held keys on `Leave` and after 1 s without a ping (`src/emulation.rs`). Gaps remain.

| Item | Type | State | Last | Summary | Relevance |
|---|---|---|---|---|---|
| [#572](https://github.com/feschber/lan-mouse/pull/572) | PR | open, mergeable | 12-05 | Held **mouse buttons** are not released on leave | **Take it** |
| [#523](https://github.com/feschber/lan-mouse/pull/523) | PR | open, conflicting | 10-08 | Windows capture's 10-slot channel can drop key-ups (still true in HEAD); macOS repeat-task releases | **Port the fix**, Windows to Mac |
| [#516](https://github.com/feschber/lan-mouse/pull/516) | PR | open, mergeable | 10-26 | Windows `SendInput` loops forever when refused (elevated window), blocking key release too (still in HEAD) | **Take this or the #555 variant** |
| [#549](https://github.com/feschber/lan-mouse/pull/549) | PR | open | 11-07 | Windows capture thread message-queue race | Windows stability |
| [#504](https://github.com/feschber/lan-mouse/issues/504) | I | open | 09-25 | Windows-source keys duplicate; timing stalls suspected | Watch over Wi-Fi |
| [#205](https://github.com/feschber/lan-mouse/issues/205) | I | open | 02-07 | Linux capture does not release keys on switch | Linux only |
| [#79](https://github.com/feschber/lan-mouse/issues/79), [#357](https://github.com/feschber/lan-mouse/issues/357), [#450](https://github.com/feschber/lan-mouse/issues/450) | I | closed | 2024-03 to 10-25 | Earlier stuck/lost modifier bugs | Regression cases |

### Reconnect and sleep/wake

I found no sleep/wake notification handling in the macOS or Windows code.

| Item | Type | State | Last | Summary | Relevance |
|---|---|---|---|---|---|
| [#562](https://github.com/feschber/lan-mouse/pull/562) | PR | open, mergeable | 11-24 | Per-client worker: re-resolve, 1 to 30 s backoff, reconnect without input; tested Ubuntu and macOS | **Build on this** |
| [#548](https://github.com/feschber/lan-mouse/pull/548), [#520](https://github.com/feschber/lan-mouse/pull/520) | PR | open | 11-20, 10-26 | Smaller versions: connect ahead, retry DNS | Alternatives to #562 |
| [#525](https://github.com/feschber/lan-mouse/pull/525) | PR | open, draft | 10-09 | Restart emulation after failure | Pairs with #516 |
| [#540](https://github.com/feschber/lan-mouse/pull/540), [#487](https://github.com/feschber/lan-mouse/pull/487), [#522](https://github.com/feschber/lan-mouse/pull/522) | PR | open | 10-16 to 10-28 | macOS display change/hotplug breaks edges or strands cursor | Common after wake or docking |
| [#262](https://github.com/feschber/lan-mouse/issues/262) | I | open | 09-21 | Windows error 10054 on DTLS listener; a [fork](https://github.com/namorbrowneyes/lan-mouse/tree/seamless) claims a fix | Test after peer sleep |
| [#253](https://github.com/feschber/lan-mouse/issues/253), [#123](https://github.com/feschber/lan-mouse/issues/123), [#386](https://github.com/feschber/lan-mouse/issues/386) | I | closed / closed / open | 2024-11 to 02-12 | Sleep/suspend failures (mostly Linux) | Test cases |

## 6. Running without GTK

No issue or PR asks for it because it already works: `gtk` is an optional default feature in `Cargo.toml`, the README suggests disabling it to skip building GTK on Windows, and `lan-mouse daemon` is used headless.

| Item | Type | State | Last | Summary | Relevance |
|---|---|---|---|---|---|
| [#564](https://github.com/feschber/lan-mouse/pull/564), [#555](https://github.com/feschber/lan-mouse/pull/555) | PR | open | 11-29, 11-12 | Authors report `--no-default-features` builds and tests (Windows; macOS) | Perry can develop without GTK |
| [#529](https://github.com/feschber/lan-mouse/issues/529) | I | open | 10-10 | Runs the macOS daemon under launchd | Precedent |
| [#467](https://github.com/feschber/lan-mouse/pull/467) | PR | open | 07-12 | Windows tray app | Optional |

## 7. macOS permissions and Mac/Windows backend bugs

| Item | Type | State | Last | Summary | Relevance |
|---|---|---|---|---|---|
| [#417](https://github.com/feschber/lan-mouse/pull/417) | PR | merged | 04-29 | Menubar app that prompts for Accessibility; quits if revoked | In tree |
| [#257](https://github.com/feschber/lan-mouse/issues/257) | I | open | 04-29 | `event tap creation failed` means the launching app lacks Accessibility | Setup note |
| [#497](https://github.com/feschber/lan-mouse/issues/497) | I | open | 09-11 | macOS bundle missing a dylib | Check our packaging |
| [#394](https://github.com/feschber/lan-mouse/issues/394) | I | open | 04-29 | macOS event-tap crash (0.10.0) | Watch |
| [#397](https://github.com/feschber/lan-mouse/issues/397), [#529](https://github.com/feschber/lan-mouse/issues/529) | I | open | 09-19, 10-10 | Cursor stuck on the controlled side; #529 traced partly to a dead peer emulation backend | Affects reliability |
| [#473](https://github.com/feschber/lan-mouse/pull/473), [#535](https://github.com/feschber/lan-mouse/pull/535), [#527](https://github.com/feschber/lan-mouse/pull/527) | PR | open (#527 draft) | 10-10 to 10-26 | macOS capture loops, edge crossing, backpressure | Candidate cherry-picks |
| [#464](https://github.com/feschber/lan-mouse/issues/464), [#476](https://github.com/feschber/lan-mouse/pull/476) | I, PR | open | 10-26 | macOS 27 receiver: click does not raise inactive window | Likely affects us |
| [#127](https://github.com/feschber/lan-mouse/issues/127), [#404](https://github.com/feschber/lan-mouse/issues/404) | I | open | 02-03, 03-29 | Windows elevated windows reject input | Hits admin apps |
| [#373](https://github.com/feschber/lan-mouse/pull/373), [#565](https://github.com/feschber/lan-mouse/pull/565) | PR | open (#565 draft) | 09-21, 11-29 | Windows service / elevated receiver (UAC, lock screen) | Later hardening |
| [#128](https://github.com/feschber/lan-mouse/issues/128) | I | open | 05-06 | Windows emoji picker breaks keyboard focus | Minor |

## 8. Protocol compatibility

I found no written versioning or compatibility policy.

| Item | Type | State | Last | Summary | Relevance |
|---|---|---|---|---|---|
| [`82766cd`](https://github.com/feschber/lan-mouse/commit/82766cd) | commit | on main, not in v0.11.0 | 04-29 | Unknown/undecodable datagrams are skipped, not fatal | Both Perry peers have it |
| [`72c86c0`](https://github.com/feschber/lan-mouse/commit/72c86c0) | commit | on main | 05-04 | `Hello` carries the commit hash; soft warning only, no negotiation | Use for capability detection, or extend |
| [#559](https://github.com/feschber/lan-mouse/issues/559), [#570](https://github.com/feschber/lan-mouse/pull/570) | I, PR | open | 11-16, 12-04 | `Hello` kills a v0.11.0 listener | Run the same build on both ends |
| [#499](https://github.com/feschber/lan-mouse/issues/499) | I | open | 11-30 | Wire format proposal; maintainer wants incremental changes, handshake over magic bytes | Style for new events |

## 9. Branches and discussions

- Upstream branches include `peer-version-exchange`, `improve-connection-reliability`, `fix-scrolling` and `improve-macos-capture`, but none named for clipboard, remapping or gestures. Their contents were not inspected.
- Discussions are enabled. [#557](https://github.com/feschber/lan-mouse/discussions/557) offers a modded build with clipboard and files; [#536](https://github.com/feschber/lan-mouse/discussions/536) is cited by the maintainer for removing the client/server distinction. No gesture or remap thread appeared in the list.

## 10. Forks (limited check: 2 listings, 8 comparisons)

| Fork | Type | Ahead | Last commit | Summary | Relevance |
|---|---|---|---|---|---|
| [namorbrowneyes `seamless`](https://github.com/namorbrowneyes/lan-mouse/tree/seamless) | fork | 13, current | 11-23 | macOS/Windows: persistent links, 10054 fix, media keys, some posted Cmd sent as Ctrl | Read before hardening |
| [lanceqqe/boundtree](https://github.com/lanceqqe/boundtree) | fork | 8, current | 12-03 | Mac/Windows rebrand: clipboard (text, images, files), cert pinning, tray, auto-update | Comparable product |
| [zakyhassani](https://github.com/zakyhassani/lan-mouse-clipboard) | fork | 39 | 10-23 | Clipboard and files, incl. native Windows (macOS not evident) | Reference |
| [adikul1023 `clipboard`](https://github.com/adikul1023/lan-mouse/tree/clipboard) | fork | 61 | 09-27 | The #508 implementation (Windows/Linux) | No macOS |
| [Cklaus1/mimouse](https://github.com/Cklaus1/mimouse) | fork | 226 | 10-14 or later | Hardening: dropped `SendInput`, emulation retry, password-secret filtering | Mine for tests |
| [luminusOS/deskunion](https://github.com/luminusOS/deskunion) | fork | 121 | 11-17 | Diverged product (audio, Android); session recovery, cert pinning | Low |

No gesture support appeared in the commit subjects seen (latest 25 per compared page). RSOS-ops and UwUMouse showed no commits ahead on `main`; their other branches were not checked.

## Maintainer stance (@feschber)

- Clipboard over TCP: "having a working clipboard at the expense of an additional TCP connection is definitely worthwhile compared to no clipboard support at all." ([#508](https://github.com/feschber/lan-mouse/issues/508))
- Clipboard security: "we certainly want client side authorization. But automatically authorizing connected peers is a security nightmare." ([#508](https://github.com/feschber/lan-mouse/issues/508))
- PR size: "Please don't submit a huge PR for everything. Do the networking, the frontend stuff and each backend separately." ([#508](https://github.com/feschber/lan-mouse/issues/508))
- Clipboard should be "definitely going to be configurable via the UI" ([#327](https://github.com/feschber/lan-mouse/pull/327)), and the maintainer is "not a fan of polling the clipboard" (same PR).
- Input transforms belong in `consume()`, not backends ([#339](https://github.com/feschber/lan-mouse/pull/339)), under `[input_post_processing]` with a later `input_pre_processing` ([#347](https://github.com/feschber/lan-mouse/pull/347)).
- Remapping is welcome in principle: "maybe at some point there could be configurable keymappings as well" ([#339](https://github.com/feschber/lan-mouse/pull/339)).
- `input-emulation` and `input-capture` should stay "completely independent of lan-mouse" ([#347](https://github.com/feschber/lan-mouse/pull/347)).
- Certificate checks on outgoing connections: "still a good idea", with separate incoming and outgoing authorization ([#533](https://github.com/feschber/lan-mouse/pull/533)).
- Rejected direction: tracking cursor position on the sender ("I'm not particularly in favor of this change", [#420](https://github.com/feschber/lan-mouse/pull/420)).
- Gestures: no maintainer statement found. No "won't fix" found for any Perry feature.
- Pace: many PRs above have no maintainer response, and main has not moved since 10-25. Do not plan around upstream merging soon.

## Recommendations

Build in the fork now; offer small, separable pieces upstream afterwards.

| Perry feature | Approach | Reasons |
|---|---|---|
| Per-peer modifier remap (receiver) | **Build in fork**, reusing #483/#538 remap logic and tests, applied in `InputEmulation::consume` and keyed by certificate fingerprint as in #435. Propose per-peer receive remap upstream later | Open PRs are sender-side and global. Maintainer wants transforms in `consume()`. Remapping must cover key events, the modifier mask and release-on-leave consistently |
| Per-peer scroll inversion (V/H) | **Build in fork** with the `[input_post_processing]` naming from #471, split into two axes, per peer like #435. Share the settings structure with the remap | #471 is global, single-flag and conflicting; #435 is closed and sits on a large stack, so copy the design rather than the branch |
| Gestures | **Fork-only** first. Add new `ProtoEvent` types, map to shortcuts on the receiver, advertise support through `Hello` or a new capability event | No prior work. New events are skipped by current-main peers. macOS gesture capture is new territory and needs its own spike |
| Text clipboard | **Build from #555's clipboard commit** (`src/share/`), trimmed to text, disabled by default. Review before adopting. Follow #508: TCP is fine, mutual fingerprint authorization required. Do not start a fifth upstream PR; comment on #555/#508 if we contribute | Already native, macOS/Windows tested, authenticated, with echo and password filtering. Unreviewed, 3,000 lines with other changes |
| Release held keys/buttons | **Cherry-pick** #572, #516 (or the first #555 commit) and the Windows-channel part of #523 | Confirmed gaps; small; already proposed upstream, so no new PR needed |
| Reconnect after sleep/wake | **Build on #562**, then test real sleep/wake both ways and the Windows 10054 case (#262, `seamless` fork) | #562 covers retry and re-resolve but was not tested for sleep; its CI failures are attributed by its author to the Nix runner |
| GTK-less builds | **Nothing to build.** Use `--no-default-features` | Optional feature already exists |

**Also decide:** outgoing connections do not verify the peer certificate ([#533](https://github.com/feschber/lan-mouse/pull/533), open). With clipboard sync this becomes a real exposure, so include #533 or equivalent before enabling clipboard.
