use openmix_api::ApiServerHandle;
use serde_json::Value;
use std::{
    io::{Read, Write},
    net::{SocketAddr, TcpStream},
    time::Duration,
};
use tokio::time;

const DEADLINE: Duration = Duration::from_secs(2);

pub struct Http {
    pub headers: String,
    pub body: String,
}

impl Http {
    pub fn status(&self) -> u16 {
        self.headers
            .split_whitespace()
            .nth(1)
            .unwrap()
            .parse()
            .unwrap()
    }
    pub fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap_or_else(|err| panic!("{err}: {}", self.body))
    }
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .lines()
            .filter_map(|line| line.split_once(':'))
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.trim())
    }
}

pub async fn http(addr: SocketAddr, method: &str, path: &str, headers: &str, body: &str) -> Http {
    http_with_host(addr, &addr.to_string(), method, path, headers, body).await
}

pub async fn http_with_host(
    addr: SocketAddr,
    host: &str,
    method: &str,
    path: &str,
    headers: &str,
    body: &str,
) -> Http {
    // Real loopback I/O must keep a paused Tokio clock from jumping to
    // the next timer before the server has even received the request.
    let request = format!(
        "{method} {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n{headers}Content-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let exchange = tokio::task::spawn_blocking(move || {
        let mut stream = TcpStream::connect_timeout(&addr, DEADLINE).unwrap();
        stream.set_read_timeout(Some(DEADLINE)).unwrap();
        stream.set_write_timeout(Some(DEADLINE)).unwrap();
        stream.write_all(request.as_bytes()).unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        let (headers, body) = response
            .split_once("\r\n\r\n")
            .unwrap_or_else(|| panic!("invalid HTTP response: {response:?}"));
        Http {
            headers: headers.into(),
            body: body.into(),
        }
    });
    time::timeout(DEADLINE, exchange).await.unwrap().unwrap()
}

pub async fn get(server: &ApiServerHandle, path: &str) -> Http {
    http(server.http_addr, "GET", path, "", "").await
}
