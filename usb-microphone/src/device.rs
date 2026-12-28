//! What the device answers on endpoint 0, and what it was told to do.

use crate::descriptors::{self, CONFIGURATION, CONTROL, DEVICE, ENDPOINT, FEATURES, STREAMING};

// USB 9.4
const GET_STATUS: u8 = 0;
const CLEAR_FEATURE: u8 = 1;
const SET_FEATURE: u8 = 3;
const SET_ADDRESS: u8 = 5;
const GET_DESCRIPTOR: u8 = 6;
const GET_CONFIGURATION: u8 = 8;
const SET_CONFIGURATION: u8 = 9;
const GET_INTERFACE: u8 = 10;
const SET_INTERFACE: u8 = 11;
/// what a driver tells the port of a hub to reset what is plugged in there
const PORT_RESET: u16 = 4;

// Audio A.9 and A.10
const SET_CUR: u8 = 0x01;
const GET_CUR: u8 = 0x81;
const GET_MIN: u8 = 0x82;
const GET_MAX: u8 = 0x83;
const GET_RES: u8 = 0x84;
const MUTE: u8 = 1;
const VOLUME: u8 = 2;

/// in 1/256 dB
const QUIETEST: i16 = -48 * 256;
const LOUDEST: i16 = 0;
const STEP: i16 = 256;
/// means "nothing at all"
const SILENCE: i16 = i16::MIN;

/// The device does not know this request, or not like this.
#[derive(Debug, PartialEq)]
pub struct Stall;

#[derive(Debug, PartialEq)]
pub struct Device {
    configuration: u8,
    /// it was asked to send sound
    streaming: bool,
    halted: bool,
    muted: bool,
    volume: i16,
}

impl Device {
    pub fn new() -> Self {
        Self {
            configuration: 0,
            streaming: false,
            halted: false,
            muted: false,
            volume: LOUDEST,
        }
    }

    pub fn is_streaming(&self) -> bool {
        self.streaming && !self.halted
    }

    /// what the sound is multiplied with
    pub fn gain(&self) -> f32 {
        if self.muted || self.volume == SILENCE {
            return 0.;
        }
        10_f32.powf(f32::from(self.volume) / 256. / 20.)
    }

    /// `data`: what comes with it. Returns what is answered, which may be more than was asked
    /// for.
    pub fn control(&mut self, setup: [u8; 8], data: &[u8]) -> Result<Vec<u8>, Stall> {
        let [
            kind,
            request,
            value_low,
            value_high,
            index_low,
            index_high,
            ..,
        ] = setup;
        let value = u16::from_le_bytes([value_low, value_high]);
        let index = u16::from_le_bytes([index_low, index_high]);
        let nothing = Ok(Vec::new());
        match (kind, request) {
            // it is powered by the bus, and does not wake the computer
            (0x80, GET_STATUS) => Ok(vec![0, 0]),
            (0x81, GET_STATUS) if index_low <= STREAMING => Ok(vec![0, 0]),
            (0x82, GET_STATUS) if index == ENDPOINT.into() => Ok(vec![self.halted.into(), 0]),
            (0x82, GET_STATUS) if index_low & 0x7f == 0 => Ok(vec![0, 0]),
            (0x02, CLEAR_FEATURE | SET_FEATURE) if value == 0 => {
                if index == ENDPOINT.into() {
                    self.halted = request == SET_FEATURE;
                }
                nothing
            }
            (0x00, SET_ADDRESS) => nothing,
            (0x80, GET_DESCRIPTOR) => match (value_high, value_low) {
                (1, 0) => Ok(DEVICE.to_vec()),
                (2, 0) => Ok(CONFIGURATION.to_vec()),
                (3, index) => descriptors::text(index).ok_or(Stall),
                // also for the one that only devices of high speed have
                _ => Err(Stall),
            },
            (0x80, GET_CONFIGURATION) => Ok(vec![self.configuration]),
            (0x00, SET_CONFIGURATION) if value <= 1 => {
                self.configuration = value_low;
                self.streaming = false;
                self.halted = false;
                nothing
            }
            (0x81, GET_INTERFACE) => match index_low {
                CONTROL => Ok(vec![0]),
                STREAMING => Ok(vec![self.streaming.into()]),
                _ => Err(Stall),
            },
            (0x01, SET_INTERFACE) => match (index_low, value) {
                (CONTROL, 0) => nothing,
                (STREAMING, 0 | 1) if self.configuration == 1 => {
                    self.streaming = value == 1;
                    self.halted = false;
                    nothing
                }
                _ => Err(Stall),
            },
            (0x23, SET_FEATURE) if value == PORT_RESET => {
                *self = Self {
                    muted: self.muted,
                    volume: self.volume,
                    ..Self::new()
                };
                nothing
            }
            // the low byte is the channel, of which 0 is for all
            (0x21 | 0xa1, _)
                if (index_low, index_high, value_low) == (CONTROL, FEATURES, 0)
                    && (kind == 0x21) == (request == SET_CUR) =>
            {
                self.feature(value_high, request, data)
            }
            _ => Err(Stall),
        }
    }

