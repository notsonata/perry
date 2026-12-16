//! The command line and the three modes.

use std::{
    collections::BTreeMap, fs, path::PathBuf, sync::atomic::Ordering, thread, time::Duration,
};

use clap::{Args, Parser, Subcommand, ValueEnum};
use windows::{
    Wdk::System::SystemServices::RtlGetVersion,
    Win32::{
        Foundation::{HWND, POINT, RECT},
        Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint},
        System::{Diagnostics::Debug::MessageBeep, SystemInformation::OSVERSIONINFOW},
        UI::{
            HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext},
            WindowsAndMessaging::{BringWindowToTop, MB_OK, SetForegroundWindow},
        },
    },
};

use crate::{
    data::{self, Files, OPTIONS, Options},
    desktop, input,
    report::{answer, between, lock, log, mark, marked, now, print_results},
    safety::{self, pause, wait},
    ui::{self, Role},
};

type Outcome = Result<(), String>;

/// Dev-only probe for dragging files across the screen edge. Quit Perry first, and do not start
/// this as administrator.
///
/// Every run ends after 30 s at the latest; Ctrl+C ends it at once.
#[derive(Parser, Debug)]
#[command(version)]
struct Cli {
    #[command(subcommand)]
    mode: Mode,
    /// Only say what would be done: no window, no injected input
    #[arg(long, global = true)]
    dry_run: bool,
}

#[derive(Subcommand, Clone, Debug)]
enum Mode {
    /// A: you drag files to the left or right edge and keep holding; the probe ends that drag
    TakeOver(TakeOver),
    /// B: the probe presses, drags made-up files and drops them; hands off the mouse
    Continue(Continue),
    /// You drag the probe's card over other programs; it lists what they ask for
    Hover(Hover),
}

#[derive(Args, Clone, Debug)]
struct TakeOver {
    /// How the local drag is ended
    #[arg(long, value_enum, default_value = "release")]
    end: TakeOverEnd,
    /// What happens to your movement and your release after that
    #[arg(long, value_enum, default_value = "let-through")]
    real: Real,
    /// Draw the accepting window, instead of nearly invisible
    #[arg(long)]
    visible: bool,
    /// Where Perry's other device is
    #[arg(long, value_enum, default_value = "sides")]
    edge: Edges,
}

/// The edges at which a drag is taken over.
#[derive(Clone, Copy, Debug, PartialEq, ValueEnum)]
enum Edges {
    /// left or right
    Sides,
    Top,
    Bottom,
}

impl Edges {
    fn reached(self, at: POINT) -> Option<&'static str> {
        match self {
            Self::Sides => input::at_edge(at),
            Self::Top => input::is_outside(at.x, at.y - 2).then_some("top"),
            Self::Bottom => input::is_outside(at.x, at.y + 2).then_some("bottom"),
        }
    }

    fn text(self) -> &'static str {
        match self {
            Self::Sides => "LEFT or RIGHT",
            Self::Top => "TOP",
            Self::Bottom => "BOTTOM",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, ValueEnum)]
enum TakeOverEnd {
    /// an injected release over the probe's own window
    Release,
    /// an injected Escape
    Escape,
}

#[derive(Clone, Copy, Debug, PartialEq, ValueEnum)]
enum Real {
    LetThrough,
    /// drop them in a mouse hook, as Perry does while it controls the other machine
    Swallow,
}

#[derive(Args, Clone, Debug)]
struct Continue {
    #[arg(long, value_enum, default_value = "folder")]
    target: Target,
    #[arg(long, value_enum, default_value = "drop")]
    end: ContinueEnd,
    #[arg(long, value_enum, default_value = "several")]
    files: Files,
    /// Do not let Explorer fetch the contents in the background
    #[arg(long)]
    no_async: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, ValueEnum)]
enum Target {
    /// an Explorer window on a temporary folder, opened by the probe
    Folder,
    /// the place on the desktop you point at during the countdown
    Desktop,
}

#[derive(Clone, Copy, Debug, PartialEq, ValueEnum)]
enum ContinueEnd {
    Drop,
    /// an injected Escape over the target
    Escape,
    /// QueryContinueDrag returns "cancel", nothing is injected but a movement
    Query,
    /// a release over a window of the probe that accepts nothing
    Nowhere,
    /// back to the edge, and a release over the probe's accepting window
    Edge,
}

