use super::http_response::parse_response;
use std::fmt::Write as _;
use std::io::Write;
use std::net::{SocketAddr, TcpStream};

pub fn get_as(address: SocketAddr, path: &str, headers: &[(&str, &str)]) -> (u16, String) {
    let mut stream = TcpStream::connect(address).expect("connect to the service");
    let mut lines = String::new();
    for (name, value) in headers {
        write!(lines, "{name}: {value}\r\n").expect("write to a string");
    }
    let request =
        format!("GET {path} HTTP/1.1\r\nHost: ledger\r\nConnection: close\r\n{lines}\r\n");
    // One write: the service closes on a request it cannot parse, and a later write resets the connection.
    stream
        .write_all(request.as_bytes())
        .expect("send the request");
    parse_response(&mut stream)
}
