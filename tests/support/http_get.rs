use super::http_response::parse_response;
use std::io::Write;
use std::net::{SocketAddr, TcpStream};

pub fn get(address: SocketAddr, path: &str) -> (u16, String) {
    let mut stream = TcpStream::connect(address).expect("connect to the service");
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nHost: ledger\r\nConnection: close\r\n\r\n"
    )
    .expect("send the request");
    parse_response(&mut stream)
}
