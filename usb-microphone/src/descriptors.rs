//! What the device says about itself.
//!
//! USB Audio Class 1.0 instead of 2.0: Windows has had a driver for it since Windows 98, and
//! this very shape (full speed, one rate, one packet per millisecond) is known to work through
//! usbip-win2. 2.0 has nothing that 48 kHz and 16 bits would need, and wants a clock to be
//! described and asked for as well.
//!
//! "USB" below is the USB 2.0 specification, "Audio" is Audio Devices 1.0, "Formats" is Audio
//! Data Formats 1.0, "Terminals" is Terminal Types 1.0.

use crate::{FRAME_BYTES, FRAMES, PACKET, RATE};

/// what systems call it
pub const PRODUCT: &str = "Perry Microphone";
pub const MANUFACTURER: &str = "Perry";
/// It is the same one wherever it is plugged in, so that the system remembers what the user
/// has set for it.
pub const SERIAL: &str = "PERRYMICROPHONE1";

/// That of <https://pid.codes>, which gives product ids to open-source projects.
pub const VENDOR_ID: u16 = 0x1209;
/// "PE". Nobody else has it there. Drivers are chosen by the class, never by this.
pub const PRODUCT_ID: u16 = 0x5045;
/// 1.00
pub const VERSION: u16 = 0x0100;

pub const CONTROL: u8 = 0;
pub const STREAMING: u8 = 1;
/// the one that sends the sound: number 1, towards the computer
pub const ENDPOINT: u8 = 0x81;

const MICROPHONE: u8 = 1;
pub const FEATURES: u8 = 2;
const TO_USB: u8 = 3;

const RATE_BYTES: [u8; 4] = RATE.to_le_bytes();
const PACKET_BYTES: [u8; 2] = (PACKET as u16).to_le_bytes();

#[rustfmt::skip]
pub const DEVICE: [u8; 18] = [
    18, 1,        // USB 9.6.1, DEVICE
    0x00, 0x02,   // USB 2.00
    0, 0, 0,      // the interfaces say what they are
    64,           // largest packet of endpoint 0
    VENDOR_ID.to_le_bytes()[0], VENDOR_ID.to_le_bytes()[1],
    PRODUCT_ID.to_le_bytes()[0], PRODUCT_ID.to_le_bytes()[1],
    VERSION.to_le_bytes()[0], VERSION.to_le_bytes()[1],
    1, 2, 3,      // texts: manufacturer, product, serial number
    1,            // configurations
];

const CONTROL_LEN: u8 = 9 + 12 + 10 + 9;
const LEN: usize = 9 + 9 + CONTROL_LEN as usize + 9 + 9 + 7 + 11 + 9 + 7;

#[rustfmt::skip]
pub const CONFIGURATION: [u8; LEN] = [
    // USB 9.6.3: 2 interfaces, configuration 1, powered by the bus, 100 mA
    9, 2, LEN as u8, 0, 2, 1, 0, 0x80, 50,

    // USB 9.6.5: interface 0, no endpoints, AUDIO, AUDIOCONTROL
    9, 4, CONTROL, 0, 0, 1, 1, 0, 0,
    // Audio 4.3.2, HEADER: 1.00, length of this part, 1 streaming interface
    9, 0x24, 1, 0x00, 0x01, CONTROL_LEN, 0, 1, STREAMING,
    // Audio 4.3.2.1, INPUT_TERMINAL: a microphone (Terminals 2.2), left and right
    12, 0x24, 2, MICROPHONE, 0x01, 0x02, 0, 2, 0x03, 0x00, 0, 0,
    // Audio 4.3.2.5, FEATURE_UNIT: mute and volume for both channels at once
    10, 0x24, 6, FEATURES, MICROPHONE, 1, 0x03, 0, 0, 0,
    // Audio 4.3.2.2, OUTPUT_TERMINAL: USB streaming (Terminals 2.1)
    9, 0x24, 3, TO_USB, 0x01, 0x01, 0, FEATURES, 0,

    // USB 9.6.5: interface 1, AUDIO, AUDIOSTREAMING. 0 is silent, 1 has the endpoint
    9, 4, STREAMING, 0, 0, 1, 2, 0, 0,
    9, 4, STREAMING, 1, 1, 1, 2, 0, 0,
    // Audio 4.5.2, AS_GENERAL: from that terminal, a delay of 1 ms, PCM (Formats A.1.1)
    7, 0x24, 1, TO_USB, 1, 0x01, 0x00,
    // Formats 2.2.5, FORMAT_TYPE I: 2 channels of 2 bytes, 16 bits, 1 rate
    11, 0x24, 2, 1, 2, (FRAME_BYTES / 2) as u8, 16, 1, RATE_BYTES[0], RATE_BYTES[1], RATE_BYTES[2],
    // Audio 4.6.1.1: isochronous, synchronous, one packet per millisecond
    9, 5, ENDPOINT, 0x0d, PACKET_BYTES[0], PACKET_BYTES[1], 1, 0, 0,
    // Audio 4.6.1.2, EP_GENERAL: nothing about it can be changed
    7, 0x25, 1, 0, 0, 0, 0,
];

