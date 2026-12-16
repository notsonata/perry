//! The command line and the three modes.

use std::{sync::atomic::Ordering, thread, time::Duration};

use clap::{Args, Parser, Subcommand, ValueEnum};
use objc2::MainThreadMarker;
use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy, NSWorkspace};
use objc2_core_foundation::{CGPoint, CGRect};
use objc2_foundation::{NSProcessInfo, NSString, NSURL};

use crate::{
    content::{self, Files, OPTIONS, Options},
    desktop, events,
    report::{answer, between, lock, log, mark, marked, now, print_results},
    safety::{self, pause, wait},
    ui::{self, Role, on_main},
};

type Outcome = Result<(), String>;

/// Dev-only probe for dragging files across the screen edge. Quit Perry first.
///
/// Every run ends after 30 s at the latest; Ctrl+C ends it at once.
#[derive(Parser, Debug)]
#[command(version)]
struct Cli {
    #[command(subcommand)]
    mode: Mode,
    /// Only say what would be done: no window, no injected event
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
    fn reached(self, at: CGPoint) -> Option<&'static str> {
        match self {
            Self::Sides => events::at_edge(at),
            Self::Top => events::is_outside(at.x, at.y - 2.).then_some("top"),
            Self::Bottom => events::is_outside(at.x, at.y + 2.).then_some("bottom"),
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
    /// drop them in an event tap, as Perry does while it controls the other machine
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
    /// Do not publish an NSProgress for the files
    #[arg(long)]
    no_progress: bool,
    /// Give each file its full size at once, instead of letting it grow
    #[arg(long)]
    preallocate: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, ValueEnum)]
enum Target {
    /// a Finder window on a temporary folder, opened by the probe
    Folder,
    /// the place on the desktop you point at during the countdown
    Desktop,
}

#[derive(Clone, Copy, Debug, PartialEq, ValueEnum)]
enum ContinueEnd {
    Drop,
    /// an injected Escape over the target
    Escape,
    /// a release over a window of the probe that accepts nothing
    Nowhere,
    /// back to the edge, and a release over the probe's accepting window
    Edge,
}

#[derive(Args, Clone, Debug)]
struct Hover {
    #[arg(long, value_enum, default_value = "several")]
    files: Files,
    /// Also offer the path of a small existing file, as Finder does
    #[arg(long)]
    with_file: bool,
}

const TAKE_OVER_EYE: &[&str] = &[
    "Did the files fly back to where they came from (yes/no, how long)",
    "Did macOS ask for a permission",
    "Did anything open, move or get selected that should not",
    "Afterwards: do clicking and dragging in the source program work normally",
];
const CONTINUE_EYE: &[&str] = &[
    "Was the card with icon, name and \"+2 more\" at the pointer at once, and all the way",
    "Did it change over the target",
    "What did you see while the content came (placeholder, progress, size, greyed out)",
    "Could you use Finder meanwhile",
    "On cancel: did the card fly back, how long",
    "Did macOS ask for a permission",
];
const HOVER_EYE: &[&str] = &["Which programs showed that they would take the files"];

pub fn run() {
    let cli = Cli::parse();
    let (files, progress, preallocate) = match &cli.mode {
        Mode::TakeOver(_) => (Files::One, false, false),
        Mode::Continue(c) => (c.files, !c.no_progress, c.preallocate),
        Mode::Hover(h) => (h.files, true, false),
    };
    let _ = OPTIONS.set(Options {
        files,
        progress,
        preallocate,
    });
    if cli.dry_run {
        return dry_run(&cli.mode);
    }
    let injects = !matches!(cli.mode, Mode::Hover(_));
    if injects && !events::permitted() {
        eprintln!(
            "Accessibility is MISSING for the program this was started from.\n\
             System Settings > Privacy & Security > Accessibility: turn it on for your terminal, \
             then quit and reopen the terminal. Nothing was done."
        );
        std::process::exit(1);
    }
    safety::install();
    let mtm = MainThreadMarker::new().expect("main thread");
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    thread::spawn(move || {
        let (outcome, by_eye) = match &cli.mode {
            Mode::TakeOver(args) => (take_over(args), TAKE_OVER_EYE),
            Mode::Continue(args) => (go_on(args), CONTINUE_EYE),
            Mode::Hover(args) => (hover(args), HOVER_EYE),
        };
        events::release_if_held();
        ui::hide_all();
        answer("Left button at the very end", events::left_button_text());
        answer(
            "Run",
            match &outcome {
                Ok(()) => "complete".into(),
                Err(e) => format!("NOT COMPLETE: {e}"),
            },
        );
        let system = NSProcessInfo::processInfo().operatingSystemVersionString();
        print_results(&format!("macOS {system}, {:?}", cli.mode), by_eye);
        safety::finish(i32::from(outcome.is_err()));
    });
    app.run();
}