#[derive(Args, Clone, Debug)]
struct Hover {
    #[arg(long, value_enum, default_value = "several")]
    files: Files,
    /// Also offer the path of a small existing file (CF_HDROP), as Explorer does
    #[arg(long)]
    with_file: bool,
}

const TAKE_OVER_EYE: &[&str] = &[
    "Did the image of the files go away at once",
    "Did a tray for sharing appear at the top of the screen",
    "Did anything open, move or get selected that should not",
    "Afterwards: do clicking and dragging in the source program work normally",
];
const CONTINUE_EYE: &[&str] = &[
    "Was the card with icon, name and \"+2 more\" at the pointer at once, and all the way",
    "Did it change over the target (text like \"Copy to\")",
    "What did you see while the content came (placeholder, progress window, size)",
    "Could you use Explorer meanwhile",
    "Was there a question or a warning",
];
const HOVER_EYE: &[&str] = &["Which programs showed that they would take the files"];

pub fn run() {
    let cli = Cli::parse();
    let (files, asynchronous) = match &cli.mode {
        Mode::TakeOver(_) => (Files::One, true),
        Mode::Continue(c) => (c.files, !c.no_async),
        Mode::Hover(h) => (h.files, true),
    };
    let _ = OPTIONS.set(Options {
        files,
        asynchronous,
    });
    // SAFETY: before any window exists; all coordinates are then real pixels.
    let _ = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    if cli.dry_run {
        return dry_run(&cli.mode);
    }
    if desktop::elevated() {
        eprintln!(
            "This runs as ADMINISTRATOR. Windows then lets no drag in from Explorer. Start it \
             from a normal terminal. Nothing was done."
        );
        std::process::exit(1);
    }
    if input::buttons_swapped() {
        eprintln!("The mouse buttons are swapped in Windows, which this probe does not handle.");
        std::process::exit(1);
    }
    safety::install();
    if let Err(e) = ui::prepare() {
        eprintln!("cannot start: {e}");
        safety::finish(1);
    }
    thread::spawn(move || {
        let (outcome, by_eye) = match &cli.mode {
            Mode::TakeOver(args) => (take_over(args), TAKE_OVER_EYE),
            Mode::Continue(args) => (go_on(args), CONTINUE_EYE),
            Mode::Hover(args) => (hover(args), HOVER_EYE),
        };
        input::release_if_held();
        ui::hide_all();
        answer("In front at the end", desktop::front_text());
        answer("Left button at the very end", input::left_button_text());
        answer(
            "Run",
            match &outcome {
                Ok(()) => "complete".into(),
                Err(e) => format!("NOT COMPLETE: {e}"),
            },
        );
        print_results(&format!("{}, {:?}", windows_version(), cli.mode), by_eye);
        safety::finish(u32::from(outcome.is_err()));
    });
    ui::run_messages();
}

fn windows_version() -> String {
    let mut version = OSVERSIONINFOW {
        dwOSVersionInfoSize: size_of::<OSVERSIONINFOW>() as u32,
        ..Default::default()
    };
    // SAFETY: the structure has its size set.
    let _ = unsafe { RtlGetVersion(&mut version) };
    format!(
        "Windows {}.{} build {}",
        version.dwMajorVersion, version.dwMinorVersion, version.dwBuildNumber
    )
}

fn countdown() -> Outcome {
    for seconds in (1..=3).rev() {
        println!("  {seconds} ...");
        pause(1.)?;
    }
    let front = desktop::front_text();
    if front.contains("ADMINISTRATOR") {
        println!("IN FRONT: {front}. Click on another window.");
    }
    answer("In front after the countdown", front);
    Ok(())
}

// --- A ---

