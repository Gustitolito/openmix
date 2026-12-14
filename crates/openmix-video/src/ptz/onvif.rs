//! SOAP 1.2 PTZ services and bounded IPv4 WS-Discovery.
use super::{Action, DiscoveredPtzCamera};
use base64::{Engine, engine::general_purpose::STANDARD};
use openmix_core::{PtzConfig, PtzProtocol};
use sha1::{Digest, Sha1};
use std::{io, time::Duration};
use tokio::net::UdpSocket;
use uuid::Uuid;

const PTZ: &str = "http://www.onvif.org/ver20/ptz/wsdl";
const MEDIA: &str = "http://www.onvif.org/ver10/media/wsdl";
const DEVICE: &str = "http://www.onvif.org/ver10/device/wsdl";
const SECURITY: &str = "http://docs.oasis-open.org/wss/2004/01/oasis-200401-wss";
fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}
pub(super) fn digest(nonce: &[u8], created: &str, password: &str) -> String {
    STANDARD.encode(
        Sha1::new()
            .chain_update(nonce)
            .chain_update(created)
            .chain_update(password)
            .finalize(),
    )
}
fn security(c: &PtzConfig) -> String {
    if c.username.is_empty() {
        return String::new();
    }
    let nonce = Uuid::new_v4();
    let created = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let hash = digest(nonce.as_bytes(), &created, &c.password);
    let encoded = STANDARD.encode(nonce.as_bytes());
    let user = escape(&c.username);
    format!(
        r#"<wsse:Security xmlns:wsse="{SECURITY}-wssecurity-secext-1.0.xsd" xmlns:wsu="{SECURITY}-wssecurity-utility-1.0.xsd"><wsse:UsernameToken><wsse:Username>{user}</wsse:Username><wsse:Password Type="{SECURITY}-username-token-profile-1.0#PasswordDigest">{hash}</wsse:Password><wsse:Nonce EncodingType="{SECURITY}-soap-message-security-1.0#Base64Binary">{encoded}</wsse:Nonce><wsu:Created>{created}</wsu:Created></wsse:UsernameToken></wsse:Security>"#
    )
}
fn text<'a>(node: roxmltree::Node<'a, '_>, key: &str) -> Option<&'a str> {
    node.descendants()
        .find(|n| n.has_tag_name(key))?
        .text()
        .map(str::trim)
}
#[derive(Debug)]
pub struct Client {
    http: reqwest::Client,
    config: PtzConfig,
    ptz: String,
    profile: String,
}
impl Client {
    pub async fn connect(config: &PtzConfig) -> io::Result<Self> {
        config.validate().map_err(io::Error::other)?;
        let host = if config.host.contains(':') {
            format!("[{}]", config.host)
        } else {
            config.host.clone()
        };
        let base = format!("http://{host}:{}", config.port);
        let mut client = Self {
            http: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_secs(3))
                .build()
                .map_err(io::Error::other)?,
            config: config.clone(),
            ptz: String::new(),
            profile: config.profile_token.clone(),
        };
        let caps = client
            .post(
                &format!("{base}/onvif/device_service"),
                DEVICE,
                "GetCapabilities",
                "<t:Category>All</t:Category>",
            )
            .await?;
        let doc = roxmltree::Document::parse(&caps).map_err(io::Error::other)?;
        let endpoint = |service: &str| -> io::Result<String> {
            let raw = doc
                .descendants()
                .find(|n| n.has_tag_name(service))
                .and_then(|node| text(node, "XAddr"))
                .ok_or_else(|| io::Error::other("missing service XAddr"))?;
            let url = url::Url::parse(&base)
                .and_then(|b| b.join(raw))
                .map_err(io::Error::other)?;
            if !matches!(url.scheme(), "http" | "https") {
                return Err(io::Error::other("invalid camera service URL"));
            }
            Ok(url.into())
        };
        client.ptz = endpoint("PTZ")?;
        if client.profile.is_empty() {
            let profiles = client
                .post(&endpoint("Media")?, MEDIA, "GetProfiles", "")
                .await?;
            let profiles = roxmltree::Document::parse(&profiles).map_err(io::Error::other)?;
            client.profile = profiles
                .descendants()
                .filter(|n| n.has_tag_name("Profiles"))
                .find_map(|n| n.attribute("token"))
                .ok_or_else(|| io::Error::other("no profile"))?
                .into();
        }
        Ok(client)
    }
    async fn post(&self, url: &str, ns: &str, op: &str, args: &str) -> io::Result<String> {
        let auth = security(&self.config);
        let body = format!(
            r#"<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:t="{ns}" xmlns:tt="http://www.onvif.org/ver10/schema"><s:Header>{auth}</s:Header><s:Body><t:{op}>{args}</t:{op}></s:Body></s:Envelope>"#
        );
        let mut response = self
            .http
            .post(url)
            .header(
                "Content-Type",
                format!(r#"application/soap+xml; charset=utf-8; action="{ns}/{op}""#),
            )
            .body(body)
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(io::Error::other)?;
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(io::Error::other)? {
            if bytes.len() + chunk.len() > 2_097_152 {
                return Err(io::Error::other("oversized SOAP response"));
            }
            bytes.extend_from_slice(&chunk);
        }
        let xml = String::from_utf8(bytes).map_err(io::Error::other)?;
        let doc = roxmltree::Document::parse(&xml).map_err(io::Error::other)?;
        if doc.descendants().any(|n| n.has_tag_name("Fault")) {
            return Err(io::Error::other("SOAP fault"));
        }
        Ok(xml)
    }
    async fn request(&self, op: &str, args: &str) -> io::Result<String> {
        self.post(
            &self.ptz,
            PTZ,
            op,
            &format!(
                "<t:ProfileToken>{}</t:ProfileToken>{args}",
                escape(&self.profile)
            ),
        )
        .await
    }
    /// Stop either axis group independently.
    pub async fn stop(&self, pan_tilt: bool, zoom: bool) -> io::Result<()> {
        self.request(
            "Stop",
            &format!("<t:PanTilt>{pan_tilt}</t:PanTilt><t:Zoom>{zoom}</t:Zoom>"),
        )
        .await?;
        Ok(())
    }
    pub async fn get_presets(&self) -> io::Result<Vec<(String, String)>> {
        let xml = self.request("GetPresets", "").await?;
        let doc = roxmltree::Document::parse(&xml).map_err(io::Error::other)?;
        Ok(doc
            .descendants()
            .filter(|n| n.has_tag_name("Preset"))
            .filter_map(|n| {
                Some((
                    n.attribute("token")?.into(),
                    text(n, "Name").unwrap_or_default().into(),
                ))
            })
            .collect())
    }
    pub(super) async fn send(&self, action: &Action) -> io::Result<Option<String>> {
        let (op, args) = match action {
            Action::Move(v) if v.iter().all(|x| *x == 0.) => {
                self.stop(true, true).await?;
                return Ok(None);
            }
            Action::Move([x, y, z]) => (
                "ContinuousMove",
                format!(
                    r#"<t:Velocity><tt:PanTilt x="{x}" y="{y}"/><tt:Zoom x="{z}"/></t:Velocity>"#
                ),
            ),
            Action::Home => ("GotoHomePosition", String::new()),
            Action::Recall(p) => {
                let s = p.recall_speed;
                let token = p.remote_token.clone().unwrap_or_else(|| p.slot.to_string());
                (
                    "GotoPreset",
                    format!(
                        r#"<t:PresetToken>{}</t:PresetToken><t:Speed><tt:PanTilt x="{s}" y="{s}"/><tt:Zoom x="{s}"/></t:Speed>"#,
                        escape(&token)
                    ),
                )
            }
            Action::Save(p) => {
                let token = p.remote_token.as_ref().map_or_else(String::new, |t| {
                    format!("<t:PresetToken>{}</t:PresetToken>", escape(t))
                });
                (
                    "SetPreset",
                    format!("<t:PresetName>{}</t:PresetName>{token}", escape(&p.name)),
                )
            }
            Action::Focus(_) => return Err(io::ErrorKind::Unsupported.into()),
        };
        let xml = self.request(op, &args).await?;
        let doc = roxmltree::Document::parse(&xml).map_err(io::Error::other)?;
        Ok(text(doc.root(), "PresetToken").map(str::to_owned))
    }
}
pub(super) fn parse_matches(xml: &str) -> Vec<DiscoveredPtzCamera> {
    let Ok(doc) = roxmltree::Document::parse(xml) else {
        return vec![];
    };
    doc.descendants()
        .filter(|n| n.has_tag_name("ProbeMatch"))
        .filter_map(|n| {
            let url = text(n, "XAddrs")?
                .split_whitespace()
                .filter_map(|s| url::Url::parse(s).ok())
                .find(|u| matches!(u.scheme(), "http" | "https"))?;
            let host = url.host_str()?.trim_matches(['[', ']']).to_owned();
            let name = text(n, "Scopes")
                .unwrap_or_default()
                .split_whitespace()
                .find_map(|s| s.split_once("/name/"))
                .map_or_else(|| host.clone(), |(_, name)| name.replace("%20", " "));
            Some(DiscoveredPtzCamera {
                name,
                host,
                port: url.port_or_known_default()?,
                xaddr: url.into(),
                protocol: PtzProtocol::Onvif,
            })
        })
        .collect()
}
pub async fn discover_onvif_cameras(timeout: Duration) -> io::Result<Vec<DiscoveredPtzCamera>> {
    let socket = UdpSocket::bind("0.0.0.0:0").await?;
    let id = Uuid::new_v4();
    let probe = format!(
        r#"<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:a="http://schemas.xmlsoap.org/ws/2004/08/addressing" xmlns:d="http://schemas.xmlsoap.org/ws/2005/04/discovery" xmlns:dn="http://www.onvif.org/ver10/network/wsdl"><s:Header><a:MessageID>urn:uuid:{id}</a:MessageID><a:To>urn:schemas-xmlsoap-org:ws:2005:04:discovery</a:To><a:Action>http://schemas.xmlsoap.org/ws/2005/04/discovery/Probe</a:Action></s:Header><s:Body><d:Probe><d:Types>dn:NetworkVideoTransmitter</d:Types></d:Probe></s:Body></s:Envelope>"#
    );
    socket
        .send_to(probe.as_bytes(), "239.255.255.250:3702")
        .await?;
    let mut cameras = Vec::new();
    let mut buf = vec![0; 65536];
    let end = tokio::time::Instant::now() + timeout.min(Duration::from_millis(1500));
    while tokio::time::Instant::now() < end {
        let Ok(result) = tokio::time::timeout_at(end, socket.recv(&mut buf)).await else {
            break;
        };
        if let Ok(xml) = std::str::from_utf8(&buf[..result?]) {
            for camera in parse_matches(xml) {
                if !cameras.contains(&camera) {
                    cameras.push(camera);
                }
            }
        }
    }
    Ok(cameras)
}
