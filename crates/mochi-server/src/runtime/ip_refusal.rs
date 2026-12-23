//! An exchange refusing an account's key because of the caller's IP address: which refusals those
//! are (the plugin's manifest says, by code), and which IP the exchange saw when its text says.

use std::net::IpAddr;
use std::time::Duration;

use mochi_domain::ExchangeId;

use super::notify::NotifyKind;
use super::notify_message::{IpSeen, Message};
use super::plugins::display_name;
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
        // Whole first: an IPv6 address may end in "::". Only then without a sentence's
        // trailing punctuation.
        .filter_map(|piece| {
            piece
                .parse::<IpAddr>()
                .or_else(|_| piece.trim_end_matches(['.', ':']).parse())
                .or_else(|_| piece.trim_end_matches('.').parse())
                .ok()
        })
        .find(|ip| !ip.is_unspecified())
}

/// Where this computer's public IP is asked, when the owner allows it and the exchange did not
/// say which IP it refused.
const PUBLIC_IP_URL: &str = "https://api.ipify.org";
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(10);
/// An IPv6 address is at most 45 characters: anything much longer is not one.
const LOOKUP_MAX_BYTES: usize = 64;

/// This computer's public IP, as `api.ipify.org` sees it; `None` when it cannot be asked or its
/// answer is not one address.
pub(super) async fn lookup_public_ip(client: &reqwest::Client) -> Option<IpAddr> {
    let mut response = client
        .get(PUBLIC_IP_URL)
        .timeout(LOOKUP_TIMEOUT)
        .send()
        .await
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        body.extend_from_slice(&chunk);
        if body.len() > LOOKUP_MAX_BYTES {
            return None;
        }
    }
    std::str::from_utf8(&body).ok()?.trim().parse().ok()
}

impl Runtime {
    /// Tells the owner that `exchange` refused `account`'s key because of the caller's IP, when
    /// `code` says so. Without an IP in `text`, and with the owner's leave, this computer's public
    /// IP is looked up first; a failed lookup sends the message without one.
    pub(super) fn notify_ip_refusal(
        &mut self,
        account: &str,
        exchange: &ExchangeId,
        code: Option<&str>,
        text: &str,
    ) {
        let Some(refusal) = self.ip_refusal(exchange, code, text) else {
            return;
        };
        let name = display_name(exchange);
        let binance = exchange.as_str() == "binance";
        let routing = self.notify_routing();
        if refusal.ip.is_none()
            && routing.lookup_public_ip
            && routing.wants(super::notify::NotifyKind::IpRefused)
        {
            if let Some(handle) = self.handle.clone() {
                let account = account.to_string();
                tokio::spawn(async move {
                    let ip = lookup_public_ip(&super::notify::client()).await;
                    // Upgraded only now: a lookup under way does not hold the runtime up.
                    let Some(runtime) = handle.upgrade() else {
                        return;
                    };
                    let _ = runtime
                        .call(move |r| r.send_ip_refused(&account, &name, ip, true, binance))
                        .await;
                });
                return;
            }
        }
        self.send_ip_refused(account, &name, refusal.ip, false, binance);
    }

    fn send_ip_refused(
        &mut self,
        account: &str,
        exchange: &str,
        ip: Option<IpAddr>,
        looked_up: bool,
        binance: bool,
    ) {
        let ip = ip.map(|ip| self.redact(&ip.to_string()));
        let seen = ip.as_deref().map(|ip| {
            if looked_up {
                IpSeen::LookedUp(ip)
            } else {
                IpSeen::Exchange(ip)
            }
        });
        self.notify(NotifyKind::IpRefused, |words, at| {
            Message::ip_refused(words, account, exchange, seen, binance, at)
        });
    }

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
        assert_eq!(ip_in_text("request ip: 2001:db8::"), ip("2001:db8::"));
        assert_eq!(ip_in_text("request ip: 2001:db8::."), ip("2001:db8::"));
        assert_eq!(
            ip_in_text("Unmatched IP, please check your API key's bound IP addresses."),
            None
        );
        assert_eq!(ip_in_text("code 50110 at 12:30"), None);
        assert_eq!(ip_in_text("request ip: 0.0.0.0"), None);
    }
}