fn take_over(args: &TakeOver) -> Outcome {
    ui::VISIBLE.store(args.visible, Ordering::SeqCst);
    input::start_hook(args.real == Real::Swallow)?;
    println!(
        "YOU: after the countdown drag files (do not open them) to the {} edge of the screen and \
         KEEP HOLDING. After the beep move on for 2 s, then let go.",
        args.edge.text()
    );
    countdown()?;
    log("drag now");

    let (edge, at) = wait_for_edge(args.edge)?;
    mark("showing the window");
    ui::show(Role::Acceptor, at)?;
    mark("window shown");
    // The window is there, but does the drag notice it without a movement?
    let still = wait(0.15, || marked("DragEnter").is_some())?;
    if !still {
        wiggle(at, "DragEnter")?;
    }
    answer("A2 edge", edge);
    answer(
        "A2 window shown -> DragEnter",
        between("window shown", "DragEnter"),
    );
    answer(
        "A2 it needed an injected movement",
        if still { "no" } else { "yes" },
    );
    wait(1., || marked("names read").is_some())?;
    let entered = lock(&ui::ENTERED).clone();
    if let Some((count, names, formats)) = &entered {
        answer(
            "A1/A4 dragged, seen by the window",
            format!("{count}, {names}"),
        );
        answer("A1/A4 formats", formats.clone());
        answer(
            "A1 reading the names took",
            between("DragEnter", "names read"),
        );
        log(format!("being dragged: {names}"));
    }
    // Never release over something else: that would move or copy the user's files.
    if entered.is_none() || marked("DragLeave").is_some() || !input::left_button() {
        ui::hide_all();
        return Err(
            "you let go, or no drag came into the probe's window, so nothing was injected".into(),
        );
    }

    input::drag_ends_now();
    mark("end injected");
    let finished = match args.end {
        TakeOverEnd::Release => {
            input::release(at)?;
            "Drop"
        }
        TakeOverEnd::Escape => {
            input::escape()?;
            "DragLeave"
        }
    };
    wait(2., || marked(finished).is_some())?;
    if wait(2., || !drag_loop_runs())? {
        mark("the source's drag loop is gone");
    }
    ui::hide_all();
    // SAFETY: a plain sound.
    let _ = unsafe { MessageBeep(MB_OK) };
    for step in ["Drop", "DragLeave", "the source's drag loop is gone"] {
        answer(
            format!("A2 injected {:?} -> {step}", args.end),
            between("end injected", step),
        );
    }
    answer(
        "A3 left button after that, yours still down",
        input::left_button_text(),
    );
    log("beep: move on for 2 s, then let go");
    if !wait(10., || marked("real release").is_some())? {
        answer("A3 your release", "not seen within 10 s");
    }
    pause(0.1)?;
    answer(
        "A3 left button after your release",
        input::left_button_text(),
    );
    pause(1.)?;
    let what = match args.real {
        Real::LetThrough => "let through",
        Real::Swallow => "swallowed",
    };
    answer(
        format!("A3 real events up to your release ({what})"),
        input::seen(false),
    );
    answer("A3 real events in the second after it", input::seen(true));
    Ok(())
}

/// A hint only, see `input::capture_class`.
fn drag_loop_runs() -> bool {
    input::capture_class().is_some_and(|class| class.eq_ignore_ascii_case("CLIPBRDWNDCLASS"))
}

/// Small movements to and fro until something happened, at most 2 s.
fn wiggle(at: POINT, until: &str) -> Outcome {
    let end = now() + 2000.;
    let mut side = 2;
    while marked(until).is_none() && now() < end {
        side = -side;
        input::move_to(POINT {
            x: at.x + side,
            y: at.y,
        })?;
        pause(0.01)?;
    }
    Ok(())
}

/// Wait until the pointer is at an edge with the button held. Whether files are dragged is not
/// known here; the hints show whether it could be.
fn wait_for_edge(edges: Edges) -> Result<(&'static str, POINT), String> {
    let mut pressed: Option<(f64, POINT)> = None;
    let mut hints: BTreeMap<String, f64> = BTreeMap::new();
    let mut edge = None;
    wait(60., || {
        if !input::left_button() {
            pressed = None;
            hints.clear();
            return false;
        }
        let at = input::pointer();
        let (since, from) = *pressed.get_or_insert_with(|| (now(), at));
        let mut hint = |name: String| {
            hints.entry(name).or_insert(now() - since);
        };
        if let Some(class) = input::capture_class() {
            hint(format!("the mouse is captured by a window {class}"));
        }
        if input::shell_image_exists() {
            hint("a window SysDragImage exists".into());
        }
        if marked("EVENT_OBJECT_DRAGSTART").is_some_and(|time| time >= since) {
            hint("EVENT_OBJECT_DRAGSTART came".into());
        }
        let moved = (at.x - from.x).abs() + (at.y - from.y).abs() > 50;
        edge = edges.reached(at).filter(|_| moved).map(|edge| (edge, at));
        edge.is_some()
    })?;
    mark("at the edge");
    let hints: Vec<_> = hints
        .iter()
        .map(|(hint, time)| format!("{hint} ({time:.0} ms after the press)"))
        .collect();
    answer(
        "A1 hints from outside before the window was shown",
        match hints.is_empty() {
            true => "none".into(),
            false => hints.join("; "),
        },
    );
    edge.ok_or("no edge".into())
}

