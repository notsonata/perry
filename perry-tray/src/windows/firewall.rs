//! Reading the rules of the firewall.

use perry_tray::firewall;

use super::{registry, uac};

/// Whether other devices can connect to this very program without a question of Windows.
pub fn lets_others_in() -> bool {
    let Ok(program) = std::env::current_exe() else {
        return false;
    };
    let rules = registry::texts(firewall::KEY);
    firewall::lets_others_in(rules.iter().map(String::as_str), &program.to_string_lossy())
}

/// Make the rule that is missing, which Windows asks an administrator about. Blocks: call it from
/// a thread of its own.
pub fn open() -> Result<(), String> {
    let perry = std::env::current_exe().map_err(|e| e.to_string())?;
    let perry = (perry.to_str()).ok_or("the path of Perry is not valid Unicode")?;
    let ran = uac::run_script(&firewall::open(perry));
    log::info!("letting other computers connect: {ran:?}");
    firewall::outcome(ran, lets_others_in())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_rules_can_be_read_without_rights() {
        let rules = registry::texts(firewall::KEY);
        assert!(rules.iter().any(|rule| rule.contains("|Active=TRUE|")));
        assert!(!lets_others_in(), "there is none for a test");
    }
}
