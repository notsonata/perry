# ADR 0013: How the Mac's camera is used on the PC

- **Status:** Accepted (2026-12-27). Not yet tried with the real camera.
- **Asked for:** "microphone, camera, speakers" (2026-12-16), "proceed with camera sharing next" (2026-12-27).
- **Context:** [ADR 0007](0007-sound-camera-files.md) decided on hardware H.264, a virtual camera of our own on Windows and only the direction Mac → PC, and set the rules for consent. [ADR 0010](0010-sound.md) has the helper and the connection, [ADR 0011](0011-microphones.md) the way a microphone is offered. The camera follows both.

## Decision

1. **Offered on the Mac, to one device.** "This Mac, shared with" under Camera on the page Audio & camera, "No one" at first. It does not need "Share audio". The PC can only say that it does not want the camera any more, which sets this back. (Since 2026-12-29 it decides that for itself and can change its mind, see [ADR 0015](0015-every-direction.md).)
2. **The real camera is only on while a program on the PC uses the virtual one.** The green light of the Mac shows when somebody can see. Both machines show it in Perry's menu and on the page Audio & camera.
3. **It ends** when the program stops, when the choice is taken back at either end, on a disconnect, and when the Mac is locked. After a lock it stays off until the program starts the camera anew, also when the connection was lost meanwhile. After a short disconnect it goes on by itself, like a microphone.
4. **A virtual camera of our own on the PC,** "Perry Camera": the crate `perry-camera`, a library that the camera services of Windows load (`MFCreateVirtualCamera`, from Windows 11 on). It is installed from the page Audio & camera, with one approval by an administrator, and that is the consent of the PC. It does not have to be signed. Programs see it only while a device offers its camera, and for two minutes after the connection to it is lost, so that a call does not lose its camera at every hiccup.
5. **The library does as little as possible,** as it runs in services of Windows: it shows pictures that Perry's helper has decoded, or a still picture while there are none. It gets them over a named pipe that only the user and the two service accounts can open. It asks for one of two sizes and reads exactly that many bytes. It has no network, no decoder and no settings.
6. **Two sizes,** 1280×720 and 1920×1080, 30 pictures a second, NV12. Windows itself converts them for programs that want YUY2 or use DirectShow. The Mac's camera takes the size that the program on the PC has chosen.
7. **H.264 by the hardware of the Mac,** without pictures that depend on later ones. Decoded in the helper by Media Foundation.
8. **One QUIC stream for each picture,** after the sound in priority. Streams are sent again when a part is lost, and a late one does not hold up the others on the way. The receiver puts them in order. If one is missing for a second it asks for a whole picture; there are no whole pictures at fixed intervals.
9. **The bit rate follows the network:** it starts at 5 Mbit/s (720p) or 9 (1080p). While four pictures are under way no further one is encoded, and the rate goes down; it goes up again after five good seconds.
10. **What there is to say** (offered, locked, wanted in which size, unwanted, a whole picture is needed, state of the virtual camera) are single bytes on the stream that already carries the outputs. Older versions skip them, so the version stays 2.

## Left out

- ~~The camera of the PC on the Mac~~ and ~~the camera on several devices at once~~: both since [ADR 0015](0015-every-direction.md), 2026-12-29.
- Choosing among several cameras of the Mac: the one that macOS prefers is used.
- Windows 10, which has no virtual cameras. Perry says so there.

## Risks

- A fault in the library ends the camera services of Windows until they start again, which they do by themselves. It is therefore small, and tested without Perry (`perry-camera/src/tests.rs`, `scripts/windows/check-camera.mjs`).
- Pictures and sound share a connection and its congestion window. If the sound suffers while the camera is on, the camera gets a connection of its own.
- The library does not check whose pipe it reads. Windows lets nobody else open Perry's, but if Perry crashes while a program uses the camera, another user who is logged in at the same time could show it other pictures until Windows removes the camera. Nothing of the Mac or the PC can be seen that way.