// --- B ---

/// Where to drop.
struct Place {
    at: POINT,
    /// the top-level window that has to be there
    window: HWND,
    folder: PathBuf,
}

fn go_on(args: &Continue) -> Outcome {
    println!(
        "YOU: {}hands off mouse and keyboard after the countdown, just watch the pointer.",
        match args.target {
            Target::Folder => "",
            Target::Desktop =>
                "point at an EMPTY place of the desktop (no icon, no window) now and stay there; ",
        }
    );
    countdown()?;
    let place = match args.target {
        Target::Desktop => desktop_place()?,
        Target::Folder => folder_place()?,
    };
    let start = beside(place.at);
    input::glide(start, Duration::from_millis(200))?;
    answer("B1 in front before the press", desktop::front_text());
    let card = ui::show(Role::Source, start)?;
    mark("window shown");
    if !wait(1., || is_ours(start, card))? {
        return Err("the probe's window did not come to the top, so nothing was pressed".into());
    }
    mark("window is the one under the pointer");
    mark("press injected");
    input::press(start)?;
    if !wait(1.5, || marked("first QueryContinueDrag").is_some())? {
        // it may only wake up with a movement
        wiggle(start, "first QueryContinueDrag")?;
        answer("B1 the drag needed a movement to start", "yes");
    }
    if marked("DoDragDrop called").is_none() || marked("DoDragDrop returned").is_some() {
        answer("B1 the native drag started", "NO");
        return Err(format!(
            "the press did not start a drag: {}",
            lock(&ui::RETURNED)
        ));
    }
    input::glide(place.at, Duration::from_millis(900))?;
    for (question, from, to) in [
        (
            "B1 window shown -> under the pointer for the system",
            "window shown",
            "window is the one under the pointer",
        ),
        (
            "B1 press -> WM_LBUTTONDOWN",
            "press injected",
            "press arrived in the window",
        ),
        (
            "B1 press -> DoDragDrop called",
            "press injected",
            "DoDragDrop called",
        ),
        (
            "B1 press -> first QueryContinueDrag",
            "press injected",
            "first QueryContinueDrag",
        ),
        (
            "B1 press -> a target accepts",
            "press injected",
            "a target accepts the files",
        ),
    ] {
        answer(question, between(from, to));
    }
    answer("B1 in front during the drag", desktop::front_text());
    pause(0.3)?;
    answer("B6 asked for before the end", data::all_asked());

    match args.end {
        ContinueEnd::Drop => drop_and_watch(args, &place)?,
        ContinueEnd::Escape => {
            mark("end injected");
            input::escape()?;
            wait(3., || marked("DoDragDrop returned").is_some())?;
            input::release(place.at)?;
        }
        ContinueEnd::Query => {
            mark("end injected");
            ui::cancel_our_drag();
            wait(3., || marked("DoDragDrop returned").is_some())?;
            input::release(place.at)?;
        }
        ContinueEnd::Nowhere => {
            let deaf = ui::show(Role::Deaf, place.at)?;
            if !wait(1., || is_ours(place.at, deaf))? {
                input::escape()?;
                return Err("the window that accepts nothing did not come to the top".into());
            }
            let there = POINT {
                x: place.at.x + 20,
                y: place.at.y,
            };
            input::glide(there, Duration::from_millis(100))?;
            mark("end injected");
            input::release(there)?;
            wait(4., || marked("DoDragDrop returned").is_some())?;
        }
        ContinueEnd::Edge => back_to_edge(place.at)?,
    }
    if args.end != ContinueEnd::Drop {
        pause(1.)?;
        answer(
            format!("B5 end ({:?}) -> DoDragDrop returned", args.end),
            between("end injected", "DoDragDrop returned"),
        );
        answer(
            "B5 the content was asked for",
            match marked("content asked for") {
                Some(_) => "YES",
                None => "no",
            },
        );
    }
    answer("B DoDragDrop said", lock(&ui::RETURNED).clone());
    answer("B6 asked for in all", data::all_asked());
    Ok(())
}

fn desktop_place() -> Result<Place, String> {
    let at = input::pointer();
    let window = desktop::window_at(at);
    if !desktop::is_desktop(window) {
        return Err("the pointer is not over the desktop, nothing was done".into());
    }
    Ok(Place {
        at,
        window,
        folder: desktop::desktop_folder()?,
    })
}

