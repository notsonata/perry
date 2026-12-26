//! The tray icon: which state to show, and the platypus drawn in code
//! for each of them. The one that sits is `design/icons/platypus-menubar-2/11.png`, the
//! one of the app icon and the colors are from `design/icons/platypus/`.

use std::time::{Duration, Instant};

use crate::state::{Attention, Process, State};

/// What the icon says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IconState {
    /// nothing to report
    Idle,
    /// this computer's keyboard and mouse are controlling the other computer
    Active,
    /// something needs the user: a permission, the daemon, capture or emulation
    Attention,
    /// the user stopped the service
    Stopped,
}

impl IconState {
    pub fn tooltip(self) -> &'static str {
        match self {
            IconState::Idle => "Perry",
            IconState::Active => "Perry: controlling the other computer",
            IconState::Attention => "Perry: needs attention",
            IconState::Stopped => "Perry: stopped",
        }
    }
}

/// Which icon to show. Attention wins over active. `settled`: a [`Settle`] says
/// that what [`Attention::Settling`] found has lasted.
pub fn icon_state(state: &State, settled: bool) -> IconState {
    if *state.process() == Process::Stopped {
        return IconState::Stopped;
    }
    let attention = match state.attention() {
        Attention::Now => true,
        Attention::Settling => settled,
        Attention::None => false,
    };
    if attention {
        IconState::Attention
    } else if state.controlling() {
        IconState::Active
    } else {
        IconState::Idle
    }
}

/// Keeps the icon calm while the daemon starts or restarts: a condition that is
/// only [`Attention::Settling`] counts once it has lasted [`Settle::GRACE`].
#[derive(Debug, Default)]
pub struct Settle {
    since: Option<Instant>,
}

impl Settle {
    pub const GRACE: Duration = Duration::from_secs(5);

    /// Returns `true` when a condition starts to settle: the caller should look
    /// again after [`Settle::GRACE`].
    pub fn update(&mut self, attention: Attention, now: Instant) -> bool {
        match (attention, self.since) {
            (Attention::Settling, None) => {
                self.since = Some(now);
                true
            }
            (Attention::Settling, Some(_)) => false,
            (_, _) => {
                self.since = None;
                false
            }
        }
    }

    pub fn settled(&self, now: Instant) -> bool {
        self.since
            .is_some_and(|since| now.duration_since(since) >= Self::GRACE)
    }
}

/// Width and height of the macOS menu bar icon in pixels. The platypus is as tall as the
/// icons next to it (16 pt), so it is wider than they are.
pub const TEMPLATE_SIZE: (u32, u32) = (60, 40);
/// pixels per point of the macOS menu bar icon
pub const TEMPLATE_SCALE: f64 = 2.0;
/// width and height of the Windows tray icon in pixels
pub const COLOR_SIZE: u32 = 32;

const BONE: [u8; 3] = [0xF4, 0xF0, 0xE8];
const INK: [u8; 3] = [0x18, 0x1B, 0x20];

/// where the parts of an icon are, in its pixels
struct Layout {
    /// the platypus' left, top and width
    platypus: (f32, f32, f32),
    /// the badge's middle and radius, above the tail
    badge: (f32, f32, f32),
    /// width of the line that is left of the platypus when stopped
    line: f32,
}

