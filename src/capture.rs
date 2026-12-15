use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::{Duration, Instant},
};

use futures::StreamExt;
use input_capture::{
    CaptureError, CaptureEvent, CaptureHandle, InputCapture, InputCaptureError, Position,
};
use input_event::{Event, KeyboardEvent, PointerEvent, scancode};
use lan_mouse_proto::ProtoEvent;
use local_channel::mpsc::{Receiver, Sender, channel};
use tokio::task::{JoinHandle, spawn_local};
use tokio_util::sync::CancellationToken;

use crate::connect::LanMouseConnection;

pub(crate) struct Capture {
    cancellation_token: CancellationToken,
    request_tx: Sender<CaptureRequest>,
    task: JoinHandle<()>,
    event_rx: Receiver<ICaptureEvent>,
}

pub(crate) enum ICaptureEvent {
    /// a client was entered
    CaptureBegin(CaptureHandle),
    /// capture disabled
    CaptureDisabled,
    /// capture disabled
    CaptureEnabled,
    /// A (new) client was entered.
    /// In contrast to [`ICaptureEvent::CaptureBegin`] this
    /// event is only triggered when the capture was
    /// explicitly released in the meantime by
    /// either the remote client leaving its device region,
    /// a new device entering the screen or the release bind.
    ClientEntered(u64),
    /// The previously active client was left, i.e. capture
    /// was released for the given handle. Mirrors
    /// [`ICaptureEvent::ClientEntered`] for the leave side
    /// and fires on every release path (release-bind chord,
    /// remote `Leave`, explicit `Release` request, send
    /// failure, or destroy of the active capture).
    ClientLeft(u64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CaptureType {
    /// a normal input capture
    Default,
    /// A capture only interested in [`CaptureEvent::Begin`] events.
    /// The capture is released immediately, if there is no
    /// Default capture at the same position.
    EnterOnly,
}

#[derive(Clone, Debug)]
enum CaptureRequest {
    /// capture must release the mouse
    Release,
    /// add a capture client
    Create(CaptureHandle, Position, CaptureType),
    /// destory a capture client
    Destroy(CaptureHandle),
    /// reenable input capture
    Reenable,
    /// set release bind
    SetReleaseBind(Vec<scancode::Linux>),
}

impl Capture {
    pub(crate) fn new(
        backend: Option<input_capture::Backend>,
        conn: LanMouseConnection,
        release_bind: Vec<scancode::Linux>,
    ) -> Self {
        let (request_tx, request_rx) = channel();
        let (event_tx, event_rx) = channel();
        let cancellation_token = CancellationToken::new();
        let capture_task = CaptureTask {
            session: Session::default(),
            backend,
            cancellation_token: cancellation_token.clone(),
            captures: Default::default(),
            conn,
            event_tx,
            request_rx,
            release_bind: Rc::new(RefCell::new(release_bind)),
        };
        let task = spawn_local(capture_task.run());
        Self {
            cancellation_token,
            request_tx,
            task,
            event_rx,
        }
    }

    pub(crate) fn reenable(&self) {
        self.request_tx
            .send(CaptureRequest::Reenable)
            .expect("channel closed");
    }

    pub(crate) async fn terminate(&mut self) {
        self.cancellation_token.cancel();
        log::debug!("terminating capture");
        if let Err(e) = (&mut self.task).await {
            log::warn!("{e}");
        }
    }

    pub(crate) fn create(
        &self,
        handle: CaptureHandle,
        pos: lan_mouse_ipc::Position,
        capture_type: CaptureType,
    ) {
        let pos = to_capture_pos(pos);
        self.request_tx
            .send(CaptureRequest::Create(handle, pos, capture_type))
            .expect("channel closed");
    }

    pub(crate) fn destroy(&self, handle: CaptureHandle) {
        self.request_tx
            .send(CaptureRequest::Destroy(handle))
            .expect("channel closed");
    }

    pub(crate) fn release(&self) {
        self.request_tx
            .send(CaptureRequest::Release)
            .expect("channel closed");
    }

    pub(crate) async fn event(&mut self) -> ICaptureEvent {
        self.event_rx.recv().await.expect("channel closed")
    }

    pub(crate) fn set_release_bind(&mut self, bind: Vec<scancode::Linux>) {
        let _ = self.request_tx.send(CaptureRequest::SetReleaseBind(bind));
    }
}

/// debounce a statement `$st`, i.e. the statement is executed only if the
/// time since the previous execution is at least `$dur`.
/// `$prev` is used to keep track of this timestamp
macro_rules! debounce {
    ($prev:ident, $dur:expr, $st:stmt) => {
        let exec = match $prev.get() {
            None => true,
            Some(instant) if instant.elapsed() > $dur => true,
            _ => false,
        };
        if exec {
            $prev.replace(Some(Instant::now()));
            $st
        }
    };
}

struct CaptureTask {
    /// the capture session in progress, if any
    session: Session,
    backend: Option<input_capture::Backend>,
    cancellation_token: CancellationToken,
    captures: Vec<(CaptureHandle, Position, CaptureType)>,
    conn: LanMouseConnection,
    event_tx: Sender<ICaptureEvent>,
    release_bind: Rc<RefCell<Vec<scancode::Linux>>>,
    request_rx: Receiver<CaptureRequest>,
}

impl CaptureTask {
    fn add_capture(&mut self, handle: CaptureHandle, pos: Position, capture_type: CaptureType) {
        self.captures.push((handle, pos, capture_type));
    }

    fn remove_capture(&mut self, handle: CaptureHandle) {
        self.captures.retain(|&(h, ..)| handle != h);
    }

    fn is_default_capture_at(&self, pos: Position) -> bool {
        self.captures
            .iter()
            .any(|&(_, p, t)| p == pos && t == CaptureType::Default)
    }

    fn get_pos(&self, handle: CaptureHandle) -> Position {
        self.captures
            .iter()
            .find(|(h, ..)| *h == handle)
            .expect("no such capture")
            .1
    }

    /// `None` if the capture is gone (destroyed while its events were queued)
    fn find_type(&self, handle: CaptureHandle) -> Option<CaptureType> {
        self.captures
            .iter()
            .find(|(h, ..)| *h == handle)
            .map(|c| c.2)
    }

    async fn run(mut self) {
        loop {
            if let Err(e) = self.do_capture().await {
                log::warn!("input capture exited: {e}");
            }
            loop {
                tokio::select! {
                    r = self.request_rx.recv() => match r.expect("channel closed") {
                        CaptureRequest::Reenable => break,
                        CaptureRequest::Create(h, p, t) => self.add_capture(h, p, t),
                        CaptureRequest::Destroy(h) => self.remove_capture(h),
                        CaptureRequest::Release => { /* nothing to do */ }
                        CaptureRequest::SetReleaseBind(bind) => {
                            self.release_bind.borrow_mut().clone_from(&bind);
                        }
                    },
                    _ = self.cancellation_token.cancelled() => return,
                }
            }
        }
    }

    async fn do_capture(&mut self) -> Result<(), InputCaptureError> {
        /* allow cancelling capture request */
        let mut capture = tokio::select! {
            r = InputCapture::new(self.backend) => r?,
            _ = self.cancellation_token.cancelled() => return Ok(()),
        };

        let _capture_guard = DropGuard::new(
            self.event_tx.clone(),
            ICaptureEvent::CaptureEnabled,
            ICaptureEvent::CaptureDisabled,
        );

        /* create barriers for active clients */
        let r = self.create_captures(&mut capture).await;
        if let Err(e) = r {
            capture.terminate().await?;
            return Err(e.into());
        }

        let r = self.do_capture_session(&mut capture).await;

        // FIXME replace with async drop when stabilized
        capture.terminate().await?;

        r
    }

    async fn create_captures(&mut self, capture: &mut InputCapture) -> Result<(), CaptureError> {
        let captures = self.captures.clone();
        for (handle, pos, _type) in captures {
            tokio::select! {
                r = capture.create(handle, pos) => r?,
                _ = self.cancellation_token.cancelled() => return Ok(()),
            }
        }
        Ok(())
    }

    async fn do_capture_session(
        &mut self,
        capture: &mut InputCapture,
    ) -> Result<(), InputCaptureError> {
        loop {
            tokio::select! {
                event = capture.next() => match event {
                    Some(event) => self.handle_capture_event(capture, event?).await?,
                    None => return Ok(()),
                },
                (handle, event) = self.conn.recv() => {
                    if let Some(active) = self.session.active {
                        if handle != active {
                            // we only care about events coming from the client we are currently connected to
                            // only `Ack` and `Leave` are relevant
                            continue
                        }
                    }

                    match event {
                        // for another visit, e.g. a single event `Enter` before this stream
                        ProtoEvent::Ack(serial) if !self.conn.is_current(handle, serial) => {
                            log::debug!("ignoring late acknowledgement from {handle}");
                        }
                        // connection acknowlegded => set state to Sending
                        ProtoEvent::Ack(_) => {
                            if self.session.ack(handle) {
                                log::info!("client {handle} acknowledged the connection!");
                            } else {
                                // the capture it belonged to has ended
                                log::debug!("ignoring acknowledgement from {handle}: no capture session");
                            }
                        }
                        // repeated by the client, but this visit is over already
                        ProtoEvent::Leave(serial) if !self.conn.is_current(handle, serial) => {
                            log::debug!("ignoring late Leave from {handle}");
                        }
                        // client disconnected, or its connection was lost
                        ProtoEvent::Leave(_) => {
                            log::info!("releasing capture: left remote client device region or lost the connection");
                            self.release_capture(capture).await?;
                        },
                        _ => {}
                    }
                },
                e = self.request_rx.recv() => match e.expect("channel closed") {
                    CaptureRequest::Reenable => { /* already active */ },
                    CaptureRequest::Release => self.release_capture(capture).await?,
                    CaptureRequest::Create(h, p, t) => {
                        self.add_capture(h, p, t);
                        capture.create(h, p).await?;
                    }
                    CaptureRequest::Destroy(h) => {
                        // If the capture we're tearing down is the
                        // currently-active one, treat this as a
                        // release for hook purposes. The release_capture
                        // path also clears active_client and flushes
                        // pressed-key state to the peer; without this,
                        // `cli deactivate` (or a hostname change
                        // re-creating the client) would skip leave_hook.
                        if self.session.active == Some(h) {
                            self.release_capture(capture).await?;
                        }
                        self.remove_capture(h);
                        capture.destroy(h).await?;
                    }
                    CaptureRequest::SetReleaseBind(bind) => {
                        self.release_bind.borrow_mut().clone_from(&bind);
                    }
                },
                _ = self.cancellation_token.cancelled() => break,
            }
        }
        Ok(())
    }

    async fn handle_capture_event(
        &mut self,
        capture: &mut InputCapture,
        event: (CaptureHandle, CaptureEvent),
    ) -> Result<(), CaptureError> {
        let (handle, event) = event;
        log::trace!("({handle}): {event:?}");

        if capture.keys_pressed(&self.release_bind.borrow()) {
            log::info!("releasing capture: release-bind pressed");
            return self.release_capture(capture).await;
        }

        if event == CaptureEvent::Begin {
            self.event_tx
                .send(ICaptureEvent::CaptureBegin(handle))
                .expect("channel closed");
        }

        // The capture may have been destroyed while its events were queued.
        let Some(capture_type) = self.find_type(handle) else {
            log::debug!("discarding event of destroyed capture {handle}");
            if event == CaptureEvent::Begin {
                capture.release().await?;
            }
            return Ok(());
        };

        // enter only capture (for incoming connections)
        if capture_type == CaptureType::EnterOnly {
            // if there is no active outgoing connection at the current capture,
            // we release the capture
            if !self.is_default_capture_at(self.get_pos(handle)) {
                log::info!("releasing capture: no active client at this position");
                capture.release().await?;
            }
            // we dont care about events from incoming handles except for releasing the capture
            return Ok(());
        }

        // activated a new client
        let activated = event == CaptureEvent::Begin && self.session.begin(handle);
        if activated {
            self.event_tx
                .send(ICaptureEvent::ClientEntered(handle))
                .expect("channel closed");
        }

        let opposite_pos = to_proto_pos(self.get_pos(handle).opposite());

        // Events still queued from a capture that has ended (released locally, left
        // by the peer, ...) must not reach the peer after its Leave.
        let streaming = !activated && self.conn.is_streaming(handle);
        let Some(event) = self.session.outgoing(event, opposite_pos, streaming) else {
            log::trace!("({handle}): nothing to send, e.g. the capture session has ended");
            return Ok(());
        };

        if let Err(e) = self.conn.send(event, handle).await {
            const DUR: Duration = Duration::from_millis(500);
            debounce!(PREV_LOG, DUR, log::warn!("releasing capture: {e}"));
            // Funnel through release_capture so the leave_hook
            // fires and active_client is cleared (without this the
            // active_client field would stay stale until the next
            // Begin from a different handle).
            self.release_capture(capture).await?;
        }
        Ok(())
    }

    async fn release_capture(&mut self, capture: &mut InputCapture) -> Result<(), CaptureError> {
        // If we have an active client, notify them we're leaving
        if let Some(handle) = self.session.end() {
            // Surface the leave to the service layer so it can fire
            // the per-client leave_hook. Sent before the network
            // teardown below so we never race against the peer
            // disappearing.
            self.event_tx
                .send(ICaptureEvent::ClientLeft(handle))
                .expect("channel closed");
            // Synthesize key-up events for every key still held in the
            // capture's pressed_keys set BEFORE sending Leave. Without
            // this, pressing the release-bind chord (typically all four
            // modifiers) leaves the peer with phantom held modifiers:
            // the down events were forwarded while capture was active,
            // but the matching up events arrive after the local tap
            // flips to passthrough and never reach the peer. The peer
            // then runs every subsequent keystroke through those held
            // mods until its watchdog times out (1+ s) or our Leave
            // arrives — and Leave can be lost over UDP/DTLS.
            for key in capture.take_pressed_keys() {
                let key_up = ProtoEvent::Input(Event::Keyboard(KeyboardEvent::Key {
                    time: 0,
                    key: key as u32,
                    state: 0,
                }));
                if let Err(e) = self.conn.send(key_up, handle).await {
                    log::warn!("failed to send key-up to client {handle}: {e}");
                }
            }
            // Same for mouse buttons: a drag that is still held when the
            // capture ends would otherwise stay pressed on the peer, whose
            // matching up event is swallowed locally.
            for button in capture.take_pressed_buttons() {
                let button_up = ProtoEvent::Input(Event::Pointer(PointerEvent::Button {
                    time: 0,
                    button,
                    state: 0,
                }));
                if let Err(e) = self.conn.send(button_up, handle).await {
                    log::warn!("failed to send button-up to client {handle}: {e}");
                }
            }
            // Reset the modifier mask too. The peer's input-emulation
            // layer keeps a separate XKB-style modifier state that's
            // updated by KeyboardEvent::Modifiers, distinct from the
            // pressed_keys set drained above. Without this, an
            // already-locked CapsLock would survive the release.
            let mods_zero = ProtoEvent::Input(Event::Keyboard(KeyboardEvent::Modifiers {
                depressed: 0,
                latched: 0,
                locked: 0,
                group: 0,
            }));
            if let Err(e) = self.conn.send(mods_zero, handle).await {
                log::warn!("failed to reset modifiers on client {handle}: {e}");
            }

            log::info!("sending Leave event to client {handle}");
            if let Err(e) = self.conn.send(ProtoEvent::Leave(0), handle).await {
                log::warn!("failed to send Leave to client {handle}: {e}");
            }
            // Clients sharing the screen edge got the same input. Their visits have to be
            // ended too; the Leave releases whatever is held there.
            for other in self.conn.also_visited(handle) {
                let _ = self.conn.send(ProtoEvent::Leave(0), other).await;
            }
        }
        capture.release().await
    }
}

thread_local! {
    static PREV_LOG: Cell<Option<Instant>> = const { Cell::new(None) };
}

/// The capture session in progress: the client being controlled, and whether it has
/// acknowledged the connection yet.
#[derive(Debug, Default)]
struct Session {
    active: Option<CaptureHandle>,
    state: State,
}

impl Session {
    /// A capture began on `handle`. Returns whether this activates a new client.
    fn begin(&mut self, handle: CaptureHandle) -> bool {
        if self.active == Some(handle) {
            return false;
        }
        self.state = State::WaitingForAck;
        self.active = Some(handle);
        true
    }

    /// The capture ended. Returns the client that was active.
    fn end(&mut self) -> Option<CaptureHandle> {
        self.state = State::WaitingForAck;
        self.active.take()
    }

    /// The client acknowledged the connection. Only counts for the current session.
    fn ack(&mut self, from: CaptureHandle) -> bool {
        if self.active != Some(from) {
            return false;
        }
        self.state = State::Sending;
        true
    }

    /// What to send to the client for an event of the capture stream, if anything.
    /// Input is only forwarded during a session; what is still queued from an ended
    /// one is dropped. The first events of the next session start with its `Begin`.
    /// If the client has been entered over an input stream (`streaming`), neither has to
    /// be repeated or waited for.
    fn outgoing(
        &self,
        event: CaptureEvent,
        opposite_pos: lan_mouse_proto::Position,
        streaming: bool,
    ) -> Option<ProtoEvent> {
        match event {
            CaptureEvent::Begin if streaming => None,
            CaptureEvent::Begin => Some(ProtoEvent::Enter(opposite_pos)),
            CaptureEvent::Input(_) if self.active.is_none() => None,
            CaptureEvent::Input(e) if streaming => Some(ProtoEvent::Input(e)),
            CaptureEvent::Input(e) => Some(match self.state {
                // connection not acknowledged, repeat `Enter` event
                State::WaitingForAck => ProtoEvent::Enter(opposite_pos),
                State::Sending => ProtoEvent::Input(e),
            }),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum State {
    #[default]
    WaitingForAck,
    Sending,
}

fn to_capture_pos(pos: lan_mouse_ipc::Position) -> input_capture::Position {
    match pos {
        lan_mouse_ipc::Position::Left => input_capture::Position::Left,
        lan_mouse_ipc::Position::Right => input_capture::Position::Right,
        lan_mouse_ipc::Position::Top => input_capture::Position::Top,
        lan_mouse_ipc::Position::Bottom => input_capture::Position::Bottom,
    }
}

fn to_proto_pos(pos: input_capture::Position) -> lan_mouse_proto::Position {
    match pos {
        input_capture::Position::Left => lan_mouse_proto::Position::Left,
        input_capture::Position::Right => lan_mouse_proto::Position::Right,
        input_capture::Position::Top => lan_mouse_proto::Position::Top,
        input_capture::Position::Bottom => lan_mouse_proto::Position::Bottom,
    }
}

struct DropGuard<T> {
    tx: Sender<T>,
    on_drop: Option<T>,
}

impl<T> DropGuard<T> {
    fn new(tx: Sender<T>, on_new: T, on_drop: T) -> Self {
        tx.send(on_new).expect("channel closed");
        let on_drop = Some(on_drop);
        Self { tx, on_drop }
    }
}

impl<T> Drop for DropGuard<T> {
    fn drop(&mut self) {
        self.tx
            .send(self.on_drop.take().expect("item"))
            .expect("channel closed");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        connect::tests::{Local, Lose, is_input},
        emulation::tests::{connected, connected_via, key_event},
    };
    use input_event::{BTN_LEFT, PointerEvent};
    use lan_mouse_proto::Position as ProtoPosition;

    const POS: ProtoPosition = ProtoPosition::Left;

    fn motion() -> CaptureEvent {
        CaptureEvent::Input(Event::Pointer(PointerEvent::Motion {
            time: 0,
            dx: 1.0,
            dy: 0.0,
        }))
    }

    fn click(state: u32) -> CaptureEvent {
        CaptureEvent::Input(Event::Pointer(PointerEvent::Button {
            time: 0,
            button: BTN_LEFT,
            state,
        }))
    }

    fn event_of(event: CaptureEvent) -> Event {
        match event {
            CaptureEvent::Input(e) => e,
            CaptureEvent::Begin => unreachable!(),
        }
    }

    /// the input event that is forwarded, if what is sent is input
    fn forwarded(sent: Option<ProtoEvent>) -> Option<Event> {
        match sent {
            Some(ProtoEvent::Input(e)) => Some(e),
            _ => None,
        }
    }

    /// a session that is acknowledged and sending
    fn sending(handle: CaptureHandle) -> Session {
        let mut s = Session::default();
        assert!(s.begin(handle));
        assert!(s.ack(handle));
        s
    }

    #[test]
    fn input_is_forwarded_once_acknowledged() {
        let mut s = Session::default();
        assert!(s.begin(1));
        assert!(matches!(
            s.outgoing(CaptureEvent::Begin, POS, false),
            Some(ProtoEvent::Enter(_))
        ));
        // not yet acknowledged: the Enter is repeated
        assert!(matches!(
            s.outgoing(motion(), POS, false),
            Some(ProtoEvent::Enter(_))
        ));
        assert!(s.ack(1));
        assert_eq!(
            forwarded(s.outgoing(motion(), POS, false)),
            Some(event_of(motion()))
        );
    }

    #[test]
    fn queued_input_of_an_ended_session_is_discarded() {
        // button down was forwarded, then control went back; its up and more motion
        // were already queued
        let mut s = sending(1);
        assert_eq!(
            forwarded(s.outgoing(click(1), POS, false)),
            Some(event_of(click(1)))
        );
        assert_eq!(s.end(), Some(1));
        assert!(s.outgoing(click(0), POS, false).is_none());
        assert!(s.outgoing(motion(), POS, false).is_none());
    }

    #[test]
    fn the_first_events_of_the_next_session_are_kept() {
        let mut s = sending(1);
        s.end();
        // stale events, then the next session starts
        assert!(s.outgoing(motion(), POS, false).is_none());
        assert!(s.begin(1));
        assert!(matches!(
            s.outgoing(CaptureEvent::Begin, POS, false),
            Some(ProtoEvent::Enter(_))
        ));
        // input right behind Begin, before the Ack: Enter is repeated, not lost
        assert!(matches!(
            s.outgoing(motion(), POS, false),
            Some(ProtoEvent::Enter(_))
        ));
        assert!(s.ack(1));
        assert_eq!(
            forwarded(s.outgoing(click(1), POS, false)),
            Some(event_of(click(1)))
        );
    }

    #[test]
    fn an_acknowledgement_of_an_ended_session_does_not_start_the_next_one() {
        let mut s = sending(1);
        s.end();
        // late Ack for the ended session
        assert!(!s.ack(1));
        assert!(s.begin(1));
        // the new session still waits for its own Ack
        assert!(matches!(
            s.outgoing(motion(), POS, false),
            Some(ProtoEvent::Enter(_))
        ));
        // an Ack from another client is not ours either
        assert!(!s.ack(2));
    }

    #[test]
    fn a_streaming_client_gets_input_before_its_ack() {
        let mut s = Session::default();
        assert!(s.begin(1));
        assert_eq!(
            forwarded(s.outgoing(click(1), POS, true)),
            Some(event_of(click(1)))
        );
        // already entered
        assert!(s.outgoing(CaptureEvent::Begin, POS, true).is_none());
        s.end();
        assert!(s.outgoing(click(0), POS, true).is_none());
    }

    /// The capture side with `local` as its only client, and a capture without any input but
    /// what the test passes to [`CaptureTask::handle_capture_event`].
    async fn capturing(local: Local) -> (CaptureTask, InputCapture, Receiver<ICaptureEvent>) {
        let (request_tx, request_rx) = channel();
        // the session ends with an error if this is closed
        std::mem::forget(request_tx);
        let (event_tx, event_rx) = channel();
        let task = CaptureTask {
            session: Session::default(),
            backend: None,
            cancellation_token: CancellationToken::new(),
            captures: vec![(local.handle, Position::Left, CaptureType::Default)],
            conn: local.connection,
            event_tx,
            release_bind: Rc::new(RefCell::new(vec![scancode::Linux::KeyEsc])),
            request_rx,
        };
        let capture = InputCapture::new(Some(input_capture::Backend::Dummy))
            .await
            .expect("dummy backend");
        (task, capture, event_rx)
    }

    impl CaptureTask {
        async fn captured(&mut self, capture: &mut InputCapture, event: CaptureEvent) {
            let handle = self.captures[0].0;
            self.handle_capture_event(capture, (handle, event))
                .await
                .unwrap();
        }

        /// without any input for this long
        async fn idle(&mut self, capture: &mut InputCapture, duration: Duration) {
            let session = self.do_capture_session(capture);
            let ended = tokio::time::timeout(duration, session).await;
            assert!(ended.is_err(), "capture ended");
        }

        /// Wait for the capture to be released without any input. Returns how long it took.
        async fn released(&mut self, capture: &mut InputCapture) -> Duration {
            let start = Instant::now();
            while self.session.active.is_some() {
                assert!(start.elapsed() < Duration::from_secs(10), "not released");
                self.idle(capture, Duration::from_millis(10)).await;
            }
            start.elapsed()
        }
    }

    /// loses the packets `which` applies to while the flag is set
    fn switch(which: fn(&[u8]) -> bool) -> (Rc<Cell<bool>>, Lose) {
        let lost = Rc::new(Cell::new(false));
        let flag = lost.clone();
        (lost, Rc::new(move |datagram| flag.get() && which(datagram)))
    }

    fn press(key: u32) -> CaptureEvent {
        CaptureEvent::Input(key_event(key, 1))
    }

    #[tokio::test]
    async fn losing_the_connection_releases_the_capture() {
        tokio::task::LocalSet::new()
            .run_until(async {
                for streams in [true, false] {
                    let (cut, lose) = switch(|_| true);
                    let (local, mut remote) = connected_via(lose).await;
                    let (mut task, mut capture, mut events) = capturing(local).await;
                    task.conn.set_supports_streams(streams).await;
                    task.captured(&mut capture, CaptureEvent::Begin).await;
                    assert_eq!(task.conn.is_streaming(task.captures[0].0), streams);
                    task.idle(&mut capture, Duration::from_millis(100)).await;
                    task.captured(&mut capture, press(1)).await;
                    assert_eq!(remote.inputs(1).await, [key_event(1, 1)]);

                    cut.set(true);
                    task.released(&mut capture).await;
                    let mut left = 0;
                    while let Ok(Some(event)) =
                        tokio::time::timeout(Duration::from_millis(50), events.recv()).await
                    {
                        left += usize::from(matches!(event, ICaptureEvent::ClientLeft(_)));
                    }
                    assert_eq!(left, 1);
                }
            })
            .await
    }

    /// pings still get through
    #[tokio::test]
    async fn a_peer_that_does_not_confirm_input_is_disconnected() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let (lost, lose) = switch(is_input);
                let (local, mut remote) = connected_via(lose).await;
                let (mut task, mut capture, _events) = capturing(local).await;
                task.captured(&mut capture, CaptureEvent::Begin).await;
                task.captured(&mut capture, press(1)).await;
                assert_eq!(remote.inputs(1).await, [key_event(1, 1)]);
                task.idle(&mut capture, Duration::from_millis(200)).await;

                lost.set(true);
                let release = CaptureEvent::Input(key_event(1, 0));
                task.captured(&mut capture, release).await;
                let after = task.released(&mut capture).await;
                assert!(after >= Duration::from_millis(4500), "{after:?}");
                // the key is not held forever
                let start = Instant::now();
                remote.removed().await;
                assert!(start.elapsed() < Duration::from_secs(1));
            })
            .await
    }

    #[tokio::test]
    async fn a_late_leave_does_not_end_the_next_visit() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let (local, mut remote, _) = connected(0).await;
                let handle = local.handle;
                let (mut task, mut capture, _events) = capturing(local).await;
                task.captured(&mut capture, CaptureEvent::Begin).await;
                remote.take_back().await;
                // released for another reason before the Leave is handled, and entered again
                tokio::time::sleep(Duration::from_millis(30)).await;
                task.release_capture(&mut capture).await.unwrap();
                task.captured(&mut capture, CaptureEvent::Begin).await;
                task.idle(&mut capture, Duration::from_millis(100)).await;
                assert_eq!(task.session.active, Some(handle));
            })
            .await
    }

    #[tokio::test]
    async fn an_idle_capture_is_released_although_the_first_leave_was_lost() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let (lost, lose) = switch(|_| true);
                let (local, mut remote) = connected_via(lose).await;
                let (mut task, mut capture, _events) = capturing(local).await;
                task.captured(&mut capture, CaptureEvent::Begin).await;
                task.captured(&mut capture, press(1)).await;
                assert_eq!(remote.inputs(1).await, [key_event(1, 1)]);
                task.idle(&mut capture, Duration::from_millis(200)).await;
                assert!(task.session.active.is_some());

                lost.set(true);
                remote.take_back().await;
                task.idle(&mut capture, Duration::from_millis(30)).await;
                assert!(task.session.active.is_some(), "the first one was not lost");
                lost.set(false);
                let after = task.released(&mut capture).await;
                assert!(after < Duration::from_secs(1), "{after:?}");
            })
            .await
    }

    #[tokio::test]
    async fn a_visit_keeps_the_mode_it_began_with() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let (local, mut remote, _) = connected(0).await;
                let handle = local.handle;
                let (mut task, mut capture, _events) = capturing(local).await;
                task.conn.set_supports_streams(false).await;
                task.captured(&mut capture, CaptureEvent::Begin).await;
                // the announcement arrives before the Ack
                task.conn.set_supports_streams(true).await;
                task.captured(&mut capture, motion()).await;
                assert!(!task.conn.is_streaming(handle));
                assert_eq!(task.session.state, State::WaitingForAck);
                task.idle(&mut capture, Duration::from_millis(100)).await;
                assert_eq!(task.session.state, State::Sending);
                task.captured(&mut capture, click(1)).await;
                assert!(!task.conn.is_streaming(handle));
                assert_eq!(remote.inputs(1).await, [event_of(click(1))]);
                task.release_capture(&mut capture).await.unwrap();
                remote.inputs(1).await;
                remote.removed().await;

                // The next visit uses a stream. The Ack of the Leave above is still to be
                // read and does not count for it.
                tokio::time::sleep(Duration::from_millis(50)).await;
                task.captured(&mut capture, CaptureEvent::Begin).await;
                assert!(task.conn.is_streaming(handle));
                assert!(!task.conn.is_current(handle, 0));
                let (from, event) = task.conn.recv().await;
                assert!(matches!(event, ProtoEvent::Ack(0)) && from == handle);
                task.captured(&mut capture, click(1)).await;
                assert_eq!(remote.inputs(1).await, [event_of(click(1))]);
            })
            .await
    }

    /// the capture side against a real receiving side, over a link that loses packets
    #[tokio::test]
    async fn input_right_behind_begin_and_the_leave_arrive() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let (local, mut remote, _) = connected(30).await;
                let handle = local.handle;
                let (mut task, mut capture, _events) = capturing(local).await;
                for _ in 0..5 {
                    for event in [CaptureEvent::Begin, motion(), click(1), click(0)] {
                        task.handle_capture_event(&mut capture, (handle, event))
                            .await
                            .unwrap();
                    }
                    assert_eq!(task.session.active, Some(handle));
                    let input = remote.inputs(3).await;
                    let sent = [motion(), click(1), click(0)].map(event_of);
                    assert_eq!(input, sent);
                    task.release_capture(&mut capture).await.unwrap();
                    assert_eq!(task.session.active, None);
                    // the modifier reset, then the Leave
                    remote.inputs(1).await;
                    remote.removed().await;
                }
            })
            .await
    }

    #[test]
    fn switching_clients_waits_for_the_new_ack() {
        let mut s = sending(1);
        assert!(s.begin(2));
        assert!(matches!(
            s.outgoing(motion(), POS, false),
            Some(ProtoEvent::Enter(_))
        ));
        assert!(!s.begin(2), "same client again is not a new activation");
    }
}
