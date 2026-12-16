//! What the user types as a device's address: a host name, IP addresses, or both.

use std::net::IpAddr;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Address {
    pub hostname: Option<String>,
    pub ips: Vec<IpAddr>,
}

impl Address {
    pub fn parse(text: &str) -> Result<Self, String> {
        let mut address = Self::default();
        let parts = text.split(|c: char| c == ',' || c.is_whitespace());
        for part in parts.filter(|p| !p.is_empty()) {
            if let Ok(ip) = part.parse() {
                if !address.ips.contains(&ip) {
                    address.ips.push(ip);
                }
            } else if !is_hostname(part) {
                return Err(format!("“{part}” is not a network name or an IP address."));
            } else if address.hostname.is_some() {
                return Err(
                    "Enter only one network name. Separate IP addresses with commas.".to_owned(),
                );
            } else {
                address.hostname = Some(part.to_owned());
            }
        }
        if address == Self::default() {
            return Err("Enter the other device’s network name or IP address.".to_owned());
        }
        Ok(address)
    }

    /// what a device is called before it is known which one it is
    pub fn name(&self) -> String {
        let ip = || self.ips.first().map(ToString::to_string);
        let name = self.hostname.clone().or_else(ip);
        name.unwrap_or_else(|| "Unnamed device".to_owned())
    }

    /// the text that [`Address::parse`] reads back
    pub fn text(&self) -> String {
        let ips = self.ips.iter().map(ToString::to_string);
        let parts: Vec<_> = self.hostname.iter().cloned().chain(ips).collect();
        parts.join(", ")
    }
}

fn is_hostname(text: &str) -> bool {
    let label = |l: &str| {
        (1..=63).contains(&l.len())
            && !l.starts_with('-')
            && !l.ends_with('-')
            && l.chars()
                .all(|c| c.is_alphanumeric() || c == '-' || c == '_')
    };
    let text = text.strip_suffix('.').unwrap_or(text);
    text.len() <= 253
        && text.split('.').all(label)
        // an incomplete or mistyped IP address
        && !text.chars().all(|c| c.is_ascii_digit() || c == '.')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn address(hostname: Option<&str>, ips: &[&str]) -> Result<Address, String> {
        Ok(Address {
            hostname: hostname.map(str::to_owned),
            ips: ips.iter().map(|ip| ip.parse().unwrap()).collect(),
        })
    }

    #[test]
    fn names_and_addresses() {
        assert_eq!(
            Address::parse(" office-pc.local "),
            address(Some("office-pc.local"), &[])
        );
        assert_eq!(Address::parse("192.0.2.20"), address(None, &["192.0.2.20"]));
        assert_eq!(
            Address::parse("2001:db8::1"),
            address(None, &["2001:db8::1"])
        );
        assert_eq!(
            Address::parse("192.0.2.20,office-pc 192.0.2.21, 192.0.2.20"),
            address(Some("office-pc"), &["192.0.2.20", "192.0.2.21"])
        );
    }

    #[test]
    fn mistakes() {
        for text in [
            "",
            " , ",
            "192.0.2",
            "192.0.2.300",
            "a b",
            "http://pc",
            "pc:4242",
            "-pc",
            "a..b",
        ] {
            assert!(Address::parse(text).is_err(), "{text}");
        }
    }

    #[test]
    fn the_text_is_read_back() {
        for text in [
            "office-pc, 192.0.2.20, 192.0.2.21",
            "office-pc",
            "192.0.2.20",
        ] {
            assert_eq!(Address::parse(text).unwrap().text(), text);
        }
    }
}
