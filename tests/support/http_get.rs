use super::http_get_as::get_as;
use std::net::SocketAddr;

pub fn get(address: SocketAddr, path: &str) -> (u16, String) {
    get_as(address, path, &[("X-Viewer-Id", "1")])
}
