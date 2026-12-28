//! Tells systemd that the server is ready and still healthy, so that it restarts one
//! that hangs. Does nothing when not started by systemd.

use std::time::Duration;

#[cfg(target_os = "linux")]
pub fn send(state: &str) {
    use std::os::linux::net::SocketAddrExt;
    use std::os::unix::net::{SocketAddr, UnixDatagram};
    let Some(path) = std::env::var("NOTIFY_SOCKET")
        .ok()
        .filter(|p| !p.is_empty())
    else {
        return;
    };
    let address = match path.strip_prefix('@') {
        Some(name) => SocketAddr::from_abstract_name(name),
        None => SocketAddr::from_pathname(&path),
    };
    let sent = address.and_then(|a| UnixDatagram::unbound()?.send_to_addr(state.as_bytes(), &a));
    if let Err(e) = sent {
        eprintln!("Can't reach systemd: {e}");
    }
}

#[cfg(not(target_os = "linux"))]
pub fn send(_: &str) {}

/// How often systemd wants a sign of life, if it does. Half of its limit.
pub fn interval() -> Option<Duration> {
    let micros: u64 = std::env::var("WATCHDOG_USEC").ok()?.parse().ok()?;
    Some(Duration::from_micros(micros / 2))
}