/// The icon of a state in two tones, `mark` and `cut`: the platypus, solid. Controlling the
/// other computer adds a badge with an arrow, needing attention one with an exclamation
/// mark. Stopped is an outline.
fn mark(state: IconState, layout: &Layout, mark: Paint, cut: Paint) -> Vec<Layer> {
    let (left, top, width) = layout.platypus;
    if state == IconState::Stopped {
        // the line's outer edge is where the solid one ends
        let line = layout.line;
        let place = Place::new(left + line / 2.0, top + line / 2.0, width - line);
        let body = place.all(&sitting(false));
        return vec![
            Layer::new(vec![body.clone()], cut),
            Layer::new(stroke(&body, line), mark),
            Layer::new(vec![place.all(&eye(20.0))], mark),
        ];
    }
    let place = Place::new(left, top, width);
    let mut layers = vec![
        Layer::new(vec![place.all(&sitting(true))], mark),
        Layer::new(vec![place.all(&eye(15.0))], cut),
    ];
    let (x, y, r) = layout.badge;
    let k = r / 7.0;
    let sign = match state {
        IconState::Active => vec![
            rect((x - 4.2 * k, y - 1.2 * k, 5.0 * k, 2.4 * k)),
            // the head, with its tip to the right
            vec![
                (x + 0.2 * k, y - 4.2 * k),
                (x + 4.8 * k, y),
                (x + 0.2 * k, y + 4.2 * k),
            ],
        ],
        IconState::Attention => vec![
            rect((x - 1.3 * k, y - 4.6 * k, 2.6 * k, 5.6 * k)),
            rect((x - 1.3 * k, y + 2.2 * k, 2.6 * k, 2.6 * k)),
        ],
        IconState::Idle | IconState::Stopped => return layers,
    };
    layers.push(Layer::new(vec![arc((x, y), r + 2.0, 0.0, 360.0)], cut));
    layers.push(Layer::new(vec![arc((x, y), r, 0.0, 360.0)], mark));
    layers.push(Layer::new(sign, cut));
    layers
}

/// `TEMPLATE_SIZE` RGBA pixels for a macOS template image, which only uses the
/// alpha channel and recolours the icon to match the menu bar.
pub fn template_rgba(state: IconState) -> Vec<u8> {
    let layout = Layout {
        platypus: (1.0, 4.0, 58.0),
        badge: (8.5, 7.5, 7.0),
        line: 2.6,
    };
    let (width, height) = TEMPLATE_SIZE;
    let layers = mark(state, &layout, Some([0, 0, 0]), None);
    render((width, height), 1.0, &layers)
}

/// `COLOR_SIZE`² RGBA pixels for the Windows notification area: the same in bone and
/// ink, with an ink contour. Both colours are visible on a light and on a dark
/// taskbar, because each is next to the other. It is a square, so the platypus is
/// as wide as that.
pub fn color_rgba(state: IconState) -> Vec<u8> {
    const CONTOUR: f32 = 1.0;
    let badged = matches!(state, IconState::Active | IconState::Attention);
    let layout = Layout {
        // lower, to leave room for the badge
        platypus: (CONTOUR, if badged { 13.0 } else { 7.5 }, 30.0),
        badge: (8.5, 8.5, 6.8),
        line: 2.0,
    };
    let (left, top, width) = layout.platypus;
    let body = Place::new(left, top, width).all(&sitting(state != IconState::Stopped));
    let mut contour = stroke(&body, 2.0 * CONTOUR);
    contour.push(body);
    let mut layers = vec![Layer::new(contour, Some(INK))];
    layers.extend(mark(state, &layout, Some(BONE), Some(INK)));
    render((COLOR_SIZE, COLOR_SIZE), 1.0, &layers)
}

/// width and height of [`app_rgba`] for the window's icon
pub const APP_SIZE: u32 = 256;

/// `size`² RGBA pixels of the app icon on Windows: the platypus that sits, on the plate of
/// `design/icons/platypus/app-icon.svg`. `build-aux/perry.ico` is made of these. In the
/// small sizes the platypus takes more of the plate, so that it can be recognized.
pub fn app_rgba(size: u32) -> Vec<u8> {
    let (margin, eye_radius) = match size {
        0..=24 => (0.05, 24.0),
        25..=48 => (0.09, 20.0),
        _ => (0.14, 15.0),
    };
    let side = size as f32;
    let width = side * (1.0 - 2.0 * margin);
    let height = width * Place::HEIGHT / Place::WIDTH;
    let place = Place::new(side * margin, (side - height) / 2.0, width);
    let layers = [
        Layer::new(vec![superellipse(side).to_vec()], Some(SLATE)),
        Layer::new(vec![place.all(&sitting(size > 24))], Some(BONE)),
        Layer::new(vec![place.all(&eye(eye_radius))], Some(SLATE)),
    ];
    render((size, size), 1.0, &layers)
}

