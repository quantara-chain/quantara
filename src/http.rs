//! Tiny HTTP/1.0 client for the local node RPC. No extra dependencies.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::Duration;

use crate::error::{Result, err};

pub fn request(method: &str, url: &str, body: Option<&[u8]>) -> Result<(u16, Vec<u8>)> {
    let parsed = parse_url(url)?;
    let mut stream = TcpStream::connect_timeout(&parsed.addr, Duration::from_secs(5))
        .map_err(|e| err(format!("connect {}: {e}", parsed.addr)))?;
    stream.set_read_timeout(Some(Duration::from_secs(30)))?;
    stream.set_write_timeout(Some(Duration::from_secs(30)))?;
    let body = body.unwrap_or(&[]);
    let req = format!(
        "{method} {path} HTTP/1.0\r\nHost: {host}\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n",
        path = parsed.path,
        host = parsed.host_header,
        len = body.len(),
    );
    stream.write_all(req.as_bytes())?;
    stream.write_all(body)?;
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw)?;
    let text_end = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| err("http response has no header"))?;
    let header = String::from_utf8_lossy(&raw[..text_end]).to_string();
    let status = header
        .split_whitespace()
        .nth(1)
        .ok_or_else(|| err("http status missing"))?
        .parse::<u16>()
        .map_err(|_| err("bad http status"))?;
    Ok((status, raw[text_end + 4..].to_vec()))
}

struct Parsed {
    addr: std::net::SocketAddr,
    host_header: String,
    path: String,
}

fn parse_url(url: &str) -> Result<Parsed> {
    let rest = url
        .strip_prefix("http://")
        .ok_or_else(|| err("only http:// RPC URLs are supported"))?;
    let (hostport, path) = match rest.split_once('/') {
        Some((h, p)) => (h, format!("/{p}")),
        None => (rest, "/".to_string()),
    };
    let (host, port) = hostport
        .rsplit_once(':')
        .ok_or_else(|| err("RPC URL needs a port"))?;
    let port: u16 = port.parse().map_err(|_| err("bad RPC port"))?;
    let ip: std::net::IpAddr = host
        .parse()
        .map_err(|_| err("RPC host must be an IP address"))?;
    Ok(Parsed {
        addr: std::net::SocketAddr::new(ip, port),
        host_header: hostport.to_string(),
        path,
    })
}