fn countdown() -> Outcome {
    for seconds in (1..=3).rev() {
        println!("  {seconds} ...");
        pause(1.)?;
    }
    Ok(())
}

// --- A ---

fn take_over(args: &TakeOver) -> Outcome {
    ui::VISIBLE.store(args.visible, Ordering::SeqCst);
    events::start_tap(args.real == Real::Swallow)?;
    println!(
        "YOU: after the countdown drag files (do not open them) to the {} edge of the screen and \
         KEEP HOLDING. After the beep move on for 2 s, then let go.",
        args.edge.text()
    );
    countdown()?;
    log("drag now");
    answer(
        "Access to the drag pasteboard (0 default, 1 ask, 2 allow, 3 deny)",
        desktop::drag_access().to_string(),
    );

    let (edge, at) = wait_for_edge(args.edge)?;
    ui::show(Role::Acceptor, at);
    mark("window shown");
    // The window is there, but does the drag notice it without a movement?
    let still = wait(0.15, || marked("draggingEntered").is_some())?;
    if !still {
        let end = now() + 2000.;
        let mut side = 2.;
        while marked("draggingEntered").is_none() && now() < end {
            side = -side;
            events::drag_to(CGPoint::new(at.x + side, at.y));
            pause(0.01)?;
        }
    }
    answer("A2 edge", edge);
    answer(
        "A2 window shown -> draggingEntered",
        between("window shown", "draggingEntered"),
    );
    answer(
        "A2 it needed an injected movement",
        if still { "no" } else { "yes" },
    );
    // Never release over something else: that would move or copy the user's files.
    if marked("draggingEntered").is_none()
        || marked("draggingExited").is_some()
        || !events::left_button().0
    {
        ui::hide_all();
        return Err(
            "you let go, or the drag is not over the probe's window, so nothing was injected"
                .into(),
        );
    }

    events::drag_ends_now();
    mark("end injected");
    let finished = match args.end {
        TakeOverEnd::Release => {
            events::release(at);
            "performDragOperation"
        }
        TakeOverEnd::Escape => {
            events::escape();
            "draggingExited"
        }
    };
    wait(2., || {
        marked(finished).is_some() && marked("draggingEnded").is_some()
    })?;
    ui::hide_all();
    ui::beep();
    for step in ["performDragOperation", "draggingExited", "draggingEnded"] {
        answer(
            format!("A2 injected {:?} -> {step}", args.end),
            between("end injected", step),
        );
    }
    answer(
        "A3 left button after that, yours still down",
        events::left_button_text(),
    );
    log("beep: move on for 2 s, then let go");
    if !wait(10., || marked("real release").is_some())? {
        answer("A3 your release", "not seen within 10 s");
    }
    pause(0.1)?;
    answer(
        "A3 left button after your release",
        events::left_button_text(),
    );
    pause(1.)?;
    let what = match args.real {
        Real::LetThrough => "let through",
        Real::Swallow => "swallowed",
    };
    answer(
        format!("A3 real events up to your release ({what})"),
        events::seen(false),
    );
    answer("A3 real events in the second after it", events::seen(true));
    Ok(())
}

