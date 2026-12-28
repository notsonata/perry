# ADR 0011: How a microphone is used on another device

- **Status:** Accepted (2026-12-26). Confirmed by the user on both machines on 2026-12-27. Changed by [ADR 0015](0015-every-direction.md) on 2026-12-29: Perry has virtual microphones of its own (instead of 6 and 7, which now are for computers without them), and several devices can share one (instead of 1 and what was left out).
- **Asked for:** "microphone, camera, speakers" (2026-12-16), "ok proceed with mic next" (2026-12-26).
- **Context:** [ADR 0007](0007-sound-camera-files.md) set the rules for consent, and which virtual microphones to use. [ADR 0010](0010-sound.md) has the helper, the connection and the format of the sound, which this uses as well.

## Decision

1. **Offered where it is, to one device.** "This Mac, shared with" under Microphones on the page Audio & camera, "No one" at first. "Share audio" has to be on at both ends. The other device can only say that it does not want the microphone any more, which sets this back; it can never turn it on. (Since 2026-12-29 it decides that for itself and can change its mind, see [ADR 0015](0015-every-direction.md).)
2. **The real microphone is only open while a program there listens** to the virtual one. So it does not have to be turned on and off for each call, the light of the system shows when somebody can hear, and programs that only play do not count.
   - On the Mac: a process with a running input on BlackHole, from the process objects of Core Audio.
   - On Windows: an active session of the virtual microphone's recording side. It appears within about 60 ms and ends within 80.
3. **Visible at both ends** while it is on: the system's own sign where the microphone is, and Perry's menu and Audio page on both.
4. **It ends** when the program stops, when the choice is taken back at either end, on a disconnect, and when the machine with the microphone is locked. After a lock it stays off until the program there listens anew, also when the connection was lost meanwhile (since 2026-12-27).
5. **After a short disconnect it goes on by itself** if the program still listens. ADR 0007 said that a microphone never starts again silently. A call would otherwise stay mute after each hiccup of the Wi-Fi, the choice was made at the machine with the microphone, and both show that it is on.
6. **The virtual microphone:** BlackHole 2ch on the Mac; on Windows VB-CABLE if it is installed, otherwise the one that Steam brings. Perry installs neither, and says what is missing. If it is chosen as the output of the computer, everything played there would be heard as well, so Perry refuses that and says so.
7. **Steam's driver needs its own way.** It passes on bytes without converting them, and takes one part per tick of about 15 ms: exclusive mode, 44.1 kHz, mono, 32-bit integers, and parts of 20 ms. With 10 ms, which is usual, a third is missing; in shared mode it is an octave too low. With 20 ms six runs in a row were right on the PC, 10 to 27 ms late. With two programs listening at once it had a few short gaps. A program that listens in shared mode with a buffer of 20 ms or less loses a small piece (about 1 ms) once or twice a second, however Perry plays; with 100 ms, or in exclusive mode, it does not. For about a second after a program begins to listen there are tiny gaps.
8. **The same packets as the sound,** with another kind (`0x02`), and the same player, so the delay adapts in the same way. What there is to say (offered, listening, unwanted, which virtual microphone) are single bytes on the stream that already carries the outputs. Older versions skip them, so the version stays 2.
9. **The microphone that is chosen in the system's settings** is used, following it when it changes. If that is a virtual one, the first real one is taken, so that nothing goes round in circles.

## Left out

- Echo cancelling: with speakers on, the other side hears itself. Headphones help, and calling programs have their own.
- Several devices with the same microphone at once, and several microphones at once.
