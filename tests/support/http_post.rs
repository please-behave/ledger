use super::http_response::parse_response;
use std::io::Write;
use std::net::{SocketAddr, TcpStream};

pub fn post(address: SocketAddr, path: &str, body: &str) -> (u16, String) {
    let mut stream = TcpStream::connect(address).expect("connect to the service");
    let request = format!(
        "POST {path} HTTP/1.1\r\nHost: ledger\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    // One write: the service closes on a request it cannot parse, and a later write resets the connection.
    stream
        .write_all(request.as_bytes())
        .expect("send the request");
    parse_response(&mut stream)
}