/// the middle of the plate's two colours
const SLATE: [u8; 3] = [0x1D, 0x21, 0x28];

/// a square of this size with the round corners app icons have
fn superellipse(size: f32) -> [Point; 128] {
    let half = size / 2.0;
    std::array::from_fn(|i| {
        let (sin, cos) = (i as f32 / 128.0 * std::f32::consts::TAU).sin_cos();
        let at = |v: f32| half + half * v.signum() * v.abs().powf(2.0 / 5.0);
        (at(cos), at(sin))
    })
}

type Point = (f32, f32);

/// The platypus that sits, on the 512×512 canvas of its picture. Clockwise from its forehead.
/// An outline has no room for the toes of the hind leg.
fn sitting(toes: bool) -> Vec<Point> {
    let mut points = vec![(357.0, 133.0), (392.0, 179.0)];
    // the bill
    points.extend(arc((432.0, 179.0), 46.0, 0.0, 90.0));
    points.extend([
        (377.0, 225.0),
        (348.0, 256.0),
        // the front leg
        (348.0, 351.5),
        (376.0, 361.0),
        (385.0, 379.0),
        (323.5, 379.0),
        (293.5, 316.0),
    ]);
    if toes {
        points.extend([(260.0, 352.0), (283.5, 352.0), (296.5, 379.0)]);
    } else {
        points.push((263.5, 379.0));
    }
    points.push((131.5, 379.0));
    // the tail
    points.extend(arc((77.0, 261.5), 44.0, 135.0, 336.0));
    points.extend([(156.0, 330.0), (156.0, 278.0), (288.5, 133.0)]);
    points
}

/// its eye
fn eye(radius: f32) -> Vec<Point> {
    arc((334.5, 180.0), radius, 0.0, 360.0)
}

/// where the platypus that sits is drawn
struct Place {
    left: f32,
    top: f32,
    scale: f32,
}

impl Place {
    /// what [`sitting`] spans
    const LEFT: f32 = 33.0;
    const TOP: f32 = 133.0;
    const WIDTH: f32 = 445.0;
    const HEIGHT: f32 = 246.0;

    fn new(left: f32, top: f32, width: f32) -> Self {
        let scale = width / Self::WIDTH;
        Self { left, top, scale }
    }

    fn all(&self, points: &[Point]) -> Vec<Point> {
        let place = |&(x, y): &Point| {
            (
                self.left + (x - Self::LEFT) * self.scale,
                self.top + (y - Self::TOP) * self.scale,
            )
        };
        points.iter().map(place).collect()
    }
}

/// part of a circle, clockwise from the right, in degrees; 360 for a whole one
fn arc((x, y): Point, r: f32, from: f32, to: f32) -> Vec<Point> {
    let steps = ((to - from) / 9.0).ceil() as usize;
    let last = if to - from >= 360.0 { steps - 1 } else { steps };
    let point = |i| {
        let angle: f32 = from + (to - from) * i as f32 / steps as f32;
        let (sin, cos) = angle.to_radians().sin_cos();
        (x + r * cos, y + r * sin)
    };
    (0..=last).map(point).collect()
}

/// a rectangle from its left, top, width and height
fn rect((left, top, width, height): (f32, f32, f32, f32)) -> Vec<Point> {
    let (right, bottom) = (left + width, top + height);
    vec![(left, top), (right, top), (right, bottom), (left, bottom)]
}

/// Bevels the sharpest corners (below 60°) instead of letting them spike
const MITER_LIMIT: f32 = 2.0;

