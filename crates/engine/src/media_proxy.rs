//! TLS tunnels for the page resolver. Only this broker connects to site addresses.
use crate::{network, platform};
use anyhow::{Result, bail};
use std::{
    io::{Read, Write},
    net::{Shutdown, TcpListener, TcpStream},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use url::Host;

pub(crate) struct PublicProxy {
    pub(crate) url: String,
    stop: Arc<AtomicBool>,
}

impl PublicProxy {
    pub(crate) fn start() -> Result<Self> {
        let listener = TcpListener::bind(("127.0.0.1", 0))?;
        listener.set_nonblocking(true)?;
        let url = format!("http://{}", listener.local_addr()?);
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = stop.clone();
        thread::spawn(move || {
            let active = Arc::new(AtomicUsize::new(0));
            while !stopping.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((socket, _)) if active.load(Ordering::Relaxed) < 12 => {
                        active.fetch_add(1, Ordering::Relaxed);
                        let active = active.clone();
                        let stopping = stopping.clone();
                        thread::spawn(move || {
                            let _ = tunnel(socket, &stopping);
                            active.fetch_sub(1, Ordering::Relaxed);
                        });
                    }
                    Ok(_) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(15));
                    }
                    Err(_) => break,
                }
            }
        });
        Ok(Self { url, stop })
    }
}

impl Drop for PublicProxy {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn tunnel(mut client: TcpStream, stopping: &AtomicBool) -> Result<()> {
    client.set_nonblocking(false)?;
    client.set_read_timeout(Some(Duration::from_secs(2)))?;
    client.set_write_timeout(Some(Duration::from_secs(12)))?;
    let mut request = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(3);
    while !request.ends_with(b"\r\n\r\n") {
        if request.len() >= 8192 || Instant::now() > deadline {
            bail!("invalid_media_proxy_request");
        }
        let mut byte = [0];
        client.read_exact(&mut byte)?;
        request.push(byte[0]);
    }

    let mut line = std::str::from_utf8(&request)?
        .lines()
        .next()
        .unwrap_or_default()
        .split_ascii_whitespace();
    if line.next() != Some("CONNECT") {
        bail!("invalid_media_proxy_request");
    }
    let authority = line.next().unwrap_or_default();
    if authority.is_empty() || authority.contains(['/', '\\', '@', '?', '#', '%']) {
        bail!("invalid_media_proxy_request");
    }
    let target = platform::checked_url(&format!("https://{authority}"))?;
    if target.port_or_known_default() != Some(443) {
        bail!("invalid_media_proxy_request");
    }

    let mut addresses = match target.host() {
        Some(Host::Ipv4(ip)) if network::is_public(ip.into()) => vec![(ip, 443).into()],
        Some(Host::Ipv6(ip)) if network::is_public(ip.into()) => vec![(ip, 443).into()],
        Some(Host::Domain(host)) => network::public_addresses(host, 443)?,
        _ => bail!("private_network_blocked"),
    };
    // Follow the host's address-family preference, with a fallback to the other
    // family when the preferred route cannot connect.
    if let Some(other) = addresses
        .iter()
        .position(|address| address.is_ipv4() != addresses[0].is_ipv4())
    {
        addresses.swap(1, other);
    }
    let mut remote = addresses
        .iter()
        .take(4)
        .take_while(|_| !stopping.load(Ordering::Relaxed))
        .find_map(|address| TcpStream::connect_timeout(address, Duration::from_secs(3)).ok())
        .ok_or_else(|| anyhow::anyhow!("media_page_connection_failed"))?;
    remote.set_read_timeout(Some(Duration::from_secs(18)))?;
    remote.set_write_timeout(Some(Duration::from_secs(18)))?;
    client.set_read_timeout(Some(Duration::from_secs(18)))?;
    client.write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")?;
    let mut upstream = remote.try_clone()?;
    let mut downstream = client.try_clone()?;
    thread::scope(|scope| {
        scope.spawn(move || {
            let _ = std::io::copy(&mut downstream, &mut upstream);
            let _ = upstream.shutdown(Shutdown::Write);
        });
        let _ = std::io::copy(&mut remote, &mut client);
        let _ = client.shutdown(Shutdown::Write);
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proxy_rejects_local_addresses_and_plain_http_requests() {
        let proxy = PublicProxy::start().unwrap();
        let address = proxy.url.strip_prefix("http://").unwrap();
        for request in [
            "CONNECT 127.0.0.1:443 HTTP/1.1",
            "CONNECT [::1]:443 HTTP/1.1",
            "CONNECT localhost:443 HTTP/1.1",
            "CONNECT 1.1.1.1:80 HTTP/1.1",
            "GET http://127.0.0.1/ HTTP/1.1",
        ] {
            let mut client = TcpStream::connect(address).unwrap();
            client
                .set_read_timeout(Some(Duration::from_secs(4)))
                .unwrap();
            write!(client, "{request}\r\n\r\n").unwrap();
            let mut reply = String::new();
            client.read_to_string(&mut reply).unwrap();
            assert!(reply.is_empty(), "{request}");
        }
    }
}
