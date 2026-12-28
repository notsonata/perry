# ADR 0010: How sound gets from one device to the other

- **Status:** Accepted (2026-12-26), and changed the same day: at first only the PC could be heard on the Mac. Not yet tried on the real machines.
- **Asked for:** "play sound from any device to any other device. once sound is enabled we can configure in the settings, and it just either adds a quick swap output device toggle on perry, or an option to send sound everywhere."
- **Context:** [ADR 0007](0007-sound-camera-files.md) decided that sound is the first of the "other peripherals", in a helper and over a connection of its own. This says how.

## Decision

1. **A helper `perry --media`,** run by the app while sound is shared, like `perry --files`. Its port is announced over the input connection (`0xF4`, otherwise like the file helper's `0xF3`), and it has a QUIC connection of its own, marked as voice traffic on the Wi-Fi. While it is ready, the service keeps the known devices connected by itself, so that sound does not wait until the pointer has gone there; a device that is away is tried every 5 to 60 seconds.
2. **One switch for each device, "Share audio", off at first** (called "Share sound" until the microphones came). Where it is on, the sound of the device may be played on the others that share sound, and theirs there. This takes the place of the switches for each pair of devices of ADR 0007: a device has to be allowed at any rate, and can then use the mouse and keyboard, which is more. A microphone also has to be offered: [ADR 0011](0011-microphones.md).
3. **Each device has an output for its sound:** itself, one other device, or everywhere. While the other one is not connected, the sound stays where it is. The output is chosen in Perry's settings, for this device and for each connected one, or in its menu for all of them at once. The helpers tell each other the output and ask for another one over a stream of the connection (version 2 of it); the app of the device the sound comes from keeps it.
4. **Uncompressed:** 48 kHz, stereo, 16 bits, in QUIC datagrams of 5 ms. That is 1.6 Mbit/s, which any network here has, and saves a codec, its delay and a dependency. Nothing is sent again: it would be too late.
5. **Silence is not sent.** After a second of it the stream ends, and the next sound begins a new one. The other device then closes its output a little later, so that it can go to sleep.
6. **The delay adapts to the network.** The receiver knows how late the slowest packet of the last 20 s was in comparison with the fastest, and plays that much later, plus a small reserve. It gets there by playing at most 0.5% faster or slower, which also makes up for the difference between the two clocks. In silence it drops what is too much at once. Lost packets are filled with the sound before them, fading out.
7. **Windows is recorded with process loopback,** leaving out the helper's own processes, and plays with shared WASAPI. **The Mac is recorded with a process tap** (macOS 14.4), leaving out the helper, through an aggregate device with nothing else in it, and plays through the default output unit. So nothing that is played for another device is sent back, and playing and recording follow the default device. macOS asks for "System Audio Recording" once, and shows a dot in the menu bar while the sound is recorded.
8. **"Only there" is quiet here.** On the Mac the tap itself silences the other programs, and ends with the helper, also when that crashes. Windows has nothing like it, so the default device is muted, which is written down before and undone at the next start if Perry ends at a bad moment. If the user turns the speakers on again, or had muted them, that stays. A PC that plays the sound of another device is not muted meanwhile, as that would be silent as well.
9. **It goes on while the screen is locked,** unlike a microphone: it is what would be heard in the room anyway.

## Left out

- Sound of single programs, and a volume for each device: the volume of the one that plays counts.
- Echo: with "everywhere", two devices in one room are a few hundredths of a second apart.
