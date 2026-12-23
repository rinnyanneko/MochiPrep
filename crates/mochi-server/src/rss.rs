//! The RSS feed of the owner's notifications: its text, and the listener it is read from.
//!
//! The listener is apart from the API's on purpose. It can be reached from the owner's network, so
//! it is handed the finished feed and its key and nothing else: no runtime, no state, no other
//! route. It answers the one link to private addresses, and 404 to anything else.

use std::convert::Infallible;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE, X_CONTENT_TYPE_OPTIONS};
use axum::http::{HeaderValue, Method, Request, Response, StatusCode};
use http_body_util::Full;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use mochi_domain::time::iso_string;
use mochi_store::RssItem;
use subtle::ConstantTimeEq;
use tokio::net::TcpListener;
use tokio::sync::{watch, Semaphore};
use tokio::task::JoinSet;
use tokio::time::{sleep, timeout};

const HOME: &str = "https://github.com/rinnyanneko/MochiPrep";
/// What the link's path holds before the key.
pub const PATH: &str = "/rss/";

/// How much a client may hold. A reader needs a moment and one connection.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub connections: usize,
    /// A whole connection, from accepting it to its last byte.
    pub lifetime: Duration,
}

pub const LIMITS: Limits = Limits {
    connections: 32,
    lifetime: Duration::from_secs(10),
};

/// What the listener answers with now.
pub struct Feed {
    pub key: String,
    pub xml: Bytes,
}

/// Whether a client at `ip` may read the feed: this computer, a private network, or a VPN's shared
/// range. A computer can have a public address of its own, when it dials the internet connection
/// itself, and there the port must not answer the internet.
pub fn allowed_peer(ip: IpAddr) -> bool {
    let IpAddr::V4(ip) = ip else {
        return false;
    };
    let [a, b, ..] = ip.octets();
    ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || (a == 100 && (64..128).contains(&b))
}

/// Answers readers until the sender of `feed` is dropped, which also ends the open connections.
pub async fn serve(listener: TcpListener, feed: watch::Receiver<Arc<Feed>>, limits: Limits) {
    let mut sender = feed.clone();
    tokio::select! {
        () = accept(listener, feed, limits) => {}
        () = async { while sender.changed().await.is_ok() {} } => {}
    }
}

async fn accept(listener: TcpListener, feed: watch::Receiver<Arc<Feed>>, limits: Limits) {
    let room = Arc::new(Semaphore::new(limits.connections));
    let mut open = JoinSet::new();
    loop {
        // Past the limit the next one waits in the system's queue until a connection ends.
        let Ok(place) = room.clone().acquire_owned().await else {
            return;
        };
        let (stream, peer) = match listener.accept().await {
            Ok(accepted) => accepted,
            Err(_) => {
                // Out of file handles, for one: trying at once again would only spin.
                sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        while open.try_join_next().is_some() {}
        if !allowed_peer(peer.ip()) {
            continue;
        }
        let feed = feed.clone();
        open.spawn(async move {
            let service = service_fn(|request| {
                let answer = answer(&request, &feed.borrow());
                async { Ok::<_, Infallible>(answer) }
            });
            let connection = http1::Builder::new()
                .keep_alive(false)
                .serve_connection(TokioIo::new(stream), service);
            // How it ends is the reader's business: there is nothing to tell the owner.
            let _ = timeout(limits.lifetime, connection).await;
            drop(place);
        });
    }
}

fn answer<B>(request: &Request<B>, feed: &Feed) -> Response<Full<Bytes>> {
    let known = matches!(*request.method(), Method::GET | Method::HEAD)
        && request
            .uri()
            .path()
            .strip_prefix(PATH)
            .is_some_and(|key| key.as_bytes().ct_eq(feed.key.as_bytes()).into());
    if !known {
        let mut response = Response::new(Full::default());
        *response.status_mut() = StatusCode::NOT_FOUND;
        return response;
    }
    // For a HEAD, hyper sends the headers and leaves the body out.
    let mut response = Response::new(Full::new(feed.xml.clone()));
    let headers = response.headers_mut();
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/rss+xml; charset=utf-8"),
    );
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    response
}

/// The feed as RSS 2.0, newest entry first as given.
pub fn render(items: &[RssItem]) -> String {
    let mut out =
        String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<rss version=\"2.0\"><channel>");
    element(&mut out, "title", "MochiPrep");
    element(&mut out, "link", HOME);
    element(&mut out, "description", "Notifications from MochiPrep");
    // Minutes a reader may wait before it asks again.
    element(&mut out, "ttl", "5");
    for item in items {
        out.push_str("\n<item>");
        element(&mut out, "title", &item.title);
        // A reader takes a description as HTML: escaped as HTML first, a typed name stays text.
        let lines: Vec<_> = item.body.lines().map(escape).collect();
        element(&mut out, "description", &lines.join("<br>"));
        element(&mut out, "pubDate", &rfc822(item.at_ms));
        out.push_str("<guid isPermaLink=\"false\">");
        out.push_str(&format!("mochiprep-{}-{}", item.id, item.at_ms));
        out.push_str("</guid></item>");
    }
    out.push_str("\n</channel></rss>\n");
    out
}

