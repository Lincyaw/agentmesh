//! Outbound, read-only ws/wss source. Validate every address and connect to the
//! checked SocketAddr directly. No second DNS lookup, redirects or proxy fallback.
use super::monitor::Events;
use crate::{protocol::validate_text, store::MonitorEnd};
use anyhow::{Context, Result, bail, ensure};
use futures::{SinkExt, StreamExt};
use http::header::{HeaderValue, SEC_WEBSOCKET_PROTOCOL};
use std::{net::IpAddr, time::Duration};
use tokio::{
    io::{self, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::{TcpStream, lookup_host},
    time::{Instant, timeout, timeout_at},
};
use tokio_websockets::{ClientBuilder, Connector, Limits};
use url::{Host, Url};

const PAYLOAD_LIMIT: usize = 1024 * 1024;

// Conservative subset of global unicast, excluding special-use prefixes,
// translation/tunneling ranges and platform metadata addresses.
fn public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let [a, b, c, d] = ip.octets();
            !ip.is_private()
                && !ip.is_loopback()
                && !ip.is_link_local()
                && !ip.is_documentation()
                && a != 0
                && a < 224
                && !matches!(
                    (a, b, c, d),
                    (100, 64..=127, _, _)
                        | (168, 63, 129, 16)
                        | (192, 0, 0, _)
                        | (192, 88, 99, _)
                        | (198, 18..=19, _, _)
                )
        }
        IpAddr::V6(ip) => {
            let [a, b, ..] = ip.segments();
            (0x2000..=0x3fff).contains(&a)
                && !matches!(
                    (a, b),
                    (0x2001, 0..=0x1ff) | (0x2001, 0xdb8) | (0x2002, _) | (0x3fff, 0..=0xfff)
                )
        }
    }
}

pub fn validate(input: &str, protocols: &[String]) -> Result<Url> {
    validate_text(input, "WebSocket URL", 4096)?;
    ensure!(
        input.bytes().all(|b| b.is_ascii_graphic() && b != b'\\')
            && (input.starts_with("ws://") || input.starts_with("wss://")),
        "expected an ASCII ws:// or wss:// URL without whitespace"
    );
    let url = Url::parse(input).context("invalid WebSocket URL")?;
    let authority = input
        .split_once("://")
        .unwrap()
        .1
        .split(['/', '?', '#'])
        .next()
        .unwrap_or_default();
    ensure!(
        !authority.is_empty()
            && !authority.contains('@')
            && url.username().is_empty()
            && url.password().is_none()
            && url.fragment().is_none()
            && url.port() != Some(0),
        "WebSocket URL cannot contain credentials, fragments or an invalid port"
    );
    let allowed = match url.host().context("WebSocket host required")? {
        Host::Ipv4(addr) => public(IpAddr::V4(addr)),
        Host::Ipv6(addr) => public(IpAddr::V6(addr)),
        Host::Domain(host) => {
            let h = host.trim_end_matches('.');
            h.contains('.')
                && !h.ends_with(".localhost")
                && !h.ends_with(".local")
                && !h.ends_with(".internal")
                && !h.contains('%')
        }
    };
    ensure!(allowed, "WebSocket destination must be public");
    ensure!(protocols.len() <= 16, "at most 16 WebSocket protocols");
    for (i, p) in protocols.iter().enumerate() {
        ensure!(
            !p.is_empty()
                && p.len() <= 128
                && p.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_\x60|~".contains(&b)),
            "invalid WebSocket protocol token"
        );
        ensure!(!protocols[..i].contains(p), "duplicate WebSocket protocol");
    }
    Ok(url)
}

pub async fn watch(
    url: &str,
    protocols: &[String],
    events: &Events,
    output: &mut (impl AsyncWrite + Unpin),
) -> Result<MonitorEnd> {
    let url = validate(url, protocols)?;
    let until = Instant::now() + Duration::from_secs(15);
    let stream = timeout_at(until, async {
        let host = url.host_str().unwrap().trim_matches(['[', ']']);
        let port = url.port_or_known_default().unwrap();
        let addresses = lookup_host((host, port)).await?.collect::<Vec<_>>();
        ensure!(
            !addresses.is_empty() && addresses.iter().all(|a| public(a.ip())),
            "WebSocket DNS must resolve only to public addresses"
        );
        let tcp = TcpStream::connect(addresses.as_slice()).await?;
        let tls = if url.scheme() == "wss" {
            Connector::new()?
        } else {
            Connector::Plain
        };
        Ok::<_, anyhow::Error>(tls.wrap(host, tcp).await?)
    })
    .await
    .context("WebSocket connection timed out")??;
    receive(stream, &url, protocols, until, events, output).await
}