/// A closed polygon's outline `width` wide with mitred corners, as polygons that
/// together cover it: a quad per edge and a wedge per corner, on the outer side.
fn stroke(points: &[Point], width: f32) -> Vec<Vec<Point>> {
    let h = width / 2.0;
    let n = points.len();
    let unit = |a: Point, b: Point| {
        let (dx, dy) = (b.0 - a.0, b.1 - a.1);
        let len = dx.hypot(dy);
        (dx / len, dy / len)
    };
    let mut shapes = Vec::with_capacity(2 * n);
    for i in 0..n {
        let (a, b) = (points[i], points[(i + 1) % n]);
        let (dx, dy) = unit(a, b);
        let (nx, ny) = (-dy * h, dx * h);
        shapes.push(vec![
            (a.0 + nx, a.1 + ny),
            (b.0 + nx, b.1 + ny),
            (b.0 - nx, b.1 - ny),
            (a.0 - nx, a.1 - ny),
        ]);

        // the corner at `b`, between this edge and the next
        let c = points[(i + 2) % n];
        let (ex, ey) = unit(b, c);
        let turn = dx * ey - dy * ex;
        let cos = dx * ex + dy * ey;
        if turn == 0.0 {
            continue;
        }
        // the outer side of the corner is opposite to the direction of the turn
        let side = if turn > 0.0 { -1.0 } else { 1.0 };
        let o1 = (-dy * h * side, dx * h * side);
        let o2 = (-ey * h * side, ex * h * side);
        let mut wedge = vec![b, (b.0 + o1.0, b.1 + o1.1)];
        // miter length / width = 1 / cos(half the turning angle)
        let half_cos = ((1.0 + cos) / 2.0).sqrt();
        if half_cos > 0.0 && 1.0 / half_cos <= MITER_LIMIT {
            let k = 1.0 / (1.0 + cos);
            wedge.push((b.0 + (o1.0 + o2.0) * k, b.1 + (o1.1 + o2.1) * k));
        }
        wedge.push((b.0 + o2.0, b.1 + o2.1));
        shapes.push(wedge);
    }
    shapes
}

/// a color, or nothing: what is below is cut out
type Paint = Option<[u8; 3]>;

/// shapes of one color; a later layer covers the earlier ones
struct Layer {
    shapes: Vec<Vec<Point>>,
    paint: Paint,
}

impl Layer {
    fn new(shapes: Vec<Vec<Point>>, paint: Paint) -> Self {
        Self { shapes, paint }
    }

    fn contains(&self, x: f32, y: f32) -> bool {
        self.shapes.iter().any(|shape| inside(shape, x, y))
    }
}

/// even-odd test of a simple polygon
fn inside(polygon: &[Point], x: f32, y: f32) -> bool {
    let mut inside = false;
    let mut j = polygon.len() - 1;
    for i in 0..polygon.len() {
        let ((xi, yi), (xj, yj)) = (polygon[i], polygon[j]);
        if (yi > y) != (yj > y) && x < (xj - xi) * (y - yi) / (yj - yi) + xi {
            inside = !inside;
        }
        j = i;
    }
    inside
}

/// samples per pixel and axis
const SAMPLES: u32 = 8;

/// Rasterize `layers` into antialiased RGBA pixels (straight alpha), each of which is
/// `scale` units wide and high.
fn render((width, height): (u32, u32), scale: f32, layers: &[Layer]) -> Vec<u8> {
    let step = 1.0 / SAMPLES as f32;
    let mut pixels = Vec::with_capacity((width * height * 4) as usize);
    for py in 0..height {
        for px in 0..width {
            let mut hits = 0u32;
            let mut sum = [0u32; 3];
            for sy in 0..SAMPLES {
                for sx in 0..SAMPLES {
                    let x = (px as f32 + (sx as f32 + 0.5) * step) * scale;
                    let y = (py as f32 + (sy as f32 + 0.5) * step) * scale;
                    let layer = layers.iter().rev().find(|l| l.contains(x, y));
                    if let Some(color) = layer.and_then(|l| l.paint) {
                        hits += 1;
                        for (sum, c) in sum.iter_mut().zip(color) {
                            *sum += c as u32;
                        }
                    }
                }
            }
            let total = SAMPLES * SAMPLES;
            let alpha = (hits * 255 + total / 2) / total;
            // no color where nothing was hit
            let channel = |i: usize| (sum[i] + hits / 2).checked_div(hits).unwrap_or(0) as u8;
            pixels.extend_from_slice(&[channel(0), channel(1), channel(2), alpha as u8]);
        }
    }
    pixels
}

