//! Asks the instance in the same container whether it is ready.

use anyhow::{Context, Result, bail, ensure};
use std::io::{ErrorKind, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream};
use std::time::{Duration, Instant};

const TIMEOUT: Duration = Duration::from_secs(2);
const LONGEST_STATUS_LINE: usize = 1024;

pub fn check(listen_address: SocketAddr) -> Result<()> {
    let loopback = match listen_address.ip() {
        IpAddr::V4(_) => IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V6(_) => IpAddr::V6(Ipv6Addr::LOCALHOST),
    };
    let address = SocketAddr::new(loopback, listen_address.port());
    let status = readiness_status(address, Instant::now() + TIMEOUT)
        .with_context(|| format!("cannot ask {address}/readyz"))?;
    ensure!(
        (200..300).contains(&status),
        "{address}/readyz answered with status {status}"
    );
    Ok(())
}

fn readiness_status(address: SocketAddr, deadline: Instant) -> Result<u16> {
    let mut stream = TcpStream::connect_timeout(&address, remaining(deadline)?)?;
    stream.set_write_timeout(Some(remaining(deadline)?))?;
    write!(
        stream,
        "GET /readyz HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n"
    )?;
    let mut response = Vec::new();
    let mut buffer = [0; 256];
    while !response.contains(&b'\n') {
        ensure!(response.len() < LONGEST_STATUS_LINE, "no HTTP status line");
        stream.set_read_timeout(Some(remaining(deadline)?))?;
        match stream.read(&mut buffer) {
            Ok(0) => bail!("the connection closed without an answer"),
            Ok(length) => response.extend(buffer.iter().take(length)),
            Err(error) if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                bail!("no answer within {} seconds", TIMEOUT.as_secs())
            }
            Err(error) => return Err(error.into()),
        }
    }
    String::from_utf8_lossy(&response)
        .split_whitespace()
        .nth(1)
        .and_then(|status| status.parse().ok())
        .context("no HTTP status line")
}

fn remaining(deadline: Instant) -> Result<Duration> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|left| !left.is_zero())
        .with_context(|| format!("no answer within {} seconds", TIMEOUT.as_secs()))
}
