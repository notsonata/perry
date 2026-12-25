use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use futures::StreamExt;
use input_capture::{
    CaptureError, CaptureEvent, CaptureHandle, Holder, InputCapture, InputCaptureError, Position,
    WindowIdentifier,
};
use input_event::{Event, KeyboardEvent, PointerEvent, scancode};
use lan_mouse_proto::ProtoEvent;
use local_channel::mpsc::{Receiver, Sender, channel};
use tokio::task::{JoinHandle, spawn_local};
use tokio_util::sync::CancellationToken;

use crate::{
    connect::LanMouseConnection,
    files::source::{Crossed, Source},
};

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
    /// something is dragged against the edge to this device, see [`crate::files`]
    DragAtEdge { drag: u64, fingerprint: String },
    /// The file helper took this drag over, but it does not get there any more.
    DragCancelled(u64),
    /// the own left button while the pointer is held here, see [`CaptureEvent::Holds`]
    Holds(Option<bool>),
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
    /// the file helper has taken this drag over: go to the client with it
    TakeDrag(u64),
    /// it is none of files
    LeaveDrag(u64),
    /// keep the pointer here, or not any more
    Hold(bool),
}

impl Capture {
    pub(crate) fn new(
        backend: Option<input_capture::Backend>,
        conn: LanMouseConnection,
        release_bind: Vec<scancode::Linux>,
        window_identifier: Arc<Mutex<Option<WindowIdentifier>>>,
        notify_startup: Option<CancellationToken>,
    ) -> Self {
        let (request_tx, request_rx) = channel();
        let (event_tx, event_rx) = channel();
        let cancellation_token = CancellationToken::new();
        let capture_task = CaptureTask {
            session: Session::default(),
            source: Source::default(),
            hold: false,
            backend,
            cancellation_token: cancellation_token.clone(),
            captures: Default::default(),
            conn,
            event_tx,
            request_rx,
            release_bind: Rc::new(RefCell::new(release_bind)),
            window_identifier,
            notify_startup,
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

    pub(crate) fn take_drag(&self, drag: u64) {
        let _ = self.request_tx.send(CaptureRequest::TakeDrag(drag));
    }

    pub(crate) fn leave_drag(&self, drag: u64) {
        let _ = self.request_tx.send(CaptureRequest::LeaveDrag(drag));
    }

    /// Keep the pointer on this computer, until this is called with `false`. Meanwhile
    /// [`ICaptureEvent::Holds`] is reported.
    pub(crate) fn hold(&self, hold: bool) {
        let _ = self.request_tx.send(CaptureRequest::Hold(hold));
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
    /// what is dragged to a client
    source: Source,
    /// the pointer has to stay here
    hold: bool,
    backend: Option<input_capture::Backend>,
    cancellation_token: CancellationToken,
    captures: Vec<(CaptureHandle, Position, CaptureType)>,
    conn: LanMouseConnection,
    event_tx: Sender<ICaptureEvent>,
    release_bind: Rc<RefCell<Vec<scancode::Linux>>>,
    request_rx: Receiver<CaptureRequest>,
    window_identifier: Arc<Mutex<Option<WindowIdentifier>>>,
    notify_startup: Option<CancellationToken>,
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
        if let Some(startup) = self.notify_startup.clone() {
            tokio::select! {
                _ = startup.cancelled() => {}
                _ = self.cancellation_token.cancelled() => return,
            }
        }
        loop {
            if let Err(e) = self.do_capture().await {
                log::warn!("input capture exited: {e}");
            }
            let drag = self.source.reset(None);
            self.drag_cancelled(drag);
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
                        CaptureRequest::TakeDrag(drag) => self.drag_cancelled(Some(drag)),
                        CaptureRequest::LeaveDrag(_) => { /* nothing to do */ }
                        CaptureRequest::Hold(hold) => self.hold = hold,
                    },
                    _ = self.cancellation_token.cancelled() => return,
                }
            }
        }
    }

    async fn do_capture(&mut self) -> Result<(), InputCaptureError> {
        /* allow cancelling capture request */
        let mut capture = tokio::select! {
            r = InputCapture::new(self.backend, self.window_identifier.clone()) => r?,
            _ = self.cancellation_token.cancelled() => return Ok(()),
        };

        let _capture_guard = DropGuard::new(
            self.event_tx.clone(),
            ICaptureEvent::CaptureEnabled,
            ICaptureEvent::CaptureDisabled,
        );

        capture.hold(self.hold);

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
                        let drag = self.source.reset(Some(h));
                        self.drag_cancelled(drag);
                        self.remove_capture(h);
                        capture.destroy(h).await?;
                    }
                    CaptureRequest::SetReleaseBind(bind) => {
                        self.release_bind.borrow_mut().clone_from(&bind);
                    }
                    CaptureRequest::TakeDrag(drag) => self.take_drag(capture, drag).await,
                    CaptureRequest::LeaveDrag(drag) => self.source.leave(drag),
                    CaptureRequest::Hold(hold) => {
                        self.hold = hold;
                        capture.hold(hold);
                    }
                },
                _ = self.cancellation_token.cancelled() => break,
            }
        }
        Ok(())
    }

    /// Something is dragged against the edge to `handle`.
    async fn pushed(&mut self, handle: CaptureHandle, holder: Holder) {
        if self.session.active.is_some()
            || self.find_type(handle) != Some(CaptureType::Default)
            || !self.conn.files().is_helper_ready()
        {
            return;
        }
        let peer = match holder {
            Holder::Own => None,
            Holder::Peer => match self.conn.files().holder() {
                Some(peer) => Some(peer),
                None => return,
            },
        };
        let Some(fingerprint) = self.conn.takes_files(handle).await else {
            // perhaps it only is not connected yet; then the next push works
            return self.conn.connector().connect(handle).await;
        };
        // its release would never get to a third device
        if peer.as_ref().is_some_and(|peer| *peer != fingerprint) {
            return;
        }
        if let Some(drag) = self.source.pushed(handle, peer, Instant::now()) {
            log::debug!("({handle}): something is dragged against the edge");
            self.event_tx
                .send(ICaptureEvent::DragAtEdge { drag, fingerprint })
                .expect("channel closed");
        }
    }

    /// The file helper has taken the drag over.
    async fn take_drag(&mut self, capture: &mut InputCapture, drag: u64) {
        let holder = self.conn.files().holder();
        let Some(handle) = self.source.take(drag, holder.as_deref(), Instant::now()) else {
            log::info!("dragged files were taken over, but nothing is held for them any more");
            return self.drag_cancelled(Some(drag));
        };
        if self.session.active.is_some() || self.conn.takes_files(handle).await.is_none() {
            let drag = self.source.reset(None);
            return self.drag_cancelled(drag);
        }
        // answered with `Begin` or `LetGo`
        capture.cross(handle);
    }

    fn drag_cancelled(&self, drag: Option<u64>) {
        if let Some(drag) = drag {
            self.event_tx
                .send(ICaptureEvent::DragCancelled(drag))
                .expect("channel closed");
        }
    }

    async fn handle_capture_event(
        &mut self,
        capture: &mut InputCapture,
        event: (CaptureHandle, CaptureEvent),
    ) -> Result<(), CaptureError> {
        let (handle, event) = event;
        log::trace!("({handle}): {event:?}");

        match event {
            CaptureEvent::Pushed(holder) => {
                self.pushed(handle, holder).await;
                return Ok(());
            }
            CaptureEvent::LetGo => {
                let drag = self.source.let_go();
                self.drag_cancelled(drag);
                return Ok(());
            }
            CaptureEvent::Holds(holds) => {
                self.event_tx
                    .send(ICaptureEvent::Holds(holds))
                    .expect("channel closed");
                return Ok(());
            }
            CaptureEvent::Begin | CaptureEvent::Input(_) => {}
        }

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

        let drag = match event {
            CaptureEvent::Begin => self.source.crossed(handle),
            _ => Crossed::WithoutDrag,
        };
        if drag == Crossed::Aborted {
            return capture.release().await;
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
        let Some(outgoing) = self.session.outgoing(event, opposite_pos, streaming) else {
            log::trace!("({handle}): nothing to send, e.g. the capture session has ended");
            return Ok(());
        };

        if let Err(e) = self.conn.send(outgoing, handle).await {
            const DUR: Duration = Duration::from_millis(500);
            debounce!(PREV_LOG, DUR, log::warn!("releasing capture: {e}"));
            // Funnel through release_capture so the leave_hook
            // fires and active_client is cleared (without this the
            // active_client field would stay stale until the next
            // Begin from a different handle). The send just failed, so
            // skip the key-ups: they fail the same way and each logs a
            // warning on every edge crossing.
            self.release_capture_with(capture, false).await?;
        } else if let Crossed::With { drag, yours } = drag {
            // without the drag, the peer would get a release it cannot make sense of
            if !activated || !self.conn.send_drag(handle, drag, yours) {
                log::warn!("releasing capture: client {handle} does not take dragged files");
                self.release_capture(capture).await?;
            } else {
                self.source.handed_over();
            }
        } else if let CaptureEvent::Input(event) = event {
            self.source.sent(&event);
        }
        Ok(())
    }

    async fn release_capture(&mut self, capture: &mut InputCapture) -> Result<(), CaptureError> {
        self.release_capture_with(capture, true).await
    }

    /// `reachable`: whether the client can still be told what to release
    async fn release_capture_with(
        &mut self,
        capture: &mut InputCapture,
        reachable: bool,
    ) -> Result<(), CaptureError> {
        let drag = self.source.released();
        self.drag_cancelled(drag);
        // If we have an active client, notify them we're leaving
        if let Some(handle) = self.session.end() {
            // Surface the leave to the service layer so it can fire
            // the per-client leave_hook. Sent before the network
            // teardown below so we never race against the peer
            // disappearing.
            self.event_tx
                .send(ICaptureEvent::ClientLeft(handle))
                .expect("channel closed");
            if !reachable {
                capture.take_pressed_keys();
                capture.take_pressed_buttons();
                // Still ends the visit: an input stream releases everything with it.
                if let Err(e) = self.conn.send(ProtoEvent::Leave(0), handle).await {
                    log::debug!("no Leave for client {handle}: {e}");
                }
                self.leave_others(handle).await;
                return capture.release().await;
            }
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
            self.leave_others(handle).await;
        }
        capture.release().await
    }

    /// Clients sharing the screen edge got the same input. Their visits have to be
    /// ended too; the Leave releases whatever is held there.
    async fn leave_others(&self, handle: CaptureHandle) {
        for other in self.conn.also_visited(handle) {
            let _ = self.conn.send(ProtoEvent::Leave(0), other).await;
        }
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
            // nothing is captured
            CaptureEvent::Pushed(_) | CaptureEvent::LetGo | CaptureEvent::Holds(_) => None,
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
        clipboard::Clipboard,
        connect::tests::{Local, Lose, certificate, is_input, keys, lossy_relay, until},
        emulation::{
            FileHelper,
            tests::{Remote, connect, connected, connected_via, key_event},
        },
        settings_sync::SettingsSync,
    };
    use futures::FutureExt;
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
            _ => unreachable!(),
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
            source: Source::default(),
            hold: false,
            backend: None,
            cancellation_token: CancellationToken::new(),
            captures: vec![(local.handle, Position::Left, CaptureType::Default)],
            conn: local.connection,
            event_tx,
            release_bind: Rc::new(RefCell::new(vec![scancode::Linux::KeyEsc])),
            request_rx,
            window_identifier: Default::default(),
            notify_startup: None,
        };
        let capture = InputCapture::new(Some(input_capture::Backend::Dummy), Default::default())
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

    /// the user pushes something against the edge
    const PUSHED: CaptureEvent = CaptureEvent::Pushed(Holder::Own);
    /// the peer that controls this device does
    const PUSHED_BY_PEER: CaptureEvent = CaptureEvent::Pushed(Holder::Peer);

    /// a device with a file helper
    struct Device {
        certificate: webrtc_dtls::crypto::Certificate,
        keys: crate::crypto::AuthorizedKeys,
        sync: SettingsSync,
    }

    /// devices that allow each other
    fn devices<const N: usize>() -> [Device; N] {
        let certificates = [(); N].map(|()| certificate());
        let keys = keys(&certificates);
        certificates.map(|certificate| {
            let (sync, _) = SettingsSync::new(keys.clone());
            sync.files().set_helper(Some(1));
            let keys = keys.clone();
            Device {
                certificate,
                keys,
                sync,
            }
        })
    }

    type Capturing = (CaptureTask, InputCapture, Receiver<ICaptureEvent>);

    /// `from` can control `to`, over a link that loses packets
    async fn link(from: &Device, to: &Device) -> (Capturing, Remote) {
        let clipboard = Clipboard::unsupported();
        let (certificate, sync) = (to.certificate.clone(), to.sync.clone());
        let remote =
            Remote::start_syncing(certificate, to.keys.clone(), clipboard.clone(), sync).await;
        remote.file_helper(FileHelper::Ready(true));
        let (relay, _) = lossy_relay(remote.addr, 30).await;
        let (certificate, sync) = (from.certificate.clone(), from.sync.clone());
        let local = Local::syncing(certificate, from.keys.clone(), relay, clipboard, sync);
        connect(&local).await;
        until(async || (local.connection.takes_files(local.handle).await).is_some()).await;
        (capturing(local).await, remote)
    }

    /// a client with a file helper, which is also ready here, over a link that loses packets
    async fn dragging() -> (CaptureTask, InputCapture, Receiver<ICaptureEvent>, Remote) {
        let [here, there] = devices();
        let ((task, capture, events), remote) = link(&here, &there).await;
        (task, capture, events, remote)
    }

    /// This device while a peer controls it.
    struct Controlled {
        task: CaptureTask,
        capture: InputCapture,
        events: Receiver<ICaptureEvent>,
        /// what is emulated here for the peer
        here: Remote,
        /// the peer's capture
        peer: CaptureTask,
        peer_capture: InputCapture,
        _peer_events: Receiver<ICaptureEvent>,
        /// and what is emulated there for this device
        there: Remote,
    }

    impl Controlled {
        /// the peer has just picked something up here
        async fn new() -> Self {
            let [here, there] = devices();
            let ((task, capture, events), remote) = link(&here, &there).await;
            let ((peer, peer_capture, _peer_events), emulated) = link(&there, &here).await;
            let mut controlled = Self {
                task,
                capture,
                events,
                here: emulated,
                peer,
                peer_capture,
                _peer_events,
                there: remote,
            };
            controlled.pick_up().await;
            controlled
        }

        async fn pick_up(&mut self) {
            self.peer_input(CaptureEvent::Begin).await;
            self.peer_input(click(1)).await;
            assert_eq!(self.here.inputs(1).await, [event_of(click(1))]);
        }

        async fn peer_input(&mut self, event: CaptureEvent) {
            self.peer.captured(&mut self.peer_capture, event).await;
        }

        async fn captured(&mut self, event: CaptureEvent) {
            self.task.captured(&mut self.capture, event).await;
        }

        async fn take(&mut self, drag: u64) {
            self.task.take_drag(&mut self.capture, drag).await;
        }

        /// The peer pushes it against the edge to itself, and the file helper is asked.
        async fn push(&mut self) -> u64 {
            self.captured(PUSHED_BY_PEER).await;
            let (drag, true) = drag_event(&mut self.events).await else {
                panic!("cancelled");
            };
            drag
        }

        /// ... and it crosses.
        async fn cross(&mut self) -> u64 {
            let drag = self.push().await;
            self.take(drag).await;
            self.captured(CaptureEvent::Begin).await;
            // what the service does when the edge of the device that controls it is crossed
            self.here.take_back().await;
            assert_eq!(self.there.drag().await, (drag, true));
            self.there.new_session().await;
            drag
        }

        /// the peer's service gives its capture up as soon as it is entered
        async fn peer_gives_up(&mut self) {
            let released = self.peer.release_capture(&mut self.peer_capture).await;
            released.unwrap();
            // nothing it sends for that is emulated a second time
            self.here.removed().await;
            self.here.assert_no_input().await;
        }

        /// This device's capture ends, long after the drag is over for it.
        async fn ends_quietly(&mut self) {
            let released = self.task.release_capture(&mut self.capture).await;
            released.unwrap();
            while let Some(event) = self.events.recv().now_or_never() {
                let event = event.expect("channel closed");
                assert!(!matches!(event, ICaptureEvent::DragCancelled(_)));
            }
            // the modifier reset
            self.there.inputs(1).await;
            self.there.removed().await;
        }
    }

    /// what is reported about drags
    async fn drag_event(events: &mut Receiver<ICaptureEvent>) -> (u64, bool) {
        loop {
            match events.recv().await.expect("channel closed") {
                ICaptureEvent::DragAtEdge { drag, .. } => return (drag, true),
                ICaptureEvent::DragCancelled(drag) => return (drag, false),
                _ => {}
            }
        }
    }

    #[tokio::test]
    async fn dragged_files_go_along_and_are_dropped_once() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let (mut task, mut capture, mut events, mut remote) = dragging().await;
                for _ in 0..3 {
                    task.captured(&mut capture, PUSHED).await;
                    let (drag, true) = drag_event(&mut events).await else {
                        panic!("cancelled");
                    };
                    // nothing happens before the helper has taken it over
                    assert_eq!(task.session.active, None);
                    task.take_drag(&mut capture, drag).await;
                    for event in [CaptureEvent::Begin, motion(), click(0)] {
                        task.captured(&mut capture, event).await;
                    }
                    assert_eq!(remote.drag().await, (drag, true));
                    assert_eq!(remote.inputs(1).await, [event_of(motion())]);
                    remote.file_helper(FileHelper::Card(drag));
                    assert_eq!(remote.inputs(1).await, [event_of(click(1))]);
                    remote.assert_no_input().await;
                    remote.file_helper(FileHelper::Runs(drag));
                    assert_eq!(remote.inputs(1).await, [event_of(click(0))]);
                    remote.file_helper(FileHelper::Ended(drag));
                    task.release_capture(&mut capture).await.unwrap();
                    // only the modifier reset: the button is up
                    remote.inputs(1).await;
                    remote.removed().await;
                }
            })
            .await
    }

    #[tokio::test]
    async fn coming_back_with_the_button_down_cancels_before_it_is_released() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let (mut task, mut capture, mut events, mut remote) = dragging().await;
                task.captured(&mut capture, PUSHED).await;
                let (drag, _) = drag_event(&mut events).await;
                task.take_drag(&mut capture, drag).await;
                task.captured(&mut capture, CaptureEvent::Begin).await;
                assert_eq!(remote.drag().await, (drag, true));
                remote.file_helper(FileHelper::Card(drag));
                remote.file_helper(FileHelper::Runs(drag));
                assert_eq!(remote.inputs(1).await, [event_of(click(1))]);
                task.release_capture(&mut capture).await.unwrap();
                assert_eq!(drag_event(&mut events).await, (drag, false));
                assert_eq!(remote.drag().await, (drag, false));
                let cancelled = Instant::now();
                // after the modifier reset, which came before the end
                assert_eq!(remote.inputs(2).await[1], event_of(click(0)));
                assert!(cancelled.elapsed() > Duration::from_millis(100));
                remote.removed().await;
            })
            .await
    }

    #[tokio::test]
    async fn a_drag_that_is_not_taken_over_in_time_stays_here() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let (mut task, mut capture, mut events, mut remote) = dragging().await;
                task.take_drag(&mut capture, 5).await;
                assert_eq!(drag_event(&mut events).await, (5, false));
                // the user lets go before the helper is done, or while the pointer is to cross
                for crossing in [false, true] {
                    task.captured(&mut capture, PUSHED).await;
                    let (drag, true) = drag_event(&mut events).await else {
                        panic!("cancelled");
                    };
                    if crossing {
                        task.take_drag(&mut capture, drag).await;
                    }
                    task.captured(&mut capture, CaptureEvent::LetGo).await;
                    if !crossing {
                        task.take_drag(&mut capture, drag).await;
                    }
                    assert_eq!(drag_event(&mut events).await, (drag, false));
                }
                assert_eq!(task.session.active, None);
                remote.assert_no_input().await;
            })
            .await
    }

    #[tokio::test]
    async fn without_a_helper_on_both_sides_a_push_means_nothing() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let (mut task, mut capture, mut events, _remote) = dragging().await;
                while events.recv().now_or_never().is_some() {}
                task.conn.files().set_helper(None);
                task.captured(&mut capture, PUSHED).await;
                assert!(events.recv().now_or_never().is_none());

                let (local, _remote, _) = connected(0).await;
                let (mut task, mut capture, mut events) = capturing(local).await;
                task.conn.files().set_helper(Some(1));
                task.captured(&mut capture, PUSHED).await;
                assert!(events.recv().now_or_never().is_none());
                assert_eq!(task.session.active, None);
            })
            .await
    }

    #[tokio::test]
    async fn a_peer_drags_back_to_itself_and_lets_go_there() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let mut test = Controlled::new().await;
                for again in [true, false] {
                    let drag = test.cross().await;
                    test.there.file_helper(FileHelper::Card(drag));
                    test.there.assert_no_input().await;
                    test.peer_gives_up().await;
                    test.there.own_hand(Some(true));
                    assert_eq!(test.there.inputs(1).await, [event_of(click(1))]);
                    test.there.file_helper(FileHelper::Runs(drag));
                    test.there.assert_no_input().await;
                    test.there.own_hand(Some(false));
                    assert_eq!(test.there.inputs(1).await, [event_of(click(0))]);
                    test.there.file_helper(FileHelper::Ended(drag));
                    test.ends_quietly().await;
                    if again {
                        test.pick_up().await;
                    }
                }
            })
            .await
    }

    #[tokio::test]
    async fn a_peer_that_lets_go_before_the_crossing_drags_nothing_back() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let mut test = Controlled::new().await;
                for crossing in [false, true] {
                    let drag = test.push().await;
                    if crossing {
                        test.take(drag).await;
                    }
                    test.peer_input(click(0)).await;
                    assert_eq!(test.here.inputs(1).await, [event_of(click(0))]);
                    match crossing {
                        true => test.captured(CaptureEvent::LetGo).await,
                        // the capture has not told about the release yet
                        false => test.take(drag).await,
                    }
                    assert_eq!(drag_event(&mut test.events).await, (drag, false));
                    assert_eq!(test.task.session.active, None);
                    test.peer_input(click(1)).await;
                    assert_eq!(test.here.inputs(1).await, [event_of(click(1))]);
                }
                test.there.assert_no_input().await;
            })
            .await
    }

    #[tokio::test]
    async fn a_peer_that_lets_go_right_after_the_crossing_drops_nothing() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let mut test = Controlled::new().await;
                let drag = test.cross().await;
                // its capture is not given up yet, so this is still sent here
                test.peer_input(click(0)).await;
                test.peer_gives_up().await;
                test.there.file_helper(FileHelper::Card(drag));
                test.there.own_hand(Some(false));
                assert_eq!(test.there.drag().await, (drag, false));
                test.there.assert_no_input().await;
                test.ends_quietly().await;
            })
            .await
    }

    #[tokio::test]
    async fn a_drag_back_that_is_cancelled_there_is_released_after_the_helper() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let mut test = Controlled::new().await;
                let drag = test.cross().await;
                test.peer_gives_up().await;
                test.there.own_hand(Some(true));
                test.there.file_helper(FileHelper::Card(drag));
                test.there.file_helper(FileHelper::Runs(drag));
                assert_eq!(test.there.inputs(1).await, [event_of(click(1))]);
                test.there.cancel_drag();
                assert_eq!(test.there.drag().await, (drag, false));
                let cancelled = Instant::now();
                assert_eq!(test.there.inputs(1).await, [event_of(click(0))]);
                assert!(cancelled.elapsed() > Duration::from_millis(100));
                // nothing comes of the real release
                test.there.own_hand(Some(false));
                test.there.assert_no_input().await;
                test.ends_quietly().await;
            })
            .await
    }

    #[tokio::test]
    async fn a_peer_drags_nothing_to_a_third_device() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let [here, there, third] = devices();
                let ((mut task, mut capture, mut events), _remote) = link(&here, &third).await;
                let ((mut peer, mut peer_capture, _peer_events), mut emulated) =
                    link(&there, &here).await;
                for event in [CaptureEvent::Begin, click(1)] {
                    peer.captured(&mut peer_capture, event).await;
                }
                emulated.inputs(1).await;
                task.captured(&mut capture, PUSHED_BY_PEER).await;
                assert!(events.recv().now_or_never().is_none());
                // the own hand may
                task.captured(&mut capture, PUSHED).await;
                assert!(drag_event(&mut events).await.1);
            })
            .await
    }

    #[tokio::test]
    async fn without_helpers_a_peer_that_pushes_and_returns_does_so_as_ever() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let mut test = Controlled::new().await;
                test.task.conn.files().set_helper(None);
                while test.events.recv().now_or_never().is_some() {}
                test.captured(PUSHED_BY_PEER).await;
                assert!(test.events.recv().now_or_never().is_none());
                assert_eq!(test.task.session.active, None);
                // it is dropped here, and the pointer returns without it
                test.peer_input(click(0)).await;
                assert_eq!(test.here.inputs(1).await, [event_of(click(0))]);
                test.captured(CaptureEvent::Begin).await;
                test.here.take_back().await;
                test.peer_gives_up().await;
                test.captured(motion()).await;
                assert_eq!(test.there.inputs(1).await, [event_of(motion())]);
                test.ends_quietly().await;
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
