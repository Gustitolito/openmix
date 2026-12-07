//! External control APIs (HTTP/XML, TCP tally & triggers, WebSocket state stream).

/// Default control server network settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ApiConfig {
    pub http_port: u16,
    pub tcp_port: u16,
}

impl Default for ApiConfig {
    fn default() -> Self {
        Self {
            http_port: 8088,
            tcp_port: 8099,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_ports_match_broadcast_defaults() {
        let cfg = ApiConfig::default();
        assert_eq!(cfg.http_port, 8088);
        assert_eq!(cfg.tcp_port, 8099);
    }
}