fn element(out: &mut String, name: &str, text: &str) {
    out.push_str(&format!("<{name}>{}</{name}>", escape(text)));
}

/// `text` for XML or HTML, without the characters XML 1.0 cannot hold: one of them makes a reader
/// refuse the whole feed.
fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            '\t' | '\n' | '\r' => out.push(c),
            c if c < ' ' || matches!(c, '\u{fffe}' | '\u{ffff}') => {}
            c => out.push(c),
        }
    }
    out
}

/// `Tue, 22 Dec 2026 16:18:20 GMT`, the form RSS asks for.
fn rfc822(ms: i64) -> String {
    const DAYS: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    // Any time a notification can have is in years 0 to 9999, where these positions hold.
    let iso = iso_string(ms.clamp(0, 253_402_300_799_999));
    let day = DAYS[ms.max(0).div_euclid(86_400_000).rem_euclid(7) as usize];
    let month = iso[5..7].parse::<usize>().map_or("Jan", |m| MONTHS[m - 1]);
    format!(
        "{day}, {} {month} {} {} GMT",
        &iso[8..10],
        &iso[..4],
        &iso[11..19]
    )
}

/// Every address the owner can give a reader, each with its network adapter's name: the one this
/// computer reaches the internet through first, since a phone at home is on that network, and last
/// the one without a name, which only this computer can use. A tunnel or a proxy here needs it.
pub fn addresses() -> Vec<(Option<String>, Ipv4Addr)> {
    let main = main_address();
    let mut found: Vec<_> = if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|interface| match interface.ip() {
            // A link-local address means the network gave none: nothing else is on it.
            IpAddr::V4(ip)
                if allowed_peer(ip.into()) && !ip.is_loopback() && !ip.is_link_local() =>
            {
                Some((Some(interface.name), ip))
            }
            _ => None,
        })
        .collect();
    found.sort_by_key(|(name, ip)| (Some(*ip) != main, name.clone(), *ip));
    found.dedup_by_key(|(_, ip)| *ip);
    found.push((None, Ipv4Addr::LOCALHOST));
    found
}

