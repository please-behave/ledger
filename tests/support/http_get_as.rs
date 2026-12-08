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
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nHost: ledger\r\nConnection: close\r\n{lines}\r\n"
    )
    .expect("send the request");
    parse_response(&mut stream)
}
