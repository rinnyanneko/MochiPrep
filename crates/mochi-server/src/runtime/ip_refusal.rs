//! An exchange refusing an account's key because of the caller's IP address: which refusals those
//! are (the plugin's manifest says, by code), and which IP the exchange saw when its text says.

use std::net::IpAddr;

use mochi_domain::ExchangeId;

use super::Runtime;

/// A refusal because of the caller's IP, with the IP when the exchange named it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct IpRefusal {
    pub ip: Option<IpAddr>,
}

/// The first IP address written in `text`, as Binance ("request ip: 203.0.113.7") and OKX ("Your
/// IP 198.51.100.4 is not included…") write it. The unspecified address names no one.
pub(super) fn ip_in_text(text: &str) -> Option<IpAddr> {
    text.split(|c: char| !(c.is_ascii_hexdigit() || c == '.' || c == ':'))
        .map(|piece| piece.trim_end_matches(['.', ':']))
        .filter_map(|piece| piece.parse::<IpAddr>().ok())
        .find(|ip| !ip.is_unspecified())
}

impl Runtime {
    /// Whether `code`, from `exchange`, is one its plugin declares as an IP refusal.
    pub(super) fn ip_refusal(
        &self,
        exchange: &ExchangeId,
        code: Option<&str>,
        text: &str,
    ) -> Option<IpRefusal> {
        let code = code?;
        let (_, manifest) = self.plugins.venue(exchange).ok()?;
        manifest
            .ip_refusal_codes
            .iter()
            .any(|declared| declared == code)
            .then(|| IpRefusal {
                ip: ip_in_text(text),
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(text: &str) -> Option<IpAddr> {
        Some(text.parse().unwrap())
    }

    #[test]
    fn ip_is_taken_from_the_exchange_text() {
        assert_eq!(
            ip_in_text("Invalid API-key, IP, or permissions for action, request ip: 203.0.113.7"),
            ip("203.0.113.7")
        );
        assert_eq!(
            ip_in_text("Your IP 198.51.100.4 is not included in your API key's IP whitelist."),
            ip("198.51.100.4")
        );
        assert_eq!(ip_in_text("request ip: 2001:db8::1"), ip("2001:db8::1"));
        assert_eq!(
            ip_in_text("Unmatched IP, please check your API key's bound IP addresses."),
            None
        );
        assert_eq!(ip_in_text("code 50110 at 12:30"), None);
        assert_eq!(ip_in_text("request ip: 0.0.0.0"), None);
    }
}
