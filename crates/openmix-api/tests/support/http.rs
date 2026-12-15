use openmix_api::ApiServerHandle;
use serde_json::Value;
use std::{net::SocketAddr, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    time,
};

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
    time::timeout(DEADLINE, async {
        let mut stream = TcpStream::connect(addr).await.unwrap();
        let request = format!("{method} {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n{headers}Content-Length: {}\r\n\r\n{body}", body.len());
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).await.unwrap();
        let (headers, body) = response.split_once("\r\n\r\n").unwrap_or_else(|| panic!("invalid HTTP response: {response:?}"));
        Http { headers: headers.into(), body: body.into() }
    }).await.unwrap()
}

pub async fn get(server: &ApiServerHandle, path: &str) -> Http {
    http(server.http_addr, "GET", path, "", "").await
}
