//! Command line, permissions and the main run loop.

use std::{
    fs::OpenOptions,
    path::PathBuf,
    process::ExitCode,
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

use clap::Parser;
use core_foundation_sys::runloop::{
    CFRunLoopRunInMode, kCFRunLoopDefaultMode, kCFRunLoopRunFinished,
};
use serde_json::json;

use crate::{
    logger::Log,
    multitouch::Multitouch,
    tap::{Consume, Location, Mask, Placement, TapConfig, Taps},
};

const DEFAULT_CONSUME_SECONDS: u64 = 30;
/// longest wait for queued records to be written and printed on exit
const DRAIN_TIMEOUT: Duration = Duration::from_secs(2);
/// time allowed for an orderly shutdown before the process is killed
const SHUTDOWN_GRACE: Duration = Duration::from_secs(5);

/// Dev-only probe for macOS trackpad gestures (Spike S1/S2).
///
/// Logs CGEventTap events and raw MultitouchSupport frames. Keyboard events
/// include only metadata, without keycodes or text. Stop with Ctrl+C.
#[derive(Parser, Debug)]
#[command(version)]
struct Args {
    /// Where the event tap is inserted
    #[arg(long, value_enum, default_value = "session")]
    location: Location,

    /// Insert the tap before or after the existing taps at that location
    #[arg(long, value_enum, default_value = "head")]
    placement: Placement,

    /// Event types that are logged (lan-mouse: upstream capture's mask)
    #[arg(long, value_enum, default_value = "all")]
    mask: Mask,

    /// Add an active tap that DROPS these events (never keys, motion or clicks)
    #[arg(long, value_enum, conflicts_with = "mt_only")]
    consume: Option<Consume>,

    /// Exit after this many seconds [default: 30 with --consume, else none]
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..=86_400))]
    duration: Option<u64>,

    /// Only run the event tap
    #[arg(long, conflicts_with = "mt_only")]
    tap_only: bool,

    /// Only read raw multitouch frames
    #[arg(long)]
    mt_only: bool,

    /// Also write one JSON object per event/frame to this new file
    #[arg(long, value_name = "PATH")]
    jsonl: Option<PathBuf>,

    /// Do not log mouse moves and drags
    #[arg(long)]
    quiet_moves: bool,

    /// Do not print a line per event or frame (--jsonl still records them)
    #[arg(long)]
    quiet: bool,
}

#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    fn AXIsProcessTrusted() -> u8;
    fn CGPreflightListenEventAccess() -> bool;
}

static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(_signal: libc::c_int) {
    // a second signal ends the process at once, which also removes the tap
    if STOP.swap(true, Ordering::SeqCst) {
        // SAFETY: _exit is async-signal-safe.
        unsafe { libc::_exit(130) }
    }
}

fn install_signal_handlers(consuming: bool) {
    let handler = on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t;
    // SAFETY: the handler only touches an atomic and calls _exit.
    unsafe {
        for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP, libc::SIGQUIT] {
            libc::signal(signal, handler);
        }
        if consuming {
            // a suspended process holding an active tap stalls input
            libc::signal(libc::SIGTSTP, libc::SIG_IGN);
        }
    }
}

pub(crate) fn shutdown_requested(deadline: Option<Instant>) -> bool {
    STOP.load(Ordering::SeqCst) || deadline.is_some_and(|end| Instant::now() >= end)
}

struct Permissions {
    listen: bool,
    accessibility: bool,
}

fn check_permissions(log: &Log, wants_tap: bool) -> Permissions {
    // SAFETY: plain queries without arguments.
    let (listen, accessibility) =
        unsafe { (CGPreflightListenEventAccess(), AXIsProcessTrusted() != 0) };
    let status = |granted| if granted { "granted" } else { "MISSING" };
    log.record(
        format!(
            "permissions: Input Monitoring={} Accessibility={}",
            status(listen),
            status(accessibility)
        ),
        json!({
            "source": "meta",
            "input_monitoring": listen,
            "accessibility": accessibility,
        }),
    );
    if wants_tap {
        if !listen {
            log.line("Input Monitoring is missing. macOS may restrict event delivery to the tap.");
        }
        if !accessibility {
            log.line("Accessibility is missing. An active tap (--consume) needs it.");
        }
        if !listen || !accessibility {
            log.line(
                "Grant the required permission to the terminal app running this tool in \
                 System Settings > Privacy & Security, then quit and reopen the terminal.",
            );
        }
    }
    Permissions {
        listen,
        accessibility,
    }
}

/// Last resort if the orderly shutdown hangs (blocked terminal, framework call
/// that never returns): process exit always removes the tap.
fn spawn_watchdog(deadline: Option<Instant>) {
    thread::spawn(move || {
        while !shutdown_requested(deadline) {
            thread::sleep(Duration::from_millis(100));
        }
        STOP.store(true, Ordering::SeqCst);
        thread::sleep(SHUTDOWN_GRACE);
        // SAFETY: terminates the process without running destructors or blocking
        // on a terminal or file write. Core Graphics then releases the tap.
        unsafe { libc::_exit(1) }
    });
}

