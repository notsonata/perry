//! Congestion control for sound: none.
//!
//! Sound needs little, always the same, and at once. The usual kinds send less after a loss, so
//! that the sound would queue up here and come late, while the network gains nothing of note.
//! What is under way is still limited, for when nothing arrives any more.

use quinn::congestion::{Controller, ControllerFactory};
use std::{any::Any, sync::Arc, time::Instant};

/// in bytes: a third of a second of uncompressed sound
const WINDOW: u64 = 64 * 1024;

#[derive(Clone, Copy, Debug)]
pub(crate) struct Steady;

impl ControllerFactory for Steady {
    fn build(self: Arc<Self>, _: Instant, _: u16) -> Box<dyn Controller> {
        Box::new(*self)
    }
}

impl Controller for Steady {
    fn on_congestion_event(&mut self, _: Instant, _: Instant, _: bool, _: u64) {}

    fn on_mtu_update(&mut self, _: u16) {}

    fn window(&self) -> u64 {
        WINDOW
    }

    fn clone_box(&self) -> Box<dyn Controller> {
        Box::new(*self)
    }

    fn initial_window(&self) -> u64 {
        WINDOW
    }

    fn into_any(self: Box<Self>) -> Box<dyn Any> {
        self
    }
}