// lengths that are written as one byte
const _: () = assert!(LEN < 256 && FRAMES == 48);

/// USB 9.6.7. `None`: there is no such text.
pub fn text(index: u8) -> Option<Vec<u8>> {
    let text = match index {
        // which languages there are: English
        0 => return Some(vec![4, 3, 0x09, 0x04]),
        1 => MANUFACTURER,
        2 => PRODUCT,
        3 => SERIAL,
        _ => return None,
    };
    let mut all = vec![0, 3];
    all.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
    all[0] = all.len() as u8;
    Some(all)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// one descriptor after the other
    fn parts(mut all: &[u8]) -> Vec<&[u8]> {
        let mut parts = Vec::new();
        while !all.is_empty() {
            let (part, rest) = all.split_at(all[0].into());
            assert!(part.len() >= 2);
            parts.push(part);
            all = rest;
        }
        parts
    }

    fn number(bytes: &[u8]) -> usize {
        bytes.iter().rev().fold(0, |n, b| n << 8 | usize::from(*b))
    }

    #[test]
    fn the_device_is_described_as_usb_asks_for() {
        let d = DEVICE;
        assert_eq!((usize::from(d[0]), d[1]), (d.len(), 1), "bLength, DEVICE");
        assert_eq!(number(&d[2..4]), 0x0200, "bcdUSB");
        assert_eq!(d[4..7], [0; 3], "class: each interface has its own");
        assert!([8, 16, 32, 64].contains(&d[7]), "bMaxPacketSize0");
        assert_eq!(number(&d[8..10]), VENDOR_ID.into());
        assert_eq!(number(&d[10..12]), PRODUCT_ID.into());
        assert_eq!(number(&d[12..14]), VERSION.into(), "bcdDevice");
        for index in &d[14..17] {
            assert!(text(*index).is_some(), "text {index}");
        }
        assert_eq!(d[17], 1, "bNumConfigurations");
    }

    #[test]
    fn each_field_is_what_the_audio_class_asks_for() {
        let parts = parts(&CONFIGURATION);
        let [
            configuration,
            control,
            header,
            input,
            features,
            output,
            silent,
            active,
            general,
            format,
            endpoint,
            sound,
        ] = parts[..]
        else {
            panic!("{} parts", parts.len());
        };

        assert_eq!((configuration.len(), configuration[1]), (9, 2));
        assert_eq!(number(&configuration[2..4]), CONFIGURATION.len());
        assert_eq!(configuration[4], 2, "bNumInterfaces");
        assert_ne!(configuration[5], 0, "0 means that it is not configured");
        assert_eq!(configuration[7] & 0x9f, 0x80, "a bit that is always set");
        assert!(configuration[8] <= 250, "500 mA at most");

        // bInterfaceNumber, bAlternateSetting, bNumEndpoints, AUDIO, subclass, no protocol
        assert_eq!((control.len(), control[1]), (9, 4));
        assert_eq!(control[2..8], [CONTROL, 0, 0, 1, 1, 0]);

        // table 4-2
        assert_eq!((header.len(), header[1], header[2]), (8 + 1, 0x24, 1));
        assert_eq!(number(&header[3..5]), 0x0100, "bcdADC");
        let all = [header, input, features, output].map(<[u8]>::len);
        assert_eq!(number(&header[5..7]), all.iter().sum::<usize>());
        assert_eq!(header[7..], [1, STREAMING], "bInCollection, baInterfaceNr");

        // table 4-3
        assert_eq!((input.len(), input[1], input[2]), (12, 0x24, 2));
        assert_eq!(number(&input[4..6]), 0x0201, "wTerminalType: microphone");
        assert_eq!(input[6], 0, "bAssocTerminal: it plays nothing");
        let channels = input[7];
        assert_eq!(number(&input[8..10]).count_ones(), channels.into());

        // table 4-7: one set of controls for the whole, and one for each channel
        let size = usize::from(features[5]);
        assert_eq!(features.len(), 7 + (usize::from(channels) + 1) * size);
        assert_eq!((features[1], features[2]), (0x24, 6));
        assert_eq!(features[4], input[3], "bSourceID");
        assert_eq!(features[6], 0b11, "mute, volume");
        assert_eq!(features[7..9], [0, 0]);

        // table 4-4
        assert_eq!((output.len(), output[1], output[2]), (9, 0x24, 3));
        assert_eq!(number(&output[4..6]), 0x0101, "wTerminalType: USB");
        assert_eq!(output[7], features[3], "bSourceID");
        let mut ids = [input[3], features[3], output[3]];
        ids.sort_unstable();
        assert!(ids[0] > 0 && ids[0] < ids[1] && ids[1] < ids[2]);

        assert_eq!((silent.len(), silent[1]), (9, 4));
        assert_eq!(silent[2..8], [STREAMING, 0, 0, 1, 2, 0]);
        assert_eq!((active.len(), active[1]), (9, 4));
        assert_eq!(active[2..8], [STREAMING, 1, 1, 1, 2, 0]);

        // table 4-19
        assert_eq!((general.len(), general[1], general[2]), (7, 0x24, 1));
        assert_eq!(general[3], output[3], "bTerminalLink");
        assert_eq!(number(&general[5..7]), 1, "wFormatTag: PCM");

        // Formats, table 2-1
        assert_eq!((format[1], format[2], format[3]), (0x24, 2, 1));
        assert_eq!(format[4], channels, "bNrChannels");
        assert_eq!(usize::from(format[4] * format[5]), FRAME_BYTES);
        assert_eq!(format[6], 16, "bBitResolution");
        assert_eq!(format.len(), 8 + 3 * usize::from(format[7]));
        let rate = number(&format[8..11]);
        assert_eq!(rate, RATE as usize);

        // table 4-20
        assert_eq!((endpoint.len(), endpoint[1]), (9, 5));
        assert_eq!(endpoint[2] & 0x80, 0x80, "towards the computer");
        assert_eq!(endpoint[3], 0b1101, "synchronous, isochronous");
        let packet = number(&endpoint[4..6]);
        assert_eq!(packet, rate / 1000 * FRAME_BYTES);
        assert!(packet <= 1023, "all that full speed allows");
        assert_eq!(
            endpoint[6..],
            [1, 0, 0],
            "bInterval, bRefresh, bSynchAddress"
        );

        // table 4-21
        assert_eq!(sound, [7, 0x25, 1, 0, 0, 0, 0]);
    }

    /// Those that the microphone of airhand-dock (MIT) sends with two channels. It records
    /// without a fault through usbip-win2 0.9.8.1.
    #[test]
    fn they_are_those_of_a_microphone_that_is_known_to_work() {
        #[rustfmt::skip]
        let known = [
            9, 2, 110, 0, 2, 1, 0, 0x80, 50,
            9, 4, 0, 0, 0, 1, 1, 0, 0,
            9, 0x24, 1, 0x00, 0x01, 40, 0, 1, 1,
            12, 0x24, 2, 1, 0x01, 0x02, 0, 2, 0x03, 0x00, 0, 0,
            10, 0x24, 6, 2, 1, 1, 0x03, 0, 0, 0,
            9, 0x24, 3, 3, 0x01, 0x01, 0, 2, 0,
            9, 4, 1, 0, 0, 1, 2, 0, 0,
            9, 4, 1, 1, 1, 1, 2, 0, 0,
            7, 0x24, 1, 3, 1, 0x01, 0x00,
            11, 0x24, 2, 1, 2, 2, 16, 1, 0x80, 0xbb, 0x00,
            9, 5, 0x81, 0x0d, 192, 0, 1, 0, 0,
            7, 0x25, 1, 0, 0, 0, 0,
        ];
        assert_eq!(CONFIGURATION, known);
    }

    #[test]
    fn texts_are_utf_16_with_their_length() {
        let product = text(2).unwrap();
        assert_eq!(product[..4], [34, 3, b'P', 0]);
        assert_eq!(product.len(), 2 + 2 * PRODUCT.len());
        assert_eq!(text(4), None);
        // Windows asks for this one, and takes a refusal as "nothing special"
        assert_eq!(text(0xee), None);
        assert!(SERIAL.bytes().all(|b| b.is_ascii_alphanumeric()));
    }
}
