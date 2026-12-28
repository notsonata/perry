# ADR 0015: Microphones and cameras in every direction, with own drivers

- **Status:** Accepted (2026-12-29). Not yet tried with the installed drivers.
- **Asked for:** "put [the camera] in its own thing on the sidebar", "we need our own drivers", without Steam or BlackHole, and "everything needs to be in a 2 way or a multi-way direction" (2026-12-29).
- **Context:** Microphones needed programs of others ([ADR 0011](0011-microphones.md)), the camera only went from the Mac to the PC ([ADR 0013](0013-camera.md)), and two Windows machines could not connect their helpers at all ([ADR 0008](0008-dragging-files.md)).

## Decision

1. **Camera is a page of its own,** beside Audio and Mouse & keyboard. Both pages are made of the same rows: what this computer offers and to whom, what it uses of others, and what is installed for it.
2. **Offered to no one, one device, or all of them,** and several can use it at the same time. A camera makes one picture and is encoded once for each device, in the size and at the rate that fits it. A computer uses one microphone and one camera of others at a time. If more are offered, the user chooses. "Stop using" is a choice of the computer that uses it, which keeps it and offers "Use" from then on; what the other one offers stays as it is.
3. **The microphone on Windows is a USB device made of software.** A kernel driver of our own would need an EV certificate and a company account at Microsoft. Instead the crate `usb-microphone` plays the part of a USB microphone (USB Audio 1.0, 48 kHz, 16 bit, stereo) over USB/IP, and [usbip-win2](https://github.com/vadimgrn/usbip-win2) (BSD-2-Clause, signed) plugs it in. Windows brings the driver for the sound. Programs see "Microphone (Perry Microphone)".
   - It is only plugged in while audio is shared and a device is there, and for two minutes after.
   - The server listens on 127.0.0.1 while it plugs in, takes one connection, and only the one that the kernel makes to a name that was drawn at random.
   - It is on when the program has started the stream and still asks for it, looked at every 300 ms.
   - It is installed with "Install…" on the page Audio, with one approval: version 0.9.8.1 only, checked by its SHA-256 before and after it is copied to where only administrators can write. USB devices behind USB 3 hubs stop for a moment, and the computer has to be restarted once.
   - Another version that is there already is left alone, and removed is only what Perry has installed and nobody else uses.
4. **The microphone on the Mac is a plug-in for Core Audio** (`perry-microphone`), "Perry Microphone", signed with the same certificate as the app. It is a device to record from, and a hidden one that Perry plays into. It is installed with "Install…", with one approval; Core Audio starts anew then, so all sound stops for a moment. The microphone that was chosen before stays chosen.
5. **BlackHole, VB-CABLE and Steam's microphone still work** where Perry's own is not installed.
6. **The camera of another device on a Mac goes through the virtual camera of OBS.** macOS only loads camera extensions of makers with a paid account at Apple. The user decided on 2026-12-29: OBS's for now, an own one if there is an account one day. OBS has to be installed and its extension allowed; it does not have to run, and must not, as both would write into the same camera.
   - Only the system knows whether a program uses it, and counts Perry as one. So Perry stops for a moment every four seconds and looks whether the camera still runs. The other camera is off about five seconds after the program ends. If the program was there before Perry could try out how fast the system answers, a slow system looks just like that program. Then Perry stops for up to two seconds after 1, 3, 7 and 15 minutes and then every 10 minutes, and on a slow system the other camera is off with the next of these stops. What was found out is kept as long as the media helper runs, and forgotten after an error.
   - A Mac never shares a virtual camera, its own picture would go round in circles.
7. **The camera of Windows** is read with Media Foundation and encoded by the graphics card, or by the encoder of Windows where there is none. Virtual cameras are left out, too.
8. **Two Windows machines** connect their helpers as well, for sound, microphones, cameras and files. One of them needs a firewall rule for `perry.exe` (UDP, only from the local network). It is made together with something that is approved anyway: the first setup, or "Install…" for the microphone. An update never asks for it. Where it is missing and something is shared, "Connect to other PCs" on the page General makes it, with one approval. Without the rule everything between a Mac and Windows works as before.

## Left out

- An own camera extension on the Mac, see 6.
- Windows on ARM: Perry is not built for it.
- Windows 10 has no virtual cameras; it can share its own.

## Risks

- **usbip-win2 lets every program on the PC plug USB devices in and out.** Another one could unplug Perry's microphone, or show a false one. It cannot hear or feed Perry's.
- **Windows may choose the new microphone by itself.** A program that listens to the usual one would then turn on the microphone of another device. Both show that it is on.
- **macOS 27 may refuse a plug-in without an Apple account.** Perry says so, and it can be removed again.
- **The page that opens in System Settings** has no documented address and may change.
- The USB number 1209:5045 has to be registered at [pid.codes](https://pid.codes) before a release.
