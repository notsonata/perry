//! "Launch at login". Each platform provides `state`, `set`, `needs_approval`
//! and `open_approval_settings` in its `imp` module.

use std::{io, thread, time::Duration};

use perry_tray::state::LoginItem;

pub use imp::{open_approval_settings, set};

/// how often the state is read again; it can be changed outside of Perry
const POLL: Duration = Duration::from_secs(10);

/// Report the state on a thread of its own until `report` returns `false`. Every
/// round is reported, as the menu may have changed the state in between.
pub fn watch(report: impl Fn(Option<LoginItem>) -> bool + Send + 'static) -> io::Result<()> {
    thread::Builder::new()
        .name("login-item".into())
        .spawn(move || {
            loop {
                thread::sleep(POLL);
                // a plain thread has no autorelease pool of its own
                #[cfg(target_os = "macos")]
                let now = objc2::rc::autoreleasepool(|_| item());
                #[cfg(not(target_os = "macos"))]
                let now = item();
                if !report(now) {
                    return;
                }
            }
        })?;
    Ok(())
}

/// what the menu shows; `None` hides the item
pub fn item() -> Option<LoginItem> {
    let enabled = imp::state()?;
    Some(LoginItem {
        enabled,
        needs_approval: imp::needs_approval(),
    })
}

/// the app itself as a login item, through `SMAppService.mainApp`
#[cfg(target_os = "macos")]
mod imp {
    use objc2::{rc::Retained, runtime::AnyClass};
    use objc2_service_management::{SMAppService, SMAppServiceStatus};
    use perry_tray::paths;

    const APPROVAL_NEEDED: &str = "allow Perry in System Settings → Login Items";

    /// `None` outside an app bundle (a development build) and before macOS 13
    fn service() -> Option<Retained<SMAppService>> {
        let exe = std::env::current_exe().ok()?;
        paths::app_bundle(&exe)?;
        AnyClass::get(c"SMAppService")?;
        // SAFETY: a class method without preconditions
        Some(unsafe { SMAppService::mainAppService() })
    }

    fn status() -> Option<SMAppServiceStatus> {
        // SAFETY: a plain property read
        service().map(|service| unsafe { service.status() })
    }

    /// whether Perry will start at the next login
    pub fn state() -> Option<bool> {
        status().map(|status| status == SMAppServiceStatus::Enabled)
    }

    pub fn needs_approval() -> bool {
        status() == Some(SMAppServiceStatus::RequiresApproval)
    }

    pub fn set(enabled: bool) -> Result<(), String> {
        let Some(service) = service() else {
            return Err("only available when Perry runs from its app bundle".to_owned());
        };
        // SAFETY: both only act on the app's own registration
        let result = unsafe {
            if enabled {
                service.registerAndReturnError()
            } else {
                service.unregisterAndReturnError()
            }
        };
        let result = result.map_err(|e| e.localizedDescription().to_string());
        // SAFETY: a plain property read
        outcome(enabled, result, unsafe { service.status() })
    }

    /// What counts is the status afterwards: registering what is registered is
    /// an error, and a successful registration may still await approval.
    fn outcome(
        enabled: bool,
        result: Result<(), String>,
        status: SMAppServiceStatus,
    ) -> Result<(), String> {
        if enabled {
            match status {
                SMAppServiceStatus::Enabled => Ok(()),
                SMAppServiceStatus::RequiresApproval => Err(APPROVAL_NEEDED.to_owned()),
                _ => result,
            }
        } else {
            match status {
                SMAppServiceStatus::NotRegistered | SMAppServiceStatus::NotFound => Ok(()),
                _ => result,
            }
        }
    }

    pub fn open_approval_settings() {
        if service().is_some() {
            // SAFETY: a class method without preconditions
            unsafe { SMAppService::openSystemSettingsLoginItems() };
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn a_development_build_offers_nothing() {
            assert_eq!(state(), None);
            assert!(!needs_approval());
            assert!(set(true).is_err());
        }

        #[test]
        fn the_status_decides_the_outcome() {
            let failed = || Err("failed".to_owned());
            let enabled = SMAppServiceStatus::Enabled;
            let approval = SMAppServiceStatus::RequiresApproval;
            let off = SMAppServiceStatus::NotRegistered;

            assert_eq!(outcome(true, Ok(()), enabled), Ok(()));
            assert_eq!(outcome(true, failed(), enabled), Ok(()));
            assert_eq!(
                outcome(true, Ok(()), approval),
                Err(APPROVAL_NEEDED.to_owned())
            );
            assert_eq!(outcome(true, failed(), off), failed());

            assert_eq!(outcome(false, Ok(()), off), Ok(()));
            assert_eq!(outcome(false, failed(), off), Ok(()));
            assert_eq!(outcome(false, failed(), enabled), failed());
        }
    }
}

/// a value of the `Run` key
#[cfg(windows)]
mod imp {
    use crate::windows::run_key;

    pub fn state() -> Option<bool> {
        match run_key::is_set() {
            Ok(set) => Some(set),
            Err(e) => {
                log::debug!("cannot read the Run key: {e}");
                None
            }
        }
    }

    pub fn set(enabled: bool) -> Result<(), String> {
        let result = if enabled {
            run_key::set()
        } else {
            run_key::remove()
        };
        result.map_err(|e| e.to_string())
    }

    pub fn needs_approval() -> bool {
        false
    }

    pub fn open_approval_settings() {}
}
