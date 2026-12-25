//! What happens to a drag between two devices, on both sides: who is told what, and what is
//! given up when. Pure; see ADR 0008 for the whole picture.
//!
//! ```text
//! source  AtEdge -> catching (-> Receiving) -> Caught -> taken, until it is dropped there or withdrawn
//! target  Arrived -> waiting (for the offer and the card) -> ready (for the press)
//!         -> running -> Ended
//!                  any of them -> cancelling -> Ended
//! ```

use std::{
    collections::HashMap,
    path::PathBuf,
    time::{Duration, Instant},
};

use lan_mouse_ipc::FrontendRequest;

use super::catch::RECEIVE;

/// Chosen by the service of the source, and also the id of the offer.
pub type Drag = u64;

/// How long the system's part may take to catch the drag. It gives up by itself earlier, so
/// this only matters if it hangs. The service waits for longer than this and [`RECEIVE`].
const CATCH: Duration = Duration::from_secs(1);
/// From the arrival until the drag runs. The service gives up after two times 500 ms, so this
/// only matters if it does not.
const ARRIVE: Duration = Duration::from_secs(2);
/// how long a drag may take to end after it was cancelled
const CANCEL: Duration = Duration::from_secs(1);
/// How long an offer is kept that no drag came for.
const OFFER: Duration = Duration::from_secs(5);

#[derive(Debug, PartialEq)]
pub enum Input {
    /// the service: a button is held at the edge to this device; `reachable`: it is connected
    AtEdge {
        drag: Drag,
        device: String,
        reachable: bool,
    },
    /// the service: the pointer has come here from this device
    Arrived {
        drag: Drag,
        device: String,
    },
    Cancelled {
        drag: Drag,
    },
    /// the service is gone, or the helper has to end
    ServiceLost,
    /// the system's part: they are dropped on our own window, and are being written
    Receiving {
        drag: Drag,
    },
    /// The system's part: it was files, they were dropped on our own window, and the button is
    /// released.
    Caught {
        drag: Drag,
        paths: Vec<PathBuf>,
    },
    /// it is none of files, or it did not work
    NotCaught {
        drag: Drag,
    },
    /// the card is what a press would reach
    CardShown {
        drag: Drag,
    },
    Running {
        drag: Drag,
    },
    Ended {
        drag: Drag,
        dropped: bool,
    },
    /// this device offers files
    Offered {
        drag: Drag,
        device: String,
    },
    /// the offer of the other device was withdrawn, or the connection was lost
    OfferGone {
        drag: Drag,
    },
    /// our offer: dropped on the other device, or over
    OfferDone {
        drag: Drag,
    },
    /// our offer could not be made
    OfferFailed {
        drag: Drag,
    },
    /// the time of [`Flow::deadline`] has come
    Tick,
}

#[derive(Debug, PartialEq)]
pub enum Output {
    Service(FrontendRequest),
    /// Show our own window under the pointer, have the files dropped there, and release the
    /// button.
    Catch(Drag),
    /// hide that window and leave the drag alone
    LetGo(Drag),
    Offer {
        drag: Drag,
        device: String,
        paths: Vec<PathBuf>,
    },
    Withdraw(Drag),
    /// show the card under the pointer
    Card {
        drag: Drag,
        device: String,
    },
    /// the offer is here: show on the card what it is
    Fill(Drag),
    /// Hide the card, or cancel the native drag. Always answered with [`Input::Ended`].
    /// `release`: the service that has pressed the button is gone.
    Cancel {
        drag: Drag,
        release: bool,
    },
    /// the other device's offer is not needed
    Refuse(Drag),
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Phase {
    Waiting,
    Ready,
    Running,
    Cancelling,
}

struct Target {
    drag: Drag,
    device: String,
    offered: bool,
    card: bool,
    /// contents were asked for, so it was dropped
    saving: bool,
    phase: Phase,
    until: Option<Instant>,
}

struct Catching {
    drag: Drag,
    device: String,
    until: Instant,
}

#[derive(Default)]
pub struct Flow {
    catching: Option<Catching>,
    /// files that are on their way to another device, and not dropped there yet
    taken: Vec<Drag>,
    target: Option<Target>,
    /// those no drag came for yet
    offers: HashMap<Drag, (String, Instant)>,
}

impl Flow {
    /// when to come back with [`Input::Tick`]
    pub fn deadline(&self) -> Option<Instant> {
        let catching = self.catching.as_ref().map(|c| c.until);
        let target = self.target.as_ref().and_then(|target| target.until);
        let offers = self.offers.values().map(|(_, until)| *until);
        offers.chain(catching).chain(target).min()
    }

