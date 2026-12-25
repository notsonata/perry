//! The tray icon: which state to show, and the platypus drawn in code
//! for each of them. The artwork is `design/icons/platypus/`: the polygons, stroke
//! widths and colors below are read off its SVGs and PNGs.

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

/// width and height of the macOS menu bar icon in pixels (18 pt at 2x)
pub const TEMPLATE_SIZE: u32 = 36;
/// width and height of the Windows tray icon in pixels
pub const COLOR_SIZE: u32 = 32;

/// The artwork is drawn on a 100×100 canvas, like the SVGs of the pack.
const CANVAS: f32 = 100.0;

/// `TEMPLATE_SIZE`² RGBA pixels for a macOS template image, which only uses the
/// alpha channel and recolours the icon to match the menu bar. As in
/// `menubar-*.svg`: an outline, the slightly larger solid body, or the outline
/// and an exclamation mark. Stopped is the outline, faded.
pub fn template_rgba(state: IconState) -> Vec<u8> {
    let ink = [0, 0, 0];
    let mut layers = Vec::new();
    match state {
        IconState::Idle | IconState::Attention | IconState::Stopped => {
            layers.push(Layer::new(stroke(&OUTLINE, OUTLINE_WIDTH), ink));
        }
        IconState::Active => layers.push(Layer::new(vec![SOLID.to_vec()], ink)),
    }
    if state == IconState::Attention {
        let bang = [(81.0, 9.0, 8.0, 15.0), (81.0, 28.0, 8.0, 7.0)];
        layers.push(Layer::new(bang.map(rect).to_vec(), ink));
    }
    faded(state, render(TEMPLATE_SIZE, CANVAS, &layers))
}

/// a stopped service looks switched off, as disabled items of both systems do
fn faded(state: IconState, mut pixels: Vec<u8>) -> Vec<u8> {
    if state == IconState::Stopped {
        for pixel in pixels.chunks_mut(4) {
            pixel[3] = (pixel[3] as u32 * 2 / 5) as u8;
        }
    }
    pixels
}

const BONE: [u8; 3] = [0xF4, 0xF0, 0xE8];
const INK: [u8; 3] = [0x18, 0x1B, 0x20];

/// `COLOR_SIZE`² RGBA pixels for the Windows notification area: the bone coloured
/// platypus with an ink contour (as `tray-*.png`). Active swaps the two; needing
/// attention adds an exclamation mark badge, and stopped is faded. Both colours are visible on a light
/// and on a dark taskbar, because each is next to the other.
pub fn color_rgba(state: IconState) -> Vec<u8> {
    // the badge below is laid out in pixels
    const K: f32 = COLOR_SIZE as f32 / CANVAS;
    let silhouette = scaled(&OUTLINE, K);
    // paint-order: stroke first, so only the outer half of the stroke shows
    let (fill, line) = match state {
        IconState::Active => (INK, BONE),
        IconState::Idle | IconState::Attention | IconState::Stopped => (BONE, INK),
    };
    let mut layers = vec![
        Layer::new(stroke(&silhouette, CONTOUR_WIDTH * K), line),
        Layer::new(vec![silhouette], fill),
    ];
    if state == IconState::Attention {
        // a square badge in the empty corner above the snout, on whole pixels
        layers.push(Layer::new(vec![rect((20.0, 0.0, 12.0, 11.0))], BONE));
        layers.push(Layer::new(vec![rect((21.0, 1.0, 10.0, 9.0))], INK));
        let bang = [(25.0, 2.0, 2.0, 4.0), (25.0, 7.0, 2.0, 2.0)];
        layers.push(Layer::new(bang.map(rect).to_vec(), BONE));
    }
    faded(state, render(COLOR_SIZE, COLOR_SIZE as f32, &layers))
}

/// width and height of [`app_rgba`] for the window's icon
pub const APP_SIZE: u32 = 256;

