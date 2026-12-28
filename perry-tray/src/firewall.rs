//! Whether the firewall of Windows lets other devices connect to Perry's helpers. It asks the
//! user as soon as a program without a rule listens, so without one they only connect to
//! others. Only decisions live here; the Windows calls are in `windows/firewall.rs`.

/// `scripts/windows/setup.ps1` makes and removes the same rule
pub const RULE: &str = "Perry-App-UDP-In";

/// where all rules are, which everyone may read
pub const KEY: &str =
    r"SYSTEM\CurrentControlSet\Services\SharedAccess\Parameters\FirewallPolicy\FirewallRules";

/// `rules`: the values below [`KEY`]
pub fn lets_others_in<'a>(rules: impl IntoIterator<Item = &'a str>, program: &str) -> bool {
    let mut is_allowed = false;
    for rule in rules.into_iter().filter_map(|rule| Rule::of(rule, program)) {
        match rule {
            // it counts more than any that allows it
            Rule::Blocks => return false,
            Rule::Allows => is_allowed = true,
            Rule::Else => (),
        }
    }
    is_allowed
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Rule {
    /// UDP on every port, in every kind of network
    Allows,
    Blocks,
    /// only some of it
    Else,
}

impl Rule {
    /// such as `v2.33|Action=Allow|Active=TRUE|Dir=In|Protocol=17|App=C:\perry.exe|Name=Perry|`.
    /// `None`: it is for something else, or is turned off
    fn of(rule: &str, program: &str) -> Option<Self> {
        let all = |name: &'static str| {
            let fields = rule.split('|').filter_map(|field| field.split_once('='));
            fields.filter(move |(n, _)| *n == name).map(|(_, v)| v)
        };
        let is = |name, value: &str| all(name).any(|v| v.eq_ignore_ascii_case(value));
        let has = |name| all(name).next().is_some();
        let is_same = |app: &str| app.to_lowercase() == program.to_lowercase();
        let is_udp = is("Protocol", "17") || !has("Protocol");
        if !(is("Active", "TRUE") && is("Dir", "In") && is_udp && all("App").any(is_same)) {
            return None;
        }
        if is("Action", "Block") {
            return Some(Self::Blocks);
        }
        let is_for_some = [
            "LPort",
            "LPort2_10",
            "RPort",
            "RPort2_10",
            "LA4",
            "LA6",
            "Profile",
        ]
        .into_iter()
        .chain([
            "Svc", "IF", "IFType", "LUAuth", "RUAuth", "RMauth", "Security",
        ])
        .any(has);
        Some(match is("Action", "Allow") && !is_for_some {
            true => Self::Allows,
            false => Self::Else,
        })
    }
}

/// Makes the rule, for PowerShell with the rights of an administrator. Only devices in the same
/// network can connect then, and they still have to be paired.
///
/// `program`: as a literal of PowerShell
pub fn allow(program: &str) -> String {
    format!(
        "Remove-NetFirewallRule -Name '{RULE}' -ErrorAction SilentlyContinue; \
         New-NetFirewallRule -Name '{RULE}' -DisplayName 'Perry (sound, files and camera)' \
         -Description 'Lets paired computers in the same network connect.' -Direction Inbound \
         -Protocol UDP -RemoteAddress LocalSubnet -Profile Any -Action Allow \
         -Program {program} | Out-Null"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const PERRY: &str = r"C:\Users\me\AppData\Local\Programs\Perry\perry.exe";

    /// as Windows writes them
    fn rule(fields: &str) -> String {
        format!("v2.33|{fields}|App={PERRY}|Name=Perry|Desc=It says Action=Block.|")
    }

    #[test]
    fn the_rule_of_the_setup_is_enough() {
        let ours =
            rule("Action=Allow|Active=TRUE|Dir=In|Protocol=17|RA4=LocalSubnet|RA6=LocalSubnet");
        assert!(lets_others_in([ours.as_str()], PERRY));
        assert!(lets_others_in([ours.as_str()], &PERRY.to_uppercase()));
        assert!(!lets_others_in([ours.as_str()], r"C:\build\perry.exe"));
        assert!(!lets_others_in([], PERRY));
        let any = rule("Action=Allow|Active=TRUE|Dir=In");
        assert!(lets_others_in([any.as_str()], PERRY));
    }

    #[test]
    fn a_rule_for_something_else_is_not() {
        for fields in [
            "Action=Allow|Active=FALSE|Dir=In|Protocol=17",
            "Action=Allow|Active=TRUE|Dir=Out|Protocol=17",
            "Action=Allow|Active=TRUE|Dir=In|Protocol=6",
            "Action=Allow|Active=TRUE|Dir=In|Protocol=17|LPort=4242",
            "Action=Allow|Active=TRUE|Dir=In|Protocol=17|Profile=Private",
            "Active=TRUE|Dir=In|Protocol=17",
        ] {
            assert!(!lets_others_in([rule(fields).as_str()], PERRY), "{fields}");
        }
        for rule in ["", "|", "=|=", "v2.33", "App=|Active=TRUE"] {
            assert!(!lets_others_in([rule], PERRY));
            assert!(!lets_others_in([rule], ""));
        }
    }

    /// Windows makes such a one if the user closes its question.
    #[test]
    fn a_rule_that_blocks_counts_more() {
        let allows = rule("Action=Allow|Active=TRUE|Dir=In|Protocol=17");
        let blocks = rule("Action=Block|Active=TRUE|Dir=In|Protocol=17|Profile=Public");
        let old = rule("Action=Block|Active=FALSE|Dir=In|Protocol=17");
        assert!(!lets_others_in([allows.as_str(), &blocks], PERRY));
        assert!(!lets_others_in([blocks.as_str(), &allows], PERRY));
        assert!(lets_others_in([old.as_str(), &allows], PERRY));
    }
}