    /// No drag is caught or goes on here.
    pub fn is_idle(&self) -> bool {
        self.catching.is_none() && self.target.is_none()
    }

    /// The native drag goes on, or was just dropped.
    pub fn is_running(&self, drag: Drag) -> bool {
        let target = self.target.as_ref();
        target.is_some_and(|t| t.drag == drag && t.phase == Phase::Running)
    }

    /// Contents are asked for: whether the drag was really dropped.
    pub fn may_save(&mut self, drag: Drag) -> bool {
        let target = self.target.as_mut();
        let running = target.filter(|t| t.drag == drag && t.phase == Phase::Running);
        running.map(|target| target.saving = true).is_some()
    }

    pub fn handle(&mut self, input: Input, now: Instant) -> Vec<Output> {
        let mut out = Vec::new();
        match input {
            Input::AtEdge {
                drag,
                device,
                reachable,
            } => {
                self.let_go(&mut out);
                if reachable && self.target.is_none() {
                    self.catching = Some(Catching {
                        drag,
                        device,
                        until: now + CATCH,
                    });
                    out.push(Output::Catch(drag));
                } else {
                    out.push(Output::Service(FrontendRequest::LeaveDrag { drag }));
                }
            }
            Input::Caught { drag, paths } => {
                // if it came too late, the service has given up, and nothing is copied
                if let Some(caught) = self.catching.take_if(|c| c.drag == drag) {
                    self.taken.push(drag);
                    let device = caught.device;
                    out.push(Output::Offer {
                        drag,
                        device,
                        paths,
                    });
                    out.push(Output::Service(FrontendRequest::TakeDrag { drag }));
                }
            }
            Input::Receiving { drag } => {
                if let Some(catching) = self.catching.as_mut().filter(|c| c.drag == drag) {
                    // it ends that by itself as well
                    catching.until = now + RECEIVE + CATCH;
                }
            }
            Input::NotCaught { drag } => {
                if self.catching.take_if(|c| c.drag == drag).is_some() {
                    out.push(Output::Service(FrontendRequest::LeaveDrag { drag }));
                }
            }
            Input::OfferDone { drag } => self.taken.retain(|taken| *taken != drag),
            Input::OfferFailed { drag } => {
                // the other device has nothing to show, so its service gives the drag up
                self.take(drag);
            }
            Input::Arrived { drag, device } => self.arrived(drag, device, now, &mut out),
            Input::Offered { drag, device } => {
                self.offers.insert(drag, (device, now + OFFER));
                self.fill(&mut out);
            }
            Input::OfferGone { drag } => {
                self.offers.remove(&drag);
                let target = self.target.as_mut();
                if let Some(target) = target.filter(|t| t.drag == drag && !t.saving) {
                    target.offered = false;
                    self.cancel(false, now, &mut out);
                }
            }
            Input::CardShown { drag } => {
                if let Some(target) = self.target.as_mut().filter(|t| t.drag == drag) {
                    target.card = true;
                    target.get_ready(&mut out);
                }
            }
            Input::Running { drag } => {
                let target = self.target.as_mut();
                if let Some(target) = target.filter(|t| t.drag == drag && t.phase == Phase::Ready) {
                    target.phase = Phase::Running;
                    target.until = None;
                    out.push(Output::Service(FrontendRequest::DragRuns { drag }));
                }
            }
            Input::Ended { drag, dropped } => {
                if let Some(target) = self.target.take_if(|t| t.drag == drag) {
                    out.push(Output::Service(FrontendRequest::DragEnded { drag }));
                    let kept = target.phase == Phase::Running && (dropped || target.saving);
                    if target.offered && !kept {
                        out.push(Output::Refuse(drag));
                    }
                }
            }
            Input::Cancelled { drag } => self.cancelled(drag, now, &mut out),
            Input::ServiceLost => {
                self.let_go(&mut out);
                out.extend(self.taken.drain(..).map(Output::Withdraw));
                self.cancel(true, now, &mut out);
            }
            Input::Tick => self.tick(now, &mut out),
        }
        out
    }

