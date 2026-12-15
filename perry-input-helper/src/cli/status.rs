//! `status`: is the helper installed, running and reachable? Sends nothing to the agent.

use std::time::{Duration, Instant};

use perry_input_helper::win::{Result, current_session, is_code, open_pipe, owner_is_system};
use windows::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_PIPE_BUSY};
use windows::Win32::System::RemoteDesktop::WTSGetActiveConsoleSessionId;
use windows::Win32::System::Services::{
    SC_MANAGER_CONNECT, SERVICE_QUERY_STATUS, SERVICE_RUNNING, SERVICE_STOPPED,
};

use super::failure;
use super::scm::Manager;

const AGENT_TIMEOUT: Duration = Duration::from_secs(10);

/// Print the state; `true` if everything is fine.
pub fn print() -> bool {
    // no short circuit: always print both lines
    print_line("service", service()) & print_line("agent", agent())
}

fn print_line(what: &str, state: Result<(bool, String)>) -> bool {
    let (ok, text) = state.unwrap_or_else(|e| (false, e.to_string()));
    println!("{what}: {text}");
    ok
}

fn service() -> Result<(bool, String)> {
    let manager = Manager::open(SC_MANAGER_CONNECT)?;
    let Some(service) = manager.service(SERVICE_QUERY_STATUS)? else {
        return Ok((false, "not installed".into()));
    };
    Ok(match service.state()? {
        SERVICE_RUNNING => (true, "installed and running".into()),
        SERVICE_STOPPED => (false, "installed but stopped".into()),
        other => (false, format!("installed, changing state ({})", other.0)),
    })
}

fn agent() -> Result<(bool, String)> {
    Ok(match agent_state()? {
        Agent::Ready => (true, "pipe found, owned by SYSTEM".into()),
        Agent::InUse => (
            false,
            "the pipe exists but is in use, so its owner was not checked; quit Perry and run \
             this again"
                .into(),
        ),
        Agent::Closed => (
            false,
            "the pipe exists but is not open to this account; it is only for the user who is \
             signed in"
                .into(),
        ),
        Agent::Missing(why) => (false, why),
    })
}

enum Agent {
    Ready,
    /// probably by Perry, so the owner could not be checked
    InUse,
    /// this program runs as somebody else than the signed-in user
    Closed,
    Missing(String),
}

fn agent_state() -> Result<Agent> {
    let pipe = match open_pipe(current_session()?) {
        Ok(pipe) => pipe,
        Err(e) if is_code(&e, ERROR_PIPE_BUSY) => return Ok(Agent::InUse),
        Err(e) if is_code(&e, ERROR_ACCESS_DENIED) => return Ok(Agent::Closed),
        Err(e) => {
            return Ok(Agent::Missing(if is_code(&e, ERROR_FILE_NOT_FOUND) {
                "no pipe in this session (agents run in the console session only)".into()
            } else {
                format!("opening the pipe failed: {e}")
            }));
        }
    };
    Ok(match owner_is_system(*pipe)? {
        true => Agent::Ready,
        false => Agent::Missing(
            "pipe found, but NOT owned by SYSTEM: another program may be posing as the helper"
                .into(),
        ),
    })
}

/// After an installation: wait until the agent answers. The service alone proves nothing, it
/// runs without an agent too. Returns the reason if the agent cannot be checked from here.
pub fn wait_for_agent() -> Result<Option<&'static str>> {
    // SAFETY: plain query without arguments.
    if unsafe { WTSGetActiveConsoleSessionId() } != current_session()? {
        return Ok(Some(
            "it works only for whoever is signed in at the PC itself",
        ));
    }
    let deadline = Instant::now() + AGENT_TIMEOUT;
    loop {
        match agent_state()? {
            Agent::Ready => return Ok(None),
            Agent::InUse => return Ok(Some("another program is using it, probably Perry")),
            Agent::Closed => return Ok(Some("it is not open to this administrator account")),
            Agent::Missing(why) if Instant::now() >= deadline => {
                return failure(format!(
                    "the service runs, but its agent does not answer: {why}. The Application \
                     event log may have the reason (source PerryInputHelper)"
                ));
            }
            Agent::Missing(_) => std::thread::sleep(Duration::from_millis(200)),
        }
    }
}