#[cfg(test)]
mod tests {
    use lan_mouse_ipc::{FrontendEvent, Status};

    use super::*;
    use crate::permissions::Permissions;

    const STATES: [IconState; 4] = [
        IconState::Idle,
        IconState::Active,
        IconState::Attention,
        IconState::Stopped,
    ];

    const ALL: Permissions = Permissions {
        accessibility: true,
        input_monitoring: true,
        post_event: true,
    };

    /// a daemon that runs and has told us everything is enabled
    fn healthy() -> State {
        let mut state = State::default();
        state.set_permissions(ALL);
        state.set_process(Process::Spawned);
        state.connected(1);
        state.apply(FrontendEvent::CaptureStatus(Status::Enabled));
        state.apply(FrontendEvent::EmulationStatus(Status::Enabled));
        state
    }

    fn alpha(pixels: &[u8], size: u32, x: u32, y: u32) -> u8 {
        pixels[((y * size + x) * 4 + 3) as usize]
    }

    #[test]
    fn idle_when_everything_is_fine() {
        assert_eq!(icon_state(&healthy(), true), IconState::Idle);
        // also without permissions to check (Windows)
        let mut state = healthy();
        state.set_process(Process::Adopted);
        assert_eq!(icon_state(&state, true), IconState::Idle);
    }

    #[test]
    fn active_while_controlling() {
        let mut state = healthy();
        state.apply(FrontendEvent::Controlling(true));
        assert_eq!(icon_state(&state, false), IconState::Active);
        state.apply(FrontendEvent::Controlling(false));
        assert_eq!(icon_state(&state, false), IconState::Idle);
    }

    #[test]
    fn a_lost_connection_forgets_that_we_were_controlling() {
        let mut state = healthy();
        state.apply(FrontendEvent::Controlling(true));
        state.disconnected();
        assert_eq!(icon_state(&state, false), IconState::Idle);
        state.connected(2);
        assert!(!state.controlling());
    }

    #[test]
    fn a_missing_permission_needs_attention() {
        for missing in [
            Permissions {
                accessibility: false,
                ..ALL
            },
            Permissions {
                input_monitoring: false,
                ..ALL
            },
            Permissions {
                post_event: false,
                ..ALL
            },
        ] {
            let mut state = healthy();
            state.set_permissions(missing);
            // at once, not after a grace period
            assert_eq!(icon_state(&state, false), IconState::Attention);
        }
    }

    #[test]
    fn a_failed_daemon_needs_attention() {
        for process in [
            Process::Exited {
                code: Some(1),
                retry_in: Duration::from_secs(1),
            },
            Process::Exited {
                code: None,
                retry_in: Duration::from_secs(1),
            },
            Process::SpawnFailed {
                error: "no".to_owned(),
                retry_in: Duration::from_secs(2),
            },
            Process::Suspended,
        ] {
            let mut state = healthy();
            state.set_process(process);
            assert_eq!(icon_state(&state, false), IconState::Attention);
        }
    }

    #[test]
    fn a_stopped_service_is_inactive_not_an_alarm() {
        let mut state = healthy();
        state.set_process(Process::Stopped);
        state.disconnected();
        assert_eq!(state.attention(), Attention::None);
        assert_eq!(icon_state(&state, true), IconState::Stopped);
        // nor does a permission matter before it is started again
        state.set_permissions(Permissions {
            accessibility: false,
            ..ALL
        });
        assert_eq!(icon_state(&state, true), IconState::Stopped);
    }