pub fn run() -> ExitCode {
    let args = Args::parse();
    let consuming = args.consume.is_some();

    let trace = match args
        .jsonl
        .as_ref()
        .map(|path| OpenOptions::new().write(true).create_new(true).open(path))
        .transpose()
    {
        Ok(trace) => trace,
        Err(e) => {
            eprintln!("cannot create the --jsonl file (it must not exist yet): {e}");
            return ExitCode::FAILURE;
        }
    };
    let (log, writer) = Log::spawn(trace, args.quiet);
    install_signal_handlers(consuming);
    let duration = args
        .duration
        .or(consuming.then_some(DEFAULT_CONSUME_SECONDS));
    let deadline = duration.map(|s| Instant::now() + Duration::from_secs(s));
    spawn_watchdog(deadline);

    log.record(
        format!("gesture-probe: {args:?}"),
        json!({
            "source": "meta",
            "location": format!("{:?}", args.location),
            "placement": format!("{:?}", args.placement),
            "mask": format!("{:?}", args.mask),
            "consume": args.consume.map(|c| format!("{c:?}")),
            "duration_s": duration,
            "tap": !args.mt_only,
            "multitouch": !args.tap_only,
        }),
    );

    let permissions = check_permissions(&log, !args.mt_only);
    // Finish private-framework startup before installing an active event tap.
    // Once the tap is installed, start servicing its run-loop source promptly.
    let multitouch = if args.tap_only || shutdown_requested(deadline) {
        None
    } else {
        match Multitouch::start(log.clone()) {
            Ok(multitouch) => {
                log.line("multitouch running, waiting for contact frames");
                Some(multitouch)
            }
            Err(e) => {
                log.record(
                    format!("multitouch NOT running: {e}"),
                    json!({"source": "meta", "multitouch": "start_failed", "error": e}),
                );
                None
            }
        }
    };

    let mut taps = None;
    if !args.mt_only && !shutdown_requested(deadline) {
        let config = TapConfig {
            location: args.location,
            placement: args.placement,
            mask: args.mask,
            consume: args.consume,
            quiet_moves: args.quiet_moves,
            deadline,
        };
        if matches!(args.mask, Mask::LanMouse)
            && matches!(
                args.consume,
                Some(Consume::Gestures | Consume::GesturesAndScroll)
            )
        {
            log.line(
                "--mask lan-mouse excludes all gesture types from telemetry: dropped gestures \
                 only show up as tap_drop records. Use --mask all for a gesture consume test.",
            );
        }
        match Taps::new(config, log.clone()) {
            Ok(t) => {
                let message = match args.consume {
                    Some(c) => format!(
                        "event taps installed, ACTIVE, consume filter {c:?}. Order: listen-only \
                         (--mask, telemetry) upstream of active (only the consumed types). \
                         DROPPED on a tap line is the filter's verdict; \"active tap DROPPED\" \
                         lines and the exit totals are what was dropped."
                    ),
                    None => "event tap installed, listen-only".into(),
                };
                log.record(
                    message,
                    json!({"source": "meta", "tap": "installed", "active": consuming}),
                );
                taps = Some(t);
            }
            Err(e) => {
                log.record(
                    format!("event tap NOT installed: {e}"),
                    json!({"source": "meta", "tap": "creation_failed", "error": e}),
                );
                if !permissions.listen {
                    log.line("Input Monitoring preflight failed.");
                }
                if consuming && !permissions.accessibility {
                    log.line("Accessibility preflight failed for the active tap.");
                }
                // SAFETY: geteuid takes no arguments and has no failure mode.
                if matches!(args.location, Location::Hid) && unsafe { libc::geteuid() } != 0 {
                    log.line("Apple documents root access as required for a HID tap.");
                }
                if consuming {
                    log.line("THE CONSUME TEST IS NOT RUNNING: nothing is being dropped.");
                }
            }
        }
    }

    // A consume trial without its taps is a failed trial, even if multitouch
    // keeps running: report it in the exit status as well as the log.
    let consume_failed = args.consume.is_some() && taps.is_none();
    let running = taps.is_some() || multitouch.is_some();
    if running {
        match duration {
            Some(s) => log.line(format!(
                "duration limit {s}s from startup (Ctrl+C to stop earlier)"
            )),
            None => log.line("running until Ctrl+C"),
        }
        while !shutdown_requested(deadline) {
            // SAFETY: runs this thread's run loop for a short slice.
            let result = unsafe { CFRunLoopRunInMode(kCFRunLoopDefaultMode, 0.05, 0) };
            if result == kCFRunLoopRunFinished {
                // nothing scheduled on this run loop
                thread::sleep(Duration::from_millis(50));
            }
        }
    }
    STOP.store(true, Ordering::SeqCst);

    // remove the taps first, so nothing is dropped while the rest shuts down
    let report = taps.map(Taps::finish);
    if report.is_some() {
        log.line("event taps removed");
    }
    drop(multitouch);
    if let Some((text, object)) = report {
        log.record(text, object);
    }
    let lost = log.lost();
    log.record(
        format!(
            "log records not queued: {lost}{}",
            if lost > 0 {
                " (TRACE IS INCOMPLETE)"
            } else {
                ""
            }
        ),
        json!({"source": "log_totals", "records_not_queued": lost}),
    );

    let finished = writer.finish(&log, DRAIN_TIMEOUT);
    if finished.trace_ok.is_none() {
        warn_on_stderr("timed out closing the log: the JSONL trace may be incomplete");
    }
    if !finished.stdout_drained {
        warn_on_stderr("timed out waiting for stdout: some lines were not printed");
    }
    if running && !consume_failed && finished.trace_ok == Some(true) {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

/// stderr is often the same stalled terminal as stdout, so do not wait on it
/// for long.
fn warn_on_stderr(message: &'static str) {
    let (done, wait) = std::sync::mpsc::channel();
    thread::spawn(move || {
        eprintln!("{message}");
        let _ = done.send(());
    });
    let _ = wait.recv_timeout(Duration::from_millis(200));
}