/// Wait until files are dragged and the pointer is at an edge.
fn wait_for_edge(edges: Edges) -> Result<(&'static str, CGPoint), String> {
    let mut before = desktop::drag_count();
    let mut changed = None;
    let mut dragged = None;
    let mut pressed = None;
    let mut edge = None;
    wait(60., || {
        if !events::left_button().0 {
            // nothing is dragged (any more), the next press starts again
            before = desktop::drag_count();
            (changed, dragged, pressed) = (None, None, None);
            return false;
        }
        let pressed = *pressed.get_or_insert_with(now);
        if dragged.is_none() && desktop::drag_count() != before {
            let begin = now();
            let changed = *changed.get_or_insert(begin);
            let found = desktop::dragged();
            // the count changes before the items are there
            if !found.items.is_empty() {
                let times = (changed - pressed, begin - changed, now() - begin);
                for item in &found.items {
                    log(format!("being dragged: {item}"));
                }
                dragged = Some((found, times));
            }
        }
        let at = events::pointer();
        edge = edges.reached(at).map(|edge| (edge, at));
        edge.is_some()
            && dragged
                .as_ref()
                .is_some_and(|(found, _)| found.files + found.promises > 0)
    })?;
    mark("at the edge");
    let (found, (noticed, filled, read)) = dragged.ok_or("nothing dragged")?;
    answer(
        "A1 press -> noticed from outside (you had to move first)",
        format!("{noticed:.0} ms, the items came {filled:.1} ms later"),
    );
    answer(
        "A1 reading the drag pasteboard took (long: macOS asked?)",
        format!("{read:.1} ms"),
    );
    answer(
        "A1/A4 dragged",
        format!(
            "{} files, {} promises: {}",
            found.files,
            found.promises,
            found.items.join("; ")
        ),
    );
    answer("A1/A4 types", found.types.join(", "));
    edge.ok_or("no edge".into())
}

// --- B ---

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
    let folder = safety::temp_folder().map_err(|e| e.to_string())?.to_owned();
    let title = folder
        .file_name()
        .expect("has a name")
        .to_string_lossy()
        .into_owned();
    let (start, target) = match args.target {
        Target::Desktop => {
            let target = events::pointer();
            let on_desktop = ui::window_at(target).is_none_or(|window| window.layer < 0);
            if !on_desktop {
                return Err("the pointer is not over the desktop, nothing was done".into());
            }
            (beside(target), target)
        }
        Target::Folder => {
            let url = NSURL::fileURLWithPath(&NSString::from_str(&folder.to_string_lossy()));
            if !NSWorkspace::sharedWorkspace().openURL(&url) {
                return Err("Finder did not open the temporary folder".into());
            }
            let mut window = None;
            wait(5., || {
                window = desktop::finder_window(&title);
                window.is_some()
            })?;
            let window = window.ok_or("no Finder window with the temporary folder was found")?;
            pause(0.5)?; // its opening animation
            let target = CGPoint::new(
                window.origin.x + window.size.width * 0.65,
                window.origin.y + window.size.height * 0.7,
            );
            (beside(target), target)
        }
    };

    events::glide(start, Duration::from_millis(200))?;
    answer("B1 in front before the press", desktop::front_program());
    let card = ui::show(Role::Source, start);
    mark("window shown");
    if !wait(1., || is_ours(start, card))? {
        return Err("the probe's window did not come to the top, so nothing was pressed".into());
    }
    mark("window is the one under the pointer");
    mark("press injected");
    events::press(start);
    if !wait(1.5, || marked("session started").is_some())? {
        answer("B1 the native drag started", "NO");
        return Err("the press did not start a drag".into());
    }
    events::glide(target, Duration::from_millis(900))?;
    for (question, from, to) in [
        (
            "B1 window shown -> under the pointer for the system",
            "window shown",
            "window is the one under the pointer",
        ),
        (
            "B1 press -> mouseDown",
            "press injected",
            "press arrived in the window",
        ),
        (
            "B1 press -> session started",
            "press injected",
            "session started",
        ),
        (
            "B1 press -> session follows the pointer",
            "press injected",
            "session follows the pointer",
        ),
    ] {
        answer(question, between(from, to));
    }
    answer(
        "B1 in front during the drag",
        format!(
            "{}; the probe is active: {}",
            desktop::front_program(),
            on_main(|mtm| NSApplication::sharedApplication(mtm).isActive())
        ),
    );
    pause(0.3)?;
    answer("B6 asked for before the end", ui::all_asked());

    match args.end {
        ContinueEnd::Drop => drop_and_watch(args, target, &title)?,
        ContinueEnd::Escape => {
            mark("end injected");
            events::escape();
            wait(3., || marked("session ended").is_some())?;
            events::release(target);
        }
        ContinueEnd::Nowhere => {
            let deaf = ui::show(Role::Deaf, target);
            if !wait(1., || is_ours(target, deaf))? {
                events::escape();
                return Err("the window that accepts nothing did not come to the top".into());
            }
            events::glide(
                CGPoint::new(target.x + 20., target.y),
                Duration::from_millis(100),
            )?;
            mark("end injected");
            events::release(CGPoint::new(target.x + 20., target.y));
            wait(4., || marked("session ended").is_some())?;
        }
        ContinueEnd::Edge => back_to_edge(target)?,
    }
    if args.end != ContinueEnd::Drop {
        pause(1.)?;
        answer(
            format!("B5 injected end ({:?}) -> session ended", args.end),
            between("end injected", "session ended"),
        );
        answer(
            "B5 the content was asked for",
            match marked("content asked for") {
                Some(_) => "YES",
                None => "no",
            },
        );
    }
    answer("B the target said", lock(&ui::OPERATION).clone());
    answer("B6 asked for in all", ui::all_asked());
    Ok(())
}

