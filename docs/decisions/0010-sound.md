# ADR 0010: How sound gets from one device to the other

- **Status:** Accepted (2026-12-26). In work: PC → Mac first.
- **Context:** [ADR 0007](0007-sound-camera-files.md) decided that sound is the first of the "other peripherals", in a helper and over a connection of its own. This says how.

## Decision

1. **A helper `perry --media`,** run by the app while a switch for sound is on, like `perry --files`. Its port is announced over the input connection (`0xF4`, otherwise like the file helper's `0xF3`), and it has a QUIC connection of its own, marked as voice traffic on the Wi-Fi. While it is ready, the service keeps the known devices connected by itself, so that sound does not wait until the pointer has gone there; a device that is away is tried every 5 to 60 seconds.
2. **Two switches for each device, both off at first:** on the device that is heard, "Play this computer's sound on …", and on the one that plays it, "Play sound from …". The app keeps them, by the device's fingerprint. Both helpers tell each other what is switched on, and nothing is captured unless both are.
3. **Uncompressed:** 48 kHz, stereo, 16 bits, in QUIC datagrams of 5 ms. That is 1.6 Mbit/s, which any network here has, and saves a codec, its delay and a dependency. Nothing is sent again: it would be too late.
4. **Silence is not sent.** After a second of it the stream ends, and the next sound begins a new one. The other device then closes its output a little later, so that it can go to sleep.
5. **The delay adapts to the network.** The receiver knows how late the slowest packet of the last 20 s was in comparison with the fastest, and plays that much later, plus a small reserve. It gets there by playing at most 0.5% faster or slower, which also makes up for the difference between the two clocks. In silence it drops what is too much at once. Lost packets are filled with the sound before them, fading out.
6. **Windows is recorded with process loopback,** leaving out the helper's own processes. So nothing that is played for the other device is sent back, and it does not matter which device is the default. The Mac plays through the default output unit, which follows the default device.
7. **It goes on while the screen is locked,** unlike a microphone: it is what would be heard in the room anyway.
8. **The speakers of the PC are not turned off.** Whoever wants to hear it only on the Mac mutes the PC.

## Left out

Sound of single programs, choosing the device, a volume for each device: the volume of the Mac counts.