/// This computer's address on its way out. Naming a peer makes the system choose the route, and
/// sends nothing.
fn main_address() -> Option<Ipv4Addr> {
    let socket = std::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    socket.connect((Ipv4Addr::new(192, 0, 2, 1), 9)).ok()?;
    match socket.local_addr().ok()?.ip() {
        IpAddr::V4(ip) => Some(ip),
        IpAddr::V6(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;
    use tokio::time::Instant;

    const KEY: &str = "0123456789abcdefghijkl";

    fn item(id: i64, title: &str, body: &str) -> RssItem {
        RssItem {
            id,
            at_ms: 1_797_956_300_000,
            title: title.into(),
            body: body.into(),
        }
    }

    #[test]
    fn our_own_reader_reads_it_back() {
        let xml = render(&[
            item(2, "📌 開多 BTC-USDT", "帳戶: Main\n數量: 1"),
            item(1, "⏸️ Agent paused", ""),
        ]);
        let read = mochi_market::news::parse_feed(&xml, "test");
        let titles: Vec<_> = read.iter().map(|news| news.title.as_str()).collect();
        assert_eq!(titles.len(), 2, "{xml}");
        assert!(titles[0].contains("開多 BTC-USDT") && titles[1].contains("Agent paused"));
        assert!(xml.contains("<pubDate>Tue, 22 Dec 2026 16:18:20 GMT</pubDate>"));
        assert!(xml.contains("<guid isPermaLink=\"false\">mochiprep-2-1797956300000</guid>"));
        assert!(render(&[]).contains("<channel>"));
    }

    #[test]
    fn typed_markup_and_control_characters_stay_text() {
        let xml = render(&[item(
            1,
            "a <b>&]]>",
            "Agent: <script>x</script>\u{0}\u{1b}\u{ffff}\nR&D",
        )]);
        assert!(
            xml.contains("<title>a &lt;b&gt;&amp;]]&gt;</title>"),
            "{xml}"
        );
        // Read as XML this is `Agent: &lt;script&gt;…`, which as HTML shows what was typed.
        assert!(xml.contains(
            "<description>Agent: &amp;lt;script&amp;gt;x&amp;lt;/script&amp;gt;&lt;br&gt;R&amp;amp;D</description>"
        ), "{xml}");
        assert!(!xml.contains(['\u{0}', '\u{1b}', '\u{ffff}']));
    }

    #[test]
    fn only_private_addresses_are_answered() {
        for yes in [
            "127.0.0.1",
            "10.1.2.3",
            "172.16.0.1",
            "172.31.255.255",
            "192.168.1.20",
            "169.254.3.4",
            "100.64.0.1",
            "100.127.255.255",
        ] {
            assert!(allowed_peer(yes.parse().unwrap()), "{yes}");
        }
        for no in [
            "8.8.8.8",
            "172.15.0.1",
            "172.32.0.1",
            "192.169.0.1",
            "100.63.255.255",
            "100.128.0.1",
            "0.0.0.0",
            "::1",
            "fe80::1",
            "2001:db8::1",
        ] {
            assert!(!allowed_peer(no.parse().unwrap()), "{no}");
        }
    }

    #[test]
    fn this_computer_is_always_among_the_addresses() {
        let found = addresses();
        assert_eq!(found.last(), Some(&(None, Ipv4Addr::LOCALHOST)));
        assert!(found.iter().all(|(_, ip)| allowed_peer((*ip).into())));
        let named = &found[..found.len() - 1];
        assert!(named
            .iter()
            .all(|(name, _)| name.as_ref().is_some_and(|n| !n.is_empty())));
    }

    async fn start(limits: Limits) -> (u16, watch::Sender<Arc<Feed>>, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (sender, feed) = watch::channel(Arc::new(Feed {
            key: KEY.into(),
            xml: "<rss/>".into(),
        }));
        (port, sender, tokio::spawn(serve(listener, feed, limits)))
    }

    async fn ask(port: u16, method: &str, path: &str) -> String {
        let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port))
            .await
            .unwrap();
        // A tunnel's own host name, which the API's port would refuse.
        let head = format!(
            "{method} {path} HTTP/1.1\r\nHost: feed.example.com\r\nContent-Length: 0\r\n\r\n"
        );
        stream.write_all(head.as_bytes()).await.unwrap();
        let mut answer = String::new();
        stream.read_to_string(&mut answer).await.unwrap();
        answer
    }

    #[tokio::test]
    async fn answers_the_link_and_nothing_else() {
        let (port, feed, _server) = start(LIMITS).await;
        let link = format!("/rss/{KEY}");
        let read = ask(port, "GET", &link).await;
        assert!(read.starts_with("HTTP/1.1 200"), "{read}");
        assert!(read.contains("application/rss+xml") && read.ends_with("<rss/>"));
        let head = ask(port, "HEAD", &link).await;
        assert!(head.starts_with("HTTP/1.1 200") && !head.contains("<rss/>"));
        for (method, path) in [
            ("GET", "/".to_string()),
            ("GET", "/rss/".into()),
            ("GET", "/rss/0123456789abcdefghijkm".into()),
            ("GET", format!("{link}/")),
            ("GET", format!("/rss{link}")),
            ("GET", "/api/session".into()),
            ("GET", "/api/state".into()),
            ("GET", "/index.html".into()),
            ("POST", link.clone()),
            ("DELETE", link.clone()),
            ("OPTIONS", link.clone()),
        ] {
            let answer = ask(port, method, &path).await;
            assert!(
                answer.starts_with("HTTP/1.1 404"),
                "{method} {path}: {answer}"
            );
            assert!(answer.ends_with("\r\n\r\n"), "says nothing more: {answer}");
        }
        // A new link stops the old one at once.
        feed.send_replace(Arc::new(Feed {
            key: "lkjihgfedcba9876543210".into(),
            xml: "<rss/>".into(),
        }));
        assert!(ask(port, "GET", &link).await.starts_with("HTTP/1.1 404"));
        assert!(ask(port, "GET", "/rss/lkjihgfedcba9876543210")
            .await
            .starts_with("HTTP/1.1 200"));
    }

    #[tokio::test]
    async fn stalled_clients_do_not_keep_a_reader_out() {
        let limits = Limits {
            connections: 2,
            lifetime: Duration::from_millis(300),
        };
        let (port, _feed, _server) = start(limits).await;
        let mut stalled = Vec::new();
        for _ in 0..4 {
            stalled.push(
                TcpStream::connect((Ipv4Addr::LOCALHOST, port))
                    .await
                    .unwrap(),
            );
        }
        let started = Instant::now();
        let link = format!("/rss/{KEY}");
        let read = timeout(Duration::from_secs(5), ask(port, "GET", &link)).await;
        assert!(read.unwrap().starts_with("HTTP/1.1 200"));
        assert!(started.elapsed() >= limits.lifetime, "the limit held them");
    }

    #[tokio::test]
    async fn stopping_it_ends_open_connections_and_frees_the_port() {
        let (port, feed, server) = start(LIMITS).await;
        let mut open = TcpStream::connect((Ipv4Addr::LOCALHOST, port))
            .await
            .unwrap();
        assert!(ask(port, "GET", "/").await.starts_with("HTTP/1.1 404"));
        drop(feed);
        timeout(Duration::from_secs(5), server)
            .await
            .unwrap()
            .unwrap();
        let ended = timeout(Duration::from_secs(5), open.read(&mut [0; 8]))
            .await
            .unwrap();
        assert!(matches!(ended, Ok(0) | Err(_)));
        TcpListener::bind((Ipv4Addr::LOCALHOST, port))
            .await
            .unwrap();
    }
}