    fn cancelled(&mut self, drag: Drag, now: Instant, out: &mut Vec<Output>) {
        if self.target.as_ref().is_some_and(|t| t.drag == drag) {
            // answered once it has ended
            return self.cancel(false, now, out);
        }
        if self.catching.take_if(|c| c.drag == drag).is_some() {
            out.push(Output::LetGo(drag));
        }
        // the service has come to this before the drag was passed on, and waits for nothing
        if self.take(drag) {
            out.push(Output::Withdraw(drag));
        }
    }

    /// whether these files were on their way and not dropped yet
    fn take(&mut self, drag: Drag) -> bool {
        let position = self.taken.iter().position(|taken| *taken == drag);
        position.map(|at| self.taken.remove(at)).is_some()
    }

    fn let_go(&mut self, out: &mut Vec<Output>) {
        if let Some(Catching { drag, .. }) = self.catching.take() {
            out.push(Output::LetGo(drag));
        }
    }

    fn arrived(&mut self, drag: Drag, device: String, now: Instant, out: &mut Vec<Output>) {
        // The hand that brings it back may seem to push it against the same edge just before. The
        // window for that would lie under the pointer instead of the card.
        if let Some(Catching { drag, .. }) = self.catching.take() {
            out.push(Output::LetGo(drag));
            out.push(Output::Service(FrontendRequest::LeaveDrag { drag }));
        }
        if let Some(old) = self.target.take() {
            out.push(Output::Cancel {
                drag: old.drag,
                release: false,
            });
            out.push(Output::Service(FrontendRequest::DragEnded {
                drag: old.drag,
            }));
            if old.offered && !old.saving {
                out.push(Output::Refuse(old.drag));
            }
        }
        self.target = Some(Target {
            drag,
            device: device.clone(),
            offered: false,
            card: false,
            saving: false,
            phase: Phase::Waiting,
            until: Some(now + ARRIVE),
        });
        out.push(Output::Card { drag, device });
        self.fill(out);
    }

    /// if both the drag and its offer are here
    fn fill(&mut self, out: &mut Vec<Output>) {
        let Some(target) = &mut self.target else {
            return;
        };
        // An offer of another device with this number is none for this drag.
        let matches = |(device, _): &(String, Instant)| *device == target.device;
        if target.phase == Phase::Waiting && self.offers.get(&target.drag).is_some_and(matches) {
            self.offers.remove(&target.drag);
            target.offered = true;
            out.push(Output::Fill(target.drag));
            target.get_ready(out);
        }
    }

    fn cancel(&mut self, release: bool, now: Instant, out: &mut Vec<Output>) {
        // too late, it was dropped
        if let Some(target) = self.target.take_if(|t| t.saving) {
            let drag = target.drag;
            return out.push(Output::Service(FrontendRequest::DragEnded { drag }));
        }
        let target = self.target.as_mut();
        if let Some(target) = target.filter(|t| t.phase != Phase::Cancelling || release) {
            // Nothing is released for a service that was not asked to press.
            let release = release && target.phase != Phase::Waiting;
            target.phase = Phase::Cancelling;
            target.until = Some(now + CANCEL);
            let drag = target.drag;
            out.push(Output::Cancel { drag, release });
        }
    }