fn folder_place() -> Result<Place, String> {
    let folder = safety::temp_folder().map_err(|e| e.to_string())?.to_owned();
    let name = folder
        .file_name()
        .expect("has a name")
        .to_string_lossy()
        .into_owned();
    let before = desktop::explorer_windows();
    desktop::open_folder(&folder)?;
    let mut window = None;
    wait(8., || {
        window = desktop::explorer_windows()
            .into_iter()
            .find(|window| desktop::title(*window).contains(&name));
        window.is_some()
    })?;
    let window = window.ok_or("no Explorer window with the temporary folder was found")?;
    if before.contains(&window) {
        log("Explorer opened a tab in one of your windows: please close it yourself");
    } else {
        safety::close_at_the_end(window);
    }
    pause(1.)?; // its opening animation and layout
    let RECT {
        left,
        top,
        right,
        bottom,
    } = desktop::bounds(window);
    let at = POINT {
        x: left + (right - left) / 2,
        y: top + (bottom - top) * 7 / 10,
    };
    if desktop::window_at(at) != window {
        // SAFETY: a window of Explorer; a refusal shows in the check below.
        unsafe {
            let _ = BringWindowToTop(window);
            let _ = SetForegroundWindow(window);
        }
    }
    if !wait(1., || desktop::window_at(at) == window)? {
        return Err("the Explorer window is covered by another one, nothing was done".into());
    }
    Ok(Place { at, window, folder })
}

fn is_ours(at: POINT, window: isize) -> bool {
    desktop::window_at(at).0 as isize == window
}

/// A place on the same display, away from the target.
fn beside(target: POINT) -> POINT {
    let display = display_of(target);
    let way = match target.x < (display.left + display.right) / 2 {
        true => 400,
        false => -400,
    };
    POINT {
        x: target.x + way,
        y: target.y,
    }
}

fn display_of(at: POINT) -> RECT {
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: the structure has its size set.
    let _ = unsafe { GetMonitorInfoW(MonitorFromPoint(at, MONITOR_DEFAULTTONEAREST), &mut info) };
    info.rcMonitor
}

fn drop_and_watch(args: &Continue, place: &Place) -> Outcome {
    if desktop::window_at(place.at) != place.window {
        input::escape()?;
        wait(1., || marked("DoDragDrop returned").is_some())?;
        return Err("something else came over the target, cancelled with Escape".into());
    }
    let entries = data::entries();
    if args.target == Target::Desktop {
        let names: Vec<_> = entries.iter().map(|entry| entry.name.clone()).collect();
        if let Err(e) = safety::will_create(&place.folder, &names) {
            input::escape()?;
            return Err(e);
        }
    }
    mark("end injected");
    input::release(place.at)?;

    let mut slowest = 0f64;
    let mut next_question = 0.;
    // what is to be seen in the folder: name -> (first seen, size then)
    let mut files: BTreeMap<String, (f64, u64)> = BTreeMap::new();
    let released = marked("end injected").unwrap_or_default();
    let result = wait(25., || {
        for entry in &entries {
            if let Ok(found) = fs::metadata(place.folder.join(&entry.name)) {
                files.entry(entry.name.clone()).or_insert_with(|| {
                    log(format!("exists: {} with {} bytes", entry.name, found.len()));
                    (now() - released, found.len())
                });
            }
        }
        if now() >= next_question {
            slowest = slowest.max(desktop::answer_time(place.window));
            next_question = now() + 100.;
        }
        thread::sleep(Duration::from_millis(5));
        data::all_read()
            && marked("DoDragDrop returned").is_some()
            && (marked("StartOperation").is_none() || marked("EndOperation").is_some())
    });
    for (question, to) in [
        ("B3 release -> DoDragDrop returned", "DoDragDrop returned"),
        (
            "B3 release -> StartOperation (in the background)",
            "StartOperation",
        ),
        ("B3 release -> content asked for", "content asked for"),
        ("B3 release -> first byte asked for", "first byte asked for"),
        ("B3 release -> everything read", "everything read"),
        ("B3 release -> EndOperation", "EndOperation"),
    ] {
        answer(question, between("end injected", to));
    }
    let seen: Vec<_> = files
        .iter()
        .map(|(name, (time, size))| format!("{name:?} after {time:.0} ms with {size} bytes"))
        .collect();
    answer("B3 the files appeared", seen.join("; "));
    answer(
        "B3 slowest answer of the target window meanwhile (2000: none)",
        format!("{slowest:.0} ms"),
    );
    if !result? {
        return Err("the content was not (completely) asked for".into());
    }
    log("look at the files, they are removed in 3 s");
    pause(3.)
}

