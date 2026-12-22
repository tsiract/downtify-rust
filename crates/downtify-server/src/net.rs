//! Client addresses and trusted proxies.
//!
//! Reproduces `trusted_proxies_from_env`, `client_ip` and the `Origin` check in
//! `downtify/auth/core.py`. `DOWNTIFY_TRUSTED_PROXIES` is a comma-separated list
//! of addresses or CIDR networks whose `X-Forwarded-For`/`X-Forwarded-Host` are
//! believed; unset, nobody's is. Believing those headers from anyone would let a
//! client choose the address its failed logins are counted against, so they are
//! only read when the TCP peer is itself trusted.

use std::net::IpAddr;

/// One address or CIDR network a proxy may be in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Network {
    base: u128,
    bits: u8,
    v4: bool,
}

fn mask(value: u128, bits: u8, width: u8) -> u128 {
    if bits == 0 {
        return 0;
    }
    if bits >= width {
        return value;
    }
    let shift = (width - bits) as u32;
    (value >> shift) << shift
}

impl Network {
    /// Parse `ip` or `ip/prefix`; `None` for anything else.
    pub fn parse(text: &str) -> Option<Network> {
        let text = text.trim();
        if text.is_empty() {
            return None;
        }
        let (address, prefix) = match text.split_once('/') {
            Some((address, prefix)) => (address, Some(prefix.parse::<u8>().ok()?)),
            None => (text, None),
        };
        match address.parse::<IpAddr>().ok()? {
            IpAddr::V4(v4) => {
                let bits = prefix.unwrap_or(32);
                if bits > 32 {
                    return None;
                }
                Some(Network {
                    base: u32::from(v4) as u128,
                    bits,
                    v4: true,
                })
            }
            IpAddr::V6(v6) => {
                let bits = prefix.unwrap_or(128);
                if bits > 128 {
                    return None;
                }
                Some(Network {
                    base: u128::from(v6),
                    bits,
                    v4: false,
                })
            }
        }
    }

    /// Whether `address` falls inside this network.
    pub fn contains(&self, address: &str) -> bool {
        match (self.v4, address.parse::<IpAddr>().ok()) {
            (true, Some(IpAddr::V4(v4))) => {
                mask(u32::from(v4) as u128, self.bits, 32) == mask(self.base, self.bits, 32)
            }
            (false, Some(IpAddr::V6(v6))) => {
                mask(u128::from(v6), self.bits, 128) == mask(self.base, self.bits, 128)
            }
            _ => false,
        }
    }
}

/// `DOWNTIFY_TRUSTED_PROXIES` parsed into networks.
pub fn trusted_proxies_from_env() -> Vec<Network> {
    std::env::var("DOWNTIFY_TRUSTED_PROXIES")
        .unwrap_or_default()
        .split(',')
        .filter_map(|part| {
            let part = part.trim();
            if part.is_empty() {
                None
            } else {
                match Network::parse(part) {
                    Some(network) => Some(network),
                    None => {
                        tracing::warn!("DOWNTIFY_TRUSTED_PROXIES: ignoring {part:?}");
                        None
                    }
                }
            }
        })
        .collect()
}

fn in_networks(address: &str, trusted: &[Network]) -> bool {
    trusted.iter().any(|network| network.contains(address))
}

/// The client's address: the TCP peer, or — only when the peer is a trusted
/// proxy — the last `X-Forwarded-For` hop that isn't one.
pub fn client_ip(peer: &str, forwarded_for: Option<&str>, trusted: &[Network]) -> String {
    if trusted.is_empty() || !in_networks(peer, trusted) {
        return peer.to_string();
    }
    let hops: Vec<&str> = forwarded_for
        .unwrap_or("")
        .split(',')
        .map(str::trim)
        .filter(|hop| !hop.is_empty())
        .collect();
    for hop in hops.iter().rev() {
        if !in_networks(hop, trusted) {
            return (*hop).to_string();
        }
    }
    peer.to_string()
}

/// Whether the request's `Origin` (or `Referer`) is this host. A request with
/// neither (a non-browser client) passes; `X-Forwarded-Host` only counts from a
/// trusted proxy.
pub fn same_origin(
    origin_or_referer: Option<&str>,
    host: Option<&str>,
    forwarded_host: Option<&str>,
    peer: &str,
    trusted: &[Network],
) -> bool {
    let origin = match origin_or_referer {
        Some(origin) if !origin.is_empty() => origin,
        _ => return true,
    };
    let forwarded = if !trusted.is_empty() && in_networks(peer, trusted) {
        forwarded_host.unwrap_or("")
    } else {
        ""
    };
    let host = if !forwarded.is_empty() {
        forwarded
    } else {
        host.unwrap_or("")
    };
    if host.is_empty() {
        return false;
    }
    let origin_host = origin
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or(origin)
        .split('/')
        .next()
        .unwrap_or("");
    !origin_host.is_empty() && origin_host.eq_ignore_ascii_case(host)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn networks_match_prefixes() {
        let net = Network::parse("10.0.0.0/8").unwrap();
        assert!(net.contains("10.1.2.3"));
        assert!(!net.contains("11.1.2.3"));
        let single = Network::parse("192.168.1.5").unwrap();
        assert!(single.contains("192.168.1.5"));
        assert!(!single.contains("192.168.1.6"));
        assert!(Network::parse("not-an-ip").is_none());
    }

    #[test]
    fn client_ip_only_believes_trusted_peers() {
        let trusted = vec![Network::parse("10.0.0.0/8").unwrap()];
        // An untrusted peer's XFF is ignored.
        assert_eq!(client_ip("1.2.3.4", Some("9.9.9.9"), &trusted), "1.2.3.4");
        // A trusted peer's last non-trusted hop wins.
        assert_eq!(
            client_ip("10.0.0.1", Some("9.9.9.9, 10.0.0.2"), &trusted),
            "9.9.9.9"
        );
        // No proxies trusted: the peer is the address.
        assert_eq!(client_ip("1.2.3.4", Some("9.9.9.9"), &[]), "1.2.3.4");
    }

    #[test]
    fn same_origin_matches_host() {
        assert!(same_origin(None, Some("app:8000"), None, "", &[]));
        assert!(same_origin(
            Some("https://app:8000"),
            Some("app:8000"),
            None,
            "",
            &[]
        ));
        assert!(!same_origin(
            Some("https://evil.example"),
            Some("app:8000"),
            None,
            "",
            &[]
        ));
    }
}
