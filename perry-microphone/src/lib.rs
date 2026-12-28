//! Perry's own virtual microphone for the Mac: an audio server plug-in, which Core Audio loads
//! from `/Library/Audio/Plug-Ins/HAL` into a process of its own.
//!
//! It has two devices. Programs choose "Perry Microphone", which only records. What it records is
//! what is played on the other one, which is hidden, so that nobody plays there by accident; Perry
//! knows its UID. Both have the same clock, so a frame that is played for a certain time is
//! recorded at that time.
//!
//! A panic would end the process that Core Audio runs this in, and the microphone with it. So
//! nothing here may panic: no indexing, no `unwrap`, no arithmetic that can overflow.

#[cfg(target_os = "macos")]
mod abi;
#[cfg(target_os = "macos")]
mod clock;
#[cfg(target_os = "macos")]
mod objects;
#[cfg(target_os = "macos")]
mod plug_in;
#[cfg(target_os = "macos")]
mod ring;