pub(super) async fn receive(
    stream: impl AsyncRead + AsyncWrite + Unpin,
    url: &Url,
    protocols: &[String],
    until: Instant,
    events: &Events,
    output: &mut (impl AsyncWrite + Unpin),
) -> Result<MonitorEnd> {
    let mut client = ClientBuilder::new()
        .uri(url.as_str())?
        .limits(Limits::default().max_payload_len(Some(PAYLOAD_LIMIT)));
    if !protocols.is_empty() {
        client = client.add_header(
            SEC_WEBSOCKET_PROTOCOL,
            HeaderValue::from_str(&protocols.join(", "))?,
        )?;
    }
    let (read, write) = io::split(stream);
    let limited = io::join(read.take(64 * 1024), write);
    let (mut socket, response) = timeout_at(until, client.connect_on(limited))
        .await
        .context("WebSocket handshake timed out")??;
    socket.get_mut().reader_mut().set_limit(u64::MAX);
    if let Some(selected) = response.headers().get(SEC_WEBSOCKET_PROTOCOL) {
        ensure!(
            protocols.iter().any(|p| p == selected),
            "server selected an unoffered WebSocket protocol"
        );
    }
    while let Some(message) = socket.next().await {
        let message = message?;
        let placeholder;
        let text = if let Some(text) = message.as_text() {
            text
        } else if message.is_binary() {
            placeholder = format!("[binary frame, {} bytes]", message.as_payload().len());
            &placeholder
        } else if let Some((code, reason)) = message.as_close() {
            let code = u16::from(code);
            let _ = timeout(Duration::from_millis(200), socket.flush()).await;
            let ok = matches!(code, 1000 | 1001 | 1005);
            return Ok(MonitorEnd {
                close_code: Some(code),
                error: (!ok).then(|| format!("WebSocket closed ({code}) {reason}")),
                ..MonitorEnd::new(if ok { "succeeded" } else { "failed" })
            });
        } else {
            continue;
        };
        events.emit(text, false);
        output.write_all(text.as_bytes()).await?;
        output.write_all(b"\n").await?;
    }
    bail!("WebSocket disconnected without a close frame")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_public_sources_and_rejects_unsafe_addresses_and_protocols() {
        for good in [
            "wss://example.com/events?q=abc",
            "ws://1.1.1.1/",
            "wss://[2606:4700:4700::1111]/feed",
        ] {
            assert!(validate(good, &["changes.v2".into()]).is_ok(), "{good}");
        }
        for bad in [
            "http://example.com",
            "wss://user:token@example.com",
            "ws://@example.com",
            "wss://example.com/#x",
            "ws://example.com/a b",
            "ws://localhost.",
            "ws://foo.localhost",
            "ws://metadata.google.internal",
            "ws://0.0.0.0",
            "ws://127.1",
            "ws://0x7f000001",
            "ws://2130706433",
            "ws://169.254.169.254",
            "ws://10.1.1.1",
            "ws://172.16.5.5",
            "ws://192.168.0.9",
            "ws://100.100.100.200",
            "ws://[::1]",
            "ws://[::ffff:127.0.0.1]",
            "ws://[fd00::1]",
            "ws://[fe80::1]",
            "ws://[64:ff9b::7f00:1]",
            "ws://[2002:7f00:1::]",
            "ws://[2001:db8::1]",
        ] {
            assert!(validate(bad, &[]).is_err(), "{bad}");
        }
        for bad in ["", "one,two", "bad token", "line\r\n"] {
            assert!(validate("wss://example.com", &[bad.into()]).is_err());
        }
        assert!(validate("ws://example.com", &["a".into(), "a".into()]).is_err());
    }
}