    #[test]
    fn attention_wins_over_active() {
        let mut state = healthy();
        state.apply(FrontendEvent::Controlling(true));
        state.set_permissions(Permissions {
            accessibility: false,
            ..ALL
        });
        assert_eq!(icon_state(&state, false), IconState::Attention);
    }

    #[test]
    fn disabled_capture_or_emulation_needs_attention_once_it_lasts() {
        for event in [
            FrontendEvent::CaptureStatus(Status::Disabled),
            FrontendEvent::EmulationStatus(Status::Disabled),
        ] {
            let mut state = healthy();
            state.apply(event);
            assert_eq!(state.attention(), Attention::Settling);
            assert_eq!(icon_state(&state, false), IconState::Idle);
            assert_eq!(icon_state(&state, true), IconState::Attention);
        }
    }

    #[test]
    fn an_unreachable_daemon_needs_attention_once_it_lasts() {
        let mut state = healthy();
        state.disconnected();
        assert_eq!(icon_state(&state, false), IconState::Idle);
        assert_eq!(icon_state(&state, true), IconState::Attention);
    }

    #[test]
    fn the_start_of_the_daemon_is_not_a_problem() {
        // nothing known, then spawned and connecting, then connected but the
        // daemon has not enabled its backends yet
        let mut state = State::default();
        state.set_permissions(ALL);
        assert_eq!(state.attention(), Attention::None);
        state.set_process(Process::Spawned);
        assert_eq!(state.attention(), Attention::None);
        state.connected(1);
        state.apply(FrontendEvent::CaptureStatus(Status::Disabled));
        state.apply(FrontendEvent::EmulationStatus(Status::Disabled));
        assert_eq!(icon_state(&state, false), IconState::Idle);
        state.apply(FrontendEvent::CaptureStatus(Status::Enabled));
        state.apply(FrontendEvent::EmulationStatus(Status::Enabled));
        assert_eq!(icon_state(&state, true), IconState::Idle);
    }

    #[test]
    fn a_restart_after_a_permission_grant_does_not_flash() {
        let mut state = healthy();
        state.disconnected();
        // the new child, whose connection is not up yet
        state.set_process(Process::Spawned);
        assert_eq!(state.attention(), Attention::None);
        // the old connection's loss may be seen after the new child is reported
        let mut state = healthy();
        state.set_process(Process::Spawned);
        state.disconnected();
        assert_eq!(icon_state(&state, false), IconState::Idle);
    }

    #[test]
    fn settling_counts_from_its_start() {
        let t0 = Instant::now();
        let mut settle = Settle::default();
        assert!(!settle.settled(t0));
        assert!(settle.update(Attention::Settling, t0));
        // already settling: nothing new to schedule
        assert!(!settle.update(Attention::Settling, t0 + Duration::from_secs(2)));
        assert!(!settle.settled(t0 + Settle::GRACE - Duration::from_millis(1)));
        assert!(settle.settled(t0 + Settle::GRACE));
        // it ends; a later one starts over
        assert!(!settle.update(Attention::None, t0 + Duration::from_secs(9)));
        assert!(!settle.settled(t0 + Duration::from_secs(9)));
        assert!(settle.update(Attention::Settling, t0 + Duration::from_secs(10)));
        assert!(!settle.settled(t0 + Duration::from_secs(12)));
        // a failure that is not to be waited for ends it as well
        assert!(!settle.update(Attention::Now, t0 + Duration::from_secs(13)));
        assert!(!settle.settled(t0 + Duration::from_secs(20)));
    }

    #[test]
    fn tooltips() {
        assert_eq!(IconState::Idle.tooltip(), "Perry");
        assert_eq!(
            IconState::Active.tooltip(),
            "Perry: controlling the other computer"
        );
        assert_eq!(IconState::Attention.tooltip(), "Perry: needs attention");
        assert_eq!(IconState::Stopped.tooltip(), "Perry: stopped");
    }