/// `size`² RGBA pixels of the app icon, for where it does not come from the app
/// bundle: `app-icon.svg` with a plain plate and without its margin.
pub fn app_rgba(size: u32) -> Vec<u8> {
    // where the plate and the platypus are in the 1024 units of the SVG
    const PLATE: (f32, f32) = (100.0, 824.0);
    let plate = superellipse(PLATE.1).to_vec();
    let place = |&(x, y): &Point| (172.0 - PLATE.0 + 6.8 * x, 160.0 - PLATE.0 + 6.8 * y);
    let silhouette = OUTLINE.iter().map(place).collect();
    let layers = [
        Layer::new(vec![plate], SLATE),
        Layer::new(vec![silhouette], BONE),
    ];
    render(size, PLATE.1, &layers)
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

/// The platypus of `design/icons/platypus/`, 22 vertices on the 100×100 canvas
/// (`mark.svg`, `menubar-idle.svg`). Drawn as an outline and as the tray icon.
const OUTLINE: [Point; 22] = [
    (6.0, 62.0),
    (11.5, 55.5),
    (26.0, 53.0),
    (34.5, 39.0),
    (46.5, 34.5),
    (60.0, 39.0),
    (68.5, 36.0),
    (75.5, 40.0),
    (79.5, 45.5),
    (94.0, 48.0),
    (91.0, 53.5),
    (76.5, 53.5),
    (65.5, 59.0),
    (69.0, 65.5),
    (58.5, 65.5),
    (54.5, 61.0),
    (42.0, 61.0),
    (42.5, 65.5),
    (32.0, 65.5),
    (27.5, 62.0),
    (20.0, 65.5),
    (10.5, 65.5),
];

/// the same animal a little larger, for the solid icon (`menubar-active.svg`):
/// without a stroke it would look smaller than the outline does
const SOLID: [Point; 22] = [
    (3.5, 62.6),
    (9.3, 55.8),
    (24.6, 53.2),
    (33.6, 38.4),
    (46.3, 33.6),
    (60.6, 38.4),
    (69.6, 35.2),
    (77.0, 39.4),
    (81.2, 45.2),
    (96.5, 47.9),
    (93.3, 53.7),
    (78.0, 53.7),
    (66.4, 59.5),
    (70.1, 66.4),
    (59.0, 66.4),
    (54.8, 61.6),
    (41.5, 61.6),
    (42.1, 66.4),
    (31.0, 66.4),
    (26.2, 62.6),
    (18.3, 66.4),
    (8.3, 66.4),
];

/// stroke width of the menu bar outline, on the canvas
const OUTLINE_WIDTH: f32 = 5.4;
/// Stroke width of the Windows contour, on the canvas, of which only the outer
/// half shows. It is what `tray-32.png` looks like; `tray-256.png` has a thinner
/// contour (6.5), which would not hold up at the size of the notification area.
const CONTOUR_WIDTH: f32 = 9.0;

fn scaled(points: &[Point], k: f32) -> Vec<Point> {
    points.iter().map(|&(x, y)| (x * k, y * k)).collect()
}

/// a rectangle from its left, top, width and height
fn rect((left, top, width, height): (f32, f32, f32, f32)) -> Vec<Point> {
    let (right, bottom) = (left + width, top + height);
    vec![(left, top), (right, top), (right, bottom), (left, bottom)]
}

/// SVG's default `stroke-miterlimit` is 4; the pack sets 2, which bevels the
/// sharpest corners (below 60°) instead of letting them spike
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

/// shapes of one color; a later layer covers the earlier ones
struct Layer {
    shapes: Vec<Vec<Point>>,
    color: [u8; 3],
}

impl Layer {
    fn new(shapes: Vec<Vec<Point>>, color: [u8; 3]) -> Self {
        Self { shapes, color }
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

/// Rasterize `layers`, drawn on a `view`-unit square, into `size`² antialiased
/// RGBA pixels (straight alpha).
fn render(size: u32, view: f32, layers: &[Layer]) -> Vec<u8> {
    let scale = view / size as f32;
    let step = 1.0 / SAMPLES as f32;
    let mut pixels = Vec::with_capacity((size * size * 4) as usize);
    for py in 0..size {
        for px in 0..size {
            let mut hits = 0u32;
            let mut sum = [0u32; 3];
            for sy in 0..SAMPLES {
                for sx in 0..SAMPLES {
                    let x = (px as f32 + (sx as f32 + 0.5) * step) * scale;
                    let y = (py as f32 + (sy as f32 + 0.5) * step) * scale;
                    if let Some(layer) = layers.iter().rev().find(|l| l.contains(x, y)) {
                        hits += 1;
                        for (sum, c) in sum.iter_mut().zip(layer.color) {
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
            assert_eq!(pixels.len(), (TEMPLATE_SIZE * TEMPLATE_SIZE * 4) as usize);
            assert!(pixels.chunks(4).all(|p| p[..3] == [0, 0, 0]));
            assert!(pixels.chunks(4).any(|p| p[3] == 0));
            let solid = pixels.chunks(4).any(|p| p[3] == u8::MAX);
            assert_eq!(solid, state != IconState::Stopped, "{state:?}");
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
    fn the_template_has_an_outline_or_a_solid_body() {
        // the middle of the body: hollow when idle, filled when active
        let (x, y) = (14, 20);
        let idle = template_rgba(IconState::Idle);
        let active = template_rgba(IconState::Active);
        assert_eq!(alpha(&idle, TEMPLATE_SIZE, x, y), 0);
        assert_eq!(alpha(&active, TEMPLATE_SIZE, x, y), u8::MAX);
        // the mark is there only when attention is needed, and not in the body
        let attention = template_rgba(IconState::Attention);
        assert_eq!(alpha(&idle, TEMPLATE_SIZE, 30, 5), 0);
        assert_eq!(alpha(&attention, TEMPLATE_SIZE, 30, 5), u8::MAX);
        assert_eq!(alpha(&attention, TEMPLATE_SIZE, x, y), 0);
    }

    #[test]
    fn the_color_icon_is_bone_with_an_ink_contour() {
        let size = COLOR_SIZE;
        let at = |pixels: &[u8], x: u32, y: u32| {
            let i = ((y * size + x) * 4) as usize;
            [pixels[i], pixels[i + 1], pixels[i + 2], pixels[i + 3]]
        };
        let idle = color_rgba(IconState::Idle);
        let active = color_rgba(IconState::Active);
        // inside the body; the corner is empty
        let (x, y) = (14, 17);
        assert_eq!(at(&idle, x, y), [0xF4, 0xF0, 0xE8, 255]);
        assert_eq!(at(&active, x, y), [0x18, 0x1B, 0x20, 255]);
        assert_eq!(at(&idle, 0, 31)[3], 0);
        // the badge sits in the corner that is empty otherwise
        let attention = color_rgba(IconState::Attention);
        assert_eq!(at(&idle, 24, 3)[3], 0);
        assert_eq!(at(&attention, 23, 3), [0x18, 0x1B, 0x20, 255]);
        assert_eq!(at(&attention, 26, 4), [0xF4, 0xF0, 0xE8, 255]);
    }

    #[test]
    fn stroke_corners_are_mitred() {
        // a square's outline, 2 wide, around (2..10): the corner is square
        let square = [(2.0, 2.0), (10.0, 2.0), (10.0, 10.0), (2.0, 10.0)];
        let layer = Layer::new(stroke(&square, 2.0), [0, 0, 0]);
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
        let layer = Layer::new(stroke(&tip, 2.0), [0, 0, 0]);
        assert!(!layer.contains(-0.5, 0.0));
        assert!(layer.contains(-0.2, 0.0));
    }
}
