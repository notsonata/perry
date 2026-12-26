# ADR 0009: Finding a device whose address has changed

- **Status:** Accepted (2026-12-26). On the real network, the PC answered 20 of 20 broadcast questions from the Mac in 9 to 23 ms. Not yet tried: the other direction, and a whole connection to a device with another address.
- **Context:** A client is reached at the addresses the user typed. Routers hand out other ones from time to time, and then the devices lost each other until somebody corrected the address. ADR 0006 made the certificate fingerprint the identity of a device, so it can be recognized wherever it is.

## Decision

1. **Search only when needed.** If a known device does not answer at its addresses within 300 ms, it is searched for while these are still being tried. Nothing is announced or searched for in the background.
2. **Ask by broadcast, at the port the device listens on** (UDP 4242). It is the port that has to be open anyway, so there is no other one to allow. mDNS would need port 5353, announce the device to everyone, and need a new permission or firewall rule. Trying every address of the network looks like an attack.
3. **The question does not say who is looked for**, except to those who know the fingerprint, and only that device answers. The answer is shorter than the question. The format is in `src/search.rs`.
4. **An answer proves nothing.** Who is at the address has to show exactly the wanted certificate. Another one is refused, also if it is approved, and is not shown to the user for approval.
5. **An approved device that connects from a new address** is remembered there. That also works across networks, where broadcasts do not get.
6. **The wanted device comes first.** If another approved device has got its address, that one is only used if the search finds nothing. This changes decision 5 of ADR 0006, by which whoever answered was the client: input could have gone to the wrong computer.
7. **The found address is not saved.** What the user typed stays as it is. The last found address is used until Perry ends, and found again after that, in about half a second.

## Consequences

- A firewall rule for that port must allow the local network and not just one address, or a device with a new address is kept out (`-RemoteAddress LocalSubnet` on Windows).
- Both devices need this version to find each other by searching. An older one does not answer, and nothing else changes.
- The search does not leave the local network, and networks that keep their devices apart (guest Wi-Fi) block it. Decision 5 and typed addresses still work there.
- A device that was never connected has no known fingerprint, so its address has to be right the first time.
- The first connection after a device got a new certificate takes about three seconds longer.
- `listen` of `webrtc-dtls` is replaced by a version of our own in `src/search.rs` that lets the questions through.
- New dependency: `if-addrs`, for the broadcast addresses. What `webrtc-util` offers has no network masks on Windows.