    #[test]
    fn the_template_images_are_black_alpha_masks() {
        for state in STATES {
            let pixels = template_rgba(state);
            let (width, height) = TEMPLATE_SIZE;
            assert_eq!(pixels.len(), (width * height * 4) as usize);
            assert!(pixels.chunks(4).all(|p| p[..3] == [0, 0, 0]));
            assert!(pixels.chunks(4).any(|p| p[3] == 0));
            // also when stopped: faded, it was hardly visible
            assert!(pixels.chunks(4).any(|p| p[3] == u8::MAX), "{state:?}");
            // antialiased edges
            assert!(pixels.chunks(4).any(|p| p[3] > 0 && p[3] < u8::MAX));
        }
    }

    #[test]
    fn the_app_icon_is_a_platypus_on_a_plate() {
        let pixels = app_rgba(64);
        let pixel = |x: usize, y: usize| &pixels[4 * (64 * y + x)..][..4];
        assert_eq!(pixel(0, 0)[3], 0);
        assert_eq!(pixel(32, 4), [SLATE[0], SLATE[1], SLATE[2], u8::MAX]);
        assert_eq!(pixel(32, 32), [BONE[0], BONE[1], BONE[2], u8::MAX]);
    }

    #[test]
    fn the_states_look_different() {
        let template: Vec<_> = STATES.map(template_rgba).into();
        let color: Vec<_> = STATES.map(color_rgba).into();
        for images in [template, color] {
            for (i, a) in images.iter().enumerate() {
                for b in &images[i + 1..] {
                    assert_ne!(a, b);
                }
            }
        }
    }

    #[test]
    fn the_template_is_as_tall_as_other_icons_and_hollow_when_stopped() {
        let [idle, active, attention, stopped] = STATES.map(template_rgba);
        let (width, height) = TEMPLATE_SIZE;
        let at = |pixels: &[u8], x, y| alpha(pixels, width, x, y);
        // 16 points; the line of the outline adds half a point
        for (pixels, rows) in [(&idle, 32), (&stopped, 33)] {
            let seen = |&y: &u32| (0..width).any(|x| at(pixels, x, y) > 127);
            assert_eq!((0..height).filter(seen).count(), rows);
        }
        // the body, and the eye in it
        assert_eq!([at(&idle, 30, 24), at(&idle, 40, 10)], [u8::MAX, 0]);
        assert_eq!([at(&stopped, 30, 24), at(&stopped, 40, 10)], [0, u8::MAX]);
        // the badge is above the tail and has a sign in it
        assert_eq!(at(&idle, 3, 7), 0);
        assert_eq!([at(&active, 3, 7), at(&attention, 3, 7)], [u8::MAX; 2]);
        assert_eq!([at(&active, 6, 7), at(&attention, 6, 7)], [0, u8::MAX]);
    }

    #[test]
    fn the_color_icon_is_bone_and_ink_with_an_ink_contour() {
        let [idle, active, _, stopped] = STATES.map(color_rgba);
        let at = |pixels: &[u8], x: u32, y: u32| {
            let i = ((y * COLOR_SIZE + x) * 4) as usize;
            [pixels[i], pixels[i + 1], pixels[i + 2], pixels[i + 3]]
        };
        let [bone, ink] = [BONE, INK].map(|c| [c[0], c[1], c[2], u8::MAX]);
        // the body, below it the contour, and nothing around it
        assert_eq!([at(&idle, 15, 18), at(&stopped, 15, 18)], [bone, ink]);
        for pixels in [&idle, &stopped] {
            assert_eq!(at(pixels, 15, 25)[..3], INK);
            assert_eq!(at(pixels, 2, 2)[3], 0);
        }
        assert_eq!(at(&active, 4, 6), bone);
    }