fn back_to_edge(from: POINT) -> Outcome {
    let display = display_of(from);
    let right = POINT {
        x: display.right - 1,
        y: from.y,
    };
    let edge = match input::at_edge(right) {
        Some(_) => right,
        None => POINT {
            x: display.left,
            y: from.y,
        },
    };
    input::glide(edge, Duration::from_millis(400))?;
    ui::show(Role::Acceptor, edge)?;
    mark("window shown at the edge");
    wiggle(edge, "DragEnter")?;
    answer(
        "B5 window shown at the edge -> DragEnter",
        between("window shown at the edge", "DragEnter"),
    );
    mark("end injected");
    if marked("DragEnter").is_none() {
        input::escape()?;
        wait(1., || marked("DoDragDrop returned").is_some())?;
        return Err("the drag did not enter the window at the edge, cancelled with Escape".into());
    }
    input::release(edge)?;
    wait(3., || marked("DoDragDrop returned").is_some())?;
    Ok(())
}

// --- hover ---

fn hover(args: &Hover) -> Outcome {
    println!(
        "YOU: a card appears at the pointer. Drag it YOURSELF over other programs (Chrome, \
         Discord, an editor), a few seconds each, then press Escape. Dropping is possible, too: \
         the program then gets the made-up files."
    );
    if args.with_file {
        let path = safety::temp_folder()
            .map_err(|e| e.to_string())?
            .join("Perry probe small file.txt");
        fs::write(&path, "made up by Perry's drag probe\r\n").map_err(|e| e.to_string())?;
        let _ = data::REAL_FILE.set(path);
    }
    countdown()?;
    ui::show(Role::Source, input::pointer())?;
    log("drag the card now");
    if !wait(12., || marked("DoDragDrop called").is_some())? {
        return Err("the card was not dragged".into());
    }
    let mut programs: Vec<String> = Vec::new();
    let result = wait(30., || {
        let program = desktop::program(desktop::window_at(input::pointer()));
        if programs.last() != Some(&program) {
            log(format!("over {program}"));
            programs.push(program);
        }
        thread::sleep(Duration::from_millis(30));
        marked("DoDragDrop returned").is_some()
    });
    answer("B6 the way of the pointer", programs.join(" > "));
    if result.is_ok() && lock(&ui::RETURNED).contains("copy") {
        // a drop: wait for the content, if the program wants it
        let _ = wait(20., data::all_read);
    }
    answer("B DoDragDrop said", lock(&ui::RETURNED).clone());
    answer("B6 asked for", data::all_asked());
    result.map(|_| ())
}

// --- nothing but words ---

fn dry_run(mode: &Mode) {
    println!("Dry run: no window, no injected input. {mode:?}");
    println!("{}", windows_version());
    println!(
        "Started as administrator: {}",
        match desktop::elevated() {
            true => "YES, start it from a normal terminal instead",
            false => "no, good",
        }
    );
    println!("Mouse buttons swapped: {}", input::buttons_swapped());
    println!("In front: {}", desktop::front_text());
    println!("Left button: {}", input::left_button_text());
    let steps: &[&str] = match mode {
        Mode::TakeOver(_) => &[
            "count down 3 s, then watch the left button and the pointer",
            "held at the left or right edge: show a window of 160 x 160 under the pointer",
            "only if a drag entered it: inject the release (or Escape), beep",
            "watch your movement and your release through a mouse hook for up to 10 s",
        ],
        Mode::Continue(_) => &[
            "count down 3 s, create a temporary folder and open it in Explorer (or use the desktop)",
            "show a card 400 pixels beside the target, press in it, move to the target in 0.9 s",
            "end the drag as chosen; only if the target or an own window is under the pointer",
            "deliver the made-up files with 2 MB/s, then remove them",
        ],
        Mode::Hover(_) => &[
            "count down 3 s, show a card at the pointer that you drag yourself",
            "list the program under the pointer and what is asked for; nothing is injected",
        ],
    };
    for (index, step) in steps.iter().enumerate() {
        println!("{}. {step}", index + 1);
    }
    if !matches!(mode, Mode::TakeOver(_)) {
        println!("Made-up files: {:?}", data::entries());
    }
}