    /// Audio 5.2.2.4
    fn feature(&mut self, which: u8, request: u8, data: &[u8]) -> Result<Vec<u8>, Stall> {
        match (which, request) {
            (MUTE, GET_CUR) => return Ok(vec![self.muted.into()]),
            (MUTE, SET_CUR) => self.muted = *data.first().ok_or(Stall)? != 0,
            (VOLUME, SET_CUR) => {
                let volume = data.first_chunk().ok_or(Stall)?;
                let volume = i16::from_le_bytes(*volume);
                self.volume = match volume {
                    SILENCE => SILENCE,
                    _ => volume.clamp(QUIETEST, LOUDEST),
                };
            }
            (VOLUME, _) => {
                let volume = match request {
                    GET_CUR => self.volume,
                    GET_MIN => QUIETEST,
                    GET_MAX => LOUDEST,
                    GET_RES => STEP,
                    _ => return Err(Stall),
                };
                return Ok(volume.to_le_bytes().to_vec());
            }
            _ => return Err(Stall),
        }
        Ok(Vec::new())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ask(device: &mut Device, setup: [u8; 8]) -> Option<Vec<u8>> {
        device.control(setup, &[]).ok()
    }

    #[test]
    fn it_sends_sound_only_with_that_setting() {
        let mut device = Device::new();
        let start = [0x01, SET_INTERFACE, 1, 0, STREAMING, 0, 0, 0];
        assert_eq!(ask(&mut device, start), None, "it is not configured");
        let configure = [0, SET_CONFIGURATION, 1, 0, 0, 0, 0, 0];
        assert!(ask(&mut device, configure).is_some());
        assert!(!device.is_streaming());
        assert!(ask(&mut device, start).is_some());
        assert!(device.is_streaming());
        let which = [0x81, GET_INTERFACE, 0, 0, STREAMING, 0, 1, 0];
        assert_eq!(ask(&mut device, which), Some(vec![1]));
        let stop = [0x01, SET_INTERFACE, 0, 0, STREAMING, 0, 0, 0];
        assert!(ask(&mut device, stop).is_some());
        assert!(!device.is_streaming());

        assert!(ask(&mut device, start).is_some());
        let reset = [0x23, SET_FEATURE, 4, 0, 1, 0, 0, 0];
        assert!(ask(&mut device, reset).is_some());
        assert_eq!(device, Device::new());
    }

    #[test]
    fn the_volume_can_be_read_and_set() {
        let mut device = Device::new();
        let set = |which| [0x21, SET_CUR, 0, which, CONTROL, FEATURES, 2, 0];
        let get = |request, which| [0xa1, request, 0, which, CONTROL, FEATURES, 2, 0];
        assert_eq!(device.gain(), 1.);
        for (request, volume) in [(GET_MIN, QUIETEST), (GET_MAX, LOUDEST), (GET_RES, STEP)] {
            let answer = ask(&mut device, get(request, VOLUME));
            assert_eq!(answer, Some(volume.to_le_bytes().to_vec()));
        }
        for (wanted, real, gain) in [
            (-20 * 256, -20 * 256, 0.1),
            (i16::MIN, i16::MIN, 0.),
            (i16::MIN + 1, QUIETEST, 0.004),
            (i16::MAX, LOUDEST, 1.),
        ] {
            assert!(device.control(set(VOLUME), &wanted.to_le_bytes()).is_ok());
            let answer = ask(&mut device, get(GET_CUR, VOLUME));
            assert_eq!(answer, Some(real.to_le_bytes().to_vec()));
            assert!((device.gain() - gain).abs() < 0.0001, "{}", device.gain());
        }
        assert!(device.control(set(MUTE), &[1]).is_ok());
        assert_eq!(device.gain(), 0.);
        assert_eq!(ask(&mut device, get(GET_CUR, MUTE)), Some(vec![1]));
        assert_eq!(device.control(set(VOLUME), &[1]), Err(Stall));
        assert_eq!(device.control(set(MUTE), &[]), Err(Stall));
    }

    #[test]
    fn nothing_that_is_asked_does_harm() {
        let mut device = Device::new();
        // all kinds of all requests, with values at the edges
        for kind in 0..=255 {
            for request in 0..=255 {
                for [value, index] in [[0, 0], [1, 1], [0xff, 0x81], [3, 0xff], [2, 2]] {
                    let setup = [kind, request, value, index, index, value, 0xff, 0xff];
                    for data in [&[][..], &[0xff; 3]] {
                        if let Ok(answer) = device.control(setup, data) {
                            assert!(answer.len() <= CONFIGURATION.len());
                        }
                    }
                }
            }
        }
    }
}