fn is_ours(at: CGPoint, number: i64) -> bool {
    ui::window_at(at).is_some_and(|window| window.number == number)
}

/// A place on the same display, away from the target.
fn beside(target: CGPoint) -> CGPoint {
    let display = display_of(target);
    let middle = display.origin.x + display.size.width / 2.;
    let way = if target.x < middle { 350. } else { -350. };
    CGPoint::new(target.x + way, target.y)
}

fn display_of(at: CGPoint) -> CGRect {
    let displays = events::displays();
    let found = displays.iter().find(|d| events::contains(d, at));
    *found.unwrap_or(&displays[0])
}

fn drop_and_watch(args: &Continue, target: CGPoint, title: &str) -> Outcome {
    let expected = match args.target {
        Target::Folder => ui::window_at(target)
            .is_some_and(|w| Some(w.pid) == desktop::finder_pid().map(i64::from) && w.layer == 0),
        Target::Desktop => ui::window_at(target).is_none_or(|w| w.layer < 0),
    };
    if !expected {
        events::escape();
        pause(0.5)?;
        return Err("something else came over the target, cancelled with Escape".into());
    }
    mark("end injected");
    events::release(target);
    wait(5., || marked("session ended").is_some())?;
    // While the content comes: does Finder answer?
    let (mut slowest, mut questions) = (0f64, 0);
    let result = wait(25., || {
        let begin = now();
        desktop::finder_window(title);
        slowest = slowest.max(now() - begin);
        questions += 1;
        thread::sleep(Duration::from_millis(100));
        content::all_written()
    });
    for (question, to) in [
        ("B3 release -> session ended", "session ended"),
        ("B3 release -> content asked for", "content asked for"),
        (
            "B3 release -> first file exists",
            "first file created by the probe",
        ),
        ("B3 release -> everything written", "everything written"),
    ] {
        answer(question, between("end injected", to));
    }
    answer(
        "B3 slowest answer of Finder meanwhile",
        format!("{slowest:.0} ms of {questions} questions"),
    );
    if !result? {
        return Err("the content was not (completely) asked for".into());
    }
    log("look at the files, they are removed in 3 s");
    pause(3.)
}