    #[test]
    fn stroke_corners_are_mitred() {
        // a square's outline, 2 wide, around (2..10): the corner is square
        let square = [(2.0, 2.0), (10.0, 2.0), (10.0, 10.0), (2.0, 10.0)];
        let layer = Layer::new(stroke(&square, 2.0), Some([0, 0, 0]));
        assert!(layer.contains(1.1, 1.1));
        assert!(layer.contains(10.9, 10.9));
        assert!(layer.contains(6.0, 1.1));
        assert!(!layer.contains(6.0, 6.0));
        assert!(!layer.contains(0.9, 0.9));
    }

    #[test]
    fn a_sharp_corner_is_bevelled_not_spiked() {
        // a 30° tip would reach 1/sin(15°) = 3.9 stroke widths out when mitred
        let tip = [(0.0, 0.0), (10.0, -2.7), (10.0, 2.7)];
        let layer = Layer::new(stroke(&tip, 2.0), Some([0, 0, 0]));
        assert!(!layer.contains(-0.5, 0.0));
        assert!(layer.contains(-0.2, 0.0));
    }

    /// where the pictures of an icon file start and how wide they are
    fn pictures(ico: &[u8]) -> Vec<(u32, usize)> {
        let count = u16::from_le_bytes([ico[4], ico[5]]) as usize;
        let entries = ico[6..].chunks(16).take(count);
        let width = |b: u8| if b == 0 { 256 } else { b as u32 };
        let offset = |e: &[u8]| u32::from_le_bytes(e[12..16].try_into().unwrap()) as usize;
        entries.map(|e| (width(e[0]), offset(e))).collect()
    }

    #[test]
    fn the_icon_of_the_programs_is_the_one_drawn_here() {
        let ico = include_bytes!("../../build-aux/perry.ico");
        let pictures = pictures(ico);
        assert_eq!(pictures.iter().map(|p| p.0).collect::<Vec<_>>(), ICO_SIZES);
        // the large ones take long to draw in a debug build
        for (size, offset) in pictures.into_iter().filter(|p| p.0 <= 64) {
            let drawn = bitmap(size);
            let filed = &ico[offset..offset + drawn.len()];
            // another computer may round differently
            let same = drawn.iter().zip(filed).all(|(a, b)| a.abs_diff(*b) <= 4);
            assert!(
                same,
                "{size}: run `cargo test -p perry-tray write_ico -- --ignored`"
            );
        }
    }

    const ICO_SIZES: [u32; 9] = [16, 20, 24, 32, 40, 48, 64, 128, 256];

    /// a picture in an icon file: a header, the pixels from the bottom up as BGRA, and a
    /// mask that is not used
    fn bitmap(size: u32) -> Vec<u8> {
        let mut out = Vec::new();
        // the height counts the mask as well
        for v in [40, size, 2 * size, 1 | 32 << 16, 0, 0, 0, 0, 0, 0] {
            out.extend(v.to_le_bytes());
        }
        let rgba = app_rgba(size);
        for row in rgba.chunks(4 * size as usize).rev() {
            out.extend(row.chunks(4).flat_map(|p| [p[2], p[1], p[0], p[3]]));
        }
        let mask = size.div_ceil(32) * 4 * size;
        out.resize(out.len() + mask as usize, 0);
        out
    }

    #[test]
    #[ignore = "writes build-aux/perry.ico"]
    fn write_ico() {
        let pictures = ICO_SIZES.map(bitmap);
        let mut out = vec![0, 0, 1, 0, ICO_SIZES.len() as u8, 0];
        let mut offset = 6 + 16 * ICO_SIZES.len() as u32;
        for (size, picture) in ICO_SIZES.iter().zip(&pictures) {
            // 0 is 256
            out.extend([*size as u8, *size as u8, 0, 0, 1, 0, 32, 0]);
            out.extend((picture.len() as u32).to_le_bytes());
            out.extend(offset.to_le_bytes());
            offset += picture.len() as u32;
        }
        out.extend(pictures.concat());
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../build-aux/perry.ico");
        std::fs::write(path, out).unwrap();
    }
}