    fn tick(&mut self, now: Instant, out: &mut Vec<Output>) {
        if let Some(Catching { drag, .. }) = self.catching.take_if(|c| c.until <= now) {
            out.push(Output::LetGo(drag));
            out.push(Output::Service(FrontendRequest::LeaveDrag { drag }));
        }
        let late = |target: &&mut Target| target.until.is_some_and(|until| until <= now);
        if let Some(target) = self.target.as_mut().filter(late) {
            if target.phase == Phase::Cancelling {
                let (drag, offered) = (target.drag, target.offered);
                self.target = None;
                out.push(Output::Service(FrontendRequest::DragEnded { drag }));
                out.extend(offered.then_some(Output::Refuse(drag)));
            } else {
                self.cancel(false, now, out);
            }
        }
        self.offers.retain(|drag, (_, until)| {
            let keep = *until > now;
            if !keep {
                out.push(Output::Refuse(*drag));
            }
            keep
        });
    }
}

impl Target {
    /// The press may come once there is something to drag and the card is under the pointer.
    fn get_ready(&mut self, out: &mut Vec<Output>) {
        if self.phase == Phase::Waiting && self.offered && self.card {
            self.phase = Phase::Ready;
            let drag = self.drag;
            out.push(Output::Service(FrontendRequest::DragReady { drag }));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DRAG: Drag = u64::MAX - 5;

    fn service(request: FrontendRequest) -> Output {
        Output::Service(request)
    }

    fn ended() -> Output {
        service(FrontendRequest::DragEnded { drag: DRAG })
    }

    /// a flow and a clock
    struct Test(Flow, Instant);

    impl Test {
        fn new() -> Self {
            Self(Flow::default(), Instant::now())
        }

        fn when(&mut self, input: Input) -> Vec<Output> {
            self.0.handle(input, self.1)
        }

        /// the time of the deadline comes
        fn late(&mut self) -> Vec<Output> {
            self.1 = self.0.deadline().expect("waits for something");
            self.when(Input::Tick)
        }

        fn at_edge(&mut self, reachable: bool) -> Vec<Output> {
            let device = "pc".to_owned();
            self.when(Input::AtEdge {
                drag: DRAG,
                device,
                reachable,
            })
        }

        fn caught(&mut self) -> Vec<Output> {
            let paths = vec!["/file".into()];
            self.when(Input::Caught { drag: DRAG, paths })
        }

        fn arrived(&mut self) -> Vec<Output> {
            let device = "mac".to_owned();
            self.when(Input::Arrived { drag: DRAG, device })
        }

        fn offered(&mut self, device: &str) -> Vec<Output> {
            let device = device.to_owned();
            self.when(Input::Offered { drag: DRAG, device })
        }

        fn running() -> Self {
            let mut test = Self::new();
            test.offered("mac");
            test.arrived();
            test.when(Input::CardShown { drag: DRAG });
            let out = test.when(Input::Running { drag: DRAG });
            assert_eq!(out, [service(FrontendRequest::DragRuns { drag: DRAG })]);
            assert_eq!(test.0.deadline(), None, "the user may take any time");
            test
        }

        fn end(&mut self, dropped: bool) -> Vec<Output> {
            let drag = DRAG;
            self.when(Input::Ended { drag, dropped })
        }

        fn cancelled(&mut self) -> Vec<Output> {
            self.when(Input::Cancelled { drag: DRAG })
        }
    }

    fn cancel(release: bool) -> Output {
        let drag = DRAG;
        Output::Cancel { drag, release }
    }

    #[test]
    fn files_are_taken_over_and_offered() {
        let mut test = Test::new();
        assert_eq!(test.at_edge(true), [Output::Catch(DRAG)]);
        let offer = Output::Offer {
            drag: DRAG,
            device: "pc".to_owned(),
            paths: vec!["/file".into()],
        };
        let take = service(FrontendRequest::TakeDrag { drag: DRAG });
        assert_eq!(test.caught(), [offer, take]);
        assert!(test.0.is_idle());
        assert_eq!(test.0.deadline(), None);
        // after the drop, the end of the visit is no reason to withdraw them
        assert_eq!(test.when(Input::OfferDone { drag: DRAG }), []);
        assert_eq!(test.cancelled(), []);
    }

    #[test]
    fn files_that_have_to_be_written_first_get_more_time() {
        let take = service(FrontendRequest::TakeDrag { drag: DRAG });
        let leave = service(FrontendRequest::LeaveDrag { drag: DRAG });
        let mut test = Test::new();
        test.at_edge(true);
        assert_eq!(test.when(Input::Receiving { drag: 1 }), []);
        assert_eq!(test.0.deadline(), Some(test.1 + CATCH));
        assert_eq!(test.when(Input::Receiving { drag: DRAG }), []);
        test.1 += RECEIVE;
        assert_eq!(test.when(Input::Tick), []);
        assert_eq!(test.caught().last(), Some(&take));
        // it hangs
        test.at_edge(true);
        test.when(Input::Receiving { drag: DRAG });
        assert_eq!(test.late(), [Output::LetGo(DRAG), leave]);
        assert_eq!(test.caught(), []);
    }

    #[test]
    fn what_is_no_file_or_goes_nowhere_is_left_alone() {
        let leave = || service(FrontendRequest::LeaveDrag { drag: DRAG });
        let mut test = Test::new();
        assert_eq!(test.at_edge(false), [leave()]);
        test.at_edge(true);
        assert_eq!(test.when(Input::NotCaught { drag: DRAG }), [leave()]);
        test.at_edge(true);
        assert_eq!(test.late(), [Output::LetGo(DRAG), leave()]);
        assert_eq!(test.caught(), [], "too late");
        // a drag that has just come from there
        let mut test = Test::running();
        assert_eq!(test.at_edge(true), [leave()]);
    }

    #[test]
    fn a_drag_that_was_taken_over_is_cancelled() {
        let mut test = Test::new();
        test.at_edge(true);
        assert_eq!(test.cancelled(), [Output::LetGo(DRAG)]);
        test.at_edge(true);
        test.caught();
        assert_eq!(test.cancelled(), [Output::Withdraw(DRAG)]);
        test.at_edge(true);
        test.caught();
        assert_eq!(test.when(Input::OfferFailed { drag: DRAG }), []);
        assert_eq!(test.cancelled(), [], "nothing is left of it");
        test.at_edge(true);
        test.caught();
        assert_eq!(test.when(Input::ServiceLost), [Output::Withdraw(DRAG)]);
    }

    #[test]
    fn the_press_comes_when_the_card_is_there_and_filled() {
        let ready = || service(FrontendRequest::DragReady { drag: DRAG });
        let card = || Output::Card {
            drag: DRAG,
            device: "mac".to_owned(),
        };
        // the offer is usually the first
        let mut test = Test::new();
        assert_eq!(test.offered("mac"), []);
        assert_eq!(test.arrived(), [card(), Output::Fill(DRAG)]);
        assert_eq!(test.when(Input::CardShown { drag: DRAG }), [ready()]);
        // but may be late
        let mut test = Test::new();
        assert_eq!(test.arrived(), [card()]);
        assert_eq!(test.when(Input::CardShown { drag: DRAG }), []);
        assert_eq!(test.offered("mac"), [Output::Fill(DRAG), ready()]);
        // a press before that does not count
        let mut test = Test::new();
        test.arrived();
        assert_eq!(test.when(Input::Running { drag: DRAG }), []);
    }

    #[test]
    fn only_the_device_the_drag_comes_from_can_fill_it() {
        let mut test = Test::new();
        test.arrived();
        test.when(Input::CardShown { drag: DRAG });
        assert_eq!(test.offered("other"), []);
        assert_eq!(test.late(), [cancel(false)]);
        assert_eq!(test.end(false), [ended()]);
        assert_eq!(test.late(), [Output::Refuse(DRAG)]);
    }

    #[test]
    fn contents_are_only_given_after_a_drop() {
        let mut test = Test::running();
        assert_eq!(test.end(true), [ended()], "and the offer is kept");
        assert!(test.0.is_idle());

        let mut test = Test::running();
        assert_eq!(test.end(false), [ended(), Output::Refuse(DRAG)]);
        assert!(!test.0.may_save(DRAG));

        // they may be asked for before the drag is said to have ended
        let mut test = Test::running();
        assert!(!test.0.may_save(1));
        assert!(test.0.may_save(DRAG));
        assert_eq!(test.cancelled(), [ended()], "too late");
        assert!(test.0.is_idle());
    }

    #[test]
    fn a_running_drag_is_cancelled_before_the_service_hears_that_it_ended() {
        for input in [
            Input::Cancelled { drag: DRAG },
            Input::OfferGone { drag: DRAG },
            Input::ServiceLost,
        ] {
            let mut test = Test::running();
            let (release, gone) = (
                input == Input::ServiceLost,
                input == Input::OfferGone { drag: DRAG },
            );
            assert_eq!(test.when(input), [cancel(release)]);
            assert!(!test.0.may_save(DRAG));
            // even if it was dropped at that moment
            let mut expected = vec![ended()];
            expected.extend((!gone).then_some(Output::Refuse(DRAG)));
            assert_eq!(test.end(true), expected);
        }
        // the system does not say that it ended
        let mut test = Test::running();
        test.cancelled();
        assert_eq!(test.late(), [ended(), Output::Refuse(DRAG)]);
        assert!(test.0.is_idle());
    }

    #[test]
    fn a_button_is_only_released_for_a_service_that_may_have_pressed_it() {
        // no offer yet, so the service was not asked to press
        let mut test = Test::new();
        test.arrived();
        test.when(Input::CardShown { drag: DRAG });
        assert_eq!(test.when(Input::ServiceLost), [cancel(false)]);
        // asked to
        let mut test = Test::new();
        test.offered("mac");
        test.arrived();
        test.when(Input::CardShown { drag: DRAG });
        assert_eq!(test.when(Input::ServiceLost), [cancel(true)]);
    }

    #[test]
    fn a_drag_that_never_begins_is_given_up() {
        let mut test = Test::new();
        test.offered("mac");
        test.arrived();
        test.when(Input::CardShown { drag: DRAG });
        assert_eq!(test.late(), [cancel(false)]);
        assert_eq!(test.when(Input::Running { drag: DRAG }), [], "too late");
        assert_eq!(test.end(false), [ended(), Output::Refuse(DRAG)]);
    }

    #[test]
    fn a_drag_that_arrives_is_not_caught_at_the_edge_it_came_over() {
        let mut test = Test::new();
        let (drag, device) = (7, "mac".to_owned());
        let at_edge = Input::AtEdge {
            drag,
            device: device.clone(),
            reachable: true,
        };
        assert_eq!(test.when(at_edge), [Output::Catch(drag)]);
        let card = Output::Card { drag: DRAG, device };
        let left = service(FrontendRequest::LeaveDrag { drag });
        assert_eq!(test.arrived(), [Output::LetGo(drag), left, card]);
        // whatever the system still says about it
        let paths = vec!["/file".into()];
        assert_eq!(test.when(Input::Caught { drag, paths }), []);
        assert_eq!(test.when(Input::NotCaught { drag }), []);
    }

    #[test]
    fn another_drag_changes_nothing() {
        let mut test = Test::running();
        assert_eq!(test.when(Input::Cancelled { drag: 1 }), []);
        let end = Input::Ended {
            drag: 1,
            dropped: false,
        };
        assert_eq!(test.when(end), []);
        assert!(test.0.may_save(DRAG));
    }
}