fn back_to_edge(from: CGPoint) -> Outcome {
    let display = display_of(from);
    let right = display.origin.x + display.size.width - 1.;
    let x = match events::at_edge(CGPoint::new(right, from.y)) {
        Some(_) => right,
        None => display.origin.x,
    };
    let edge = CGPoint::new(x, from.y);
    events::glide(edge, Duration::from_millis(400))?;
    mark("window shown at the edge");
    ui::show(Role::Acceptor, edge);
    let end = now() + 2000.;
    let mut side = 2.;
    while marked("draggingEntered").is_none() && now() < end {
        side = -side;
        events::drag_to(CGPoint::new(edge.x + side, edge.y));
        pause(0.01)?;
    }
    answer(
        "B5 window shown at the edge -> draggingEntered",
        between("window shown at the edge", "draggingEntered"),
    );
    mark("end injected");
    if marked("draggingEntered").is_none() {
        events::escape();
        return Err("the drag did not enter the window at the edge, cancelled with Escape".into());
    }
    events::release(edge);
    wait(3., || marked("session ended").is_some())?;
    Ok(())
}

// --- hover ---

fn hover(args: &Hover) -> Outcome {
    println!(
        "YOU: a card appears at the pointer. Drag it YOURSELF over ONE program for a few seconds \
         (Chrome, Discord, an editor), then press Escape. Dropping is possible, too: the program \
         then gets the made-up files."
    );
    if args.with_file {
        let path = safety::temp_folder()
            .map_err(|e| e.to_string())?
            .join("Perry probe small file.txt");
        std::fs::write(&path, "made up by Perry's drag probe\n").map_err(|e| e.to_string())?;
        let _ = ui::REAL_FILE.set(path);
    }
    countdown()?;
    ui::show(Role::Source, events::pointer());
    log("drag the card now");
    if !wait(12., || marked("session started").is_some())? {
        return Err("the card was not dragged".into());
    }
    let mut programs: Vec<String> = Vec::new();
    let result = wait(30., || {
        if let Some(window) = ui::window_at(events::pointer()) {
            if programs.last() != Some(&window.owner) {
                log(format!("over {}", window.owner));
                programs.push(window.owner);
            }
        }
        thread::sleep(Duration::from_millis(30));
        marked("session ended").is_some()
    });
    answer("B6 the way of the pointer", programs.join(" > "));
    if result.is_ok() && !lock(&ui::OPERATION).starts_with("none") {
        // a drop: wait for the content
        let _ = wait(20., content::all_written);
    }
    answer("B the target said", lock(&ui::OPERATION).clone());
    answer("B6 asked for", ui::all_asked());
    result.map(|_| ())
}

// --- nothing but words ---

fn dry_run(mode: &Mode) {
    let yes = |ok| if ok { "granted" } else { "MISSING" };
    println!("Dry run: no window, no injected event. {mode:?}");
    println!("Accessibility: {}", yes(events::permitted()));
    println!("Displays: {:?}", events::displays());
    println!("Left button: {}", events::left_button_text());
    println!("Windows on the screen: {}", desktop::windows().len());
    let steps: &[&str] = match mode {
        Mode::TakeOver(_) => &[
            "count down 3 s, then watch the left button, the drag pasteboard and the pointer",
            "with files at the left or right edge: show a window of 160 x 160 under the pointer",
            "only if the drag entered it: inject the release (or Escape), beep",
            "watch your movement and your release through an event tap for up to 10 s",
        ],
        Mode::Continue(_) => &[
            "count down 3 s, create a temporary folder and open it in Finder (or use the desktop)",
            "show a card 350 points beside the target, press in it, move to the target in 0.9 s",
            "end the drag as chosen; only if the target or an own window is under the pointer",
            "write the made-up files with 2 MB/s where Finder wants them, then remove them",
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
        println!("Made-up files: {:?}", content::names());
        for line in ui::self_check() {
            println!("  self check: {line}");
        }
    }
}
