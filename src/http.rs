//! Small HTTP client for the node RPC. Supports http:// and https:// URLs and DNS names,
//! so services can reach each other through public onrender.com addresses.

use std::io::Read;
use std::time::Duration;

use crate::error::{Result, err};

pub fn request(method: &str, url: &str, body: Option<&[u8]>) -> Result<(u16, Vec<u8>)> {
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err(err("RPC URL must start with http:// or https://"));
    }
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(10))
        .timeout(Duration::from_secs(60))
        .build();
    let req = agent.request(method, url);
    let result = match body {
        Some(b) => req.send_bytes(b),
        None => req.call(),
    };
    let response = match result {
        Ok(r) => r,
        Err(ureq::Error::Status(_, r)) => r,
        Err(e) => return Err(err(format!("request {url}: {e}"))),
    };
    let status = response.status();
    let mut out = Vec::new();
    response
        .into_reader()
        .take(64 * 1024 * 1024)
        .read_to_end(&mut out)?;
    Ok((status, out))
}
