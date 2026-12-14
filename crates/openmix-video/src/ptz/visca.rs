//! Sony VISCA command payloads and IP transport.
use super::{Action, PtzFocusCommand as Focus};
use openmix_core::{PtzConfig, PtzProtocol};
use tokio::{
    io::AsyncWriteExt,
    net::{TcpStream, UdpSocket},
};

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn speed(v: f32, max: u8, min: u8) -> u8 {
    (v.abs().min(1.) * f32::from(max))
        .round()
        .max(f32::from(min)) as u8
}
fn direction(v: f32, positive: u8) -> u8 {
    if v > 0. {
        positive
    } else if v < 0. {
        3 - positive
    } else {
        3
    }
}

pub(super) fn packets(address: u8, action: &Action) -> Vec<Vec<u8>> {
    let a = 0x80 | (address & 7);
    match action {
        Action::Move([pan, tilt, zoom]) => {
            let z = if *zoom == 0. {
                0
            } else {
                (if *zoom > 0. { 0x20 } else { 0x30 }) | speed(*zoom, 7, 0)
            };
            vec![
                vec![
                    a,
                    1,
                    6,
                    1,
                    speed(*pan, 24, 1),
                    speed(*tilt, 20, 1),
                    direction(*pan, 2),
                    direction(*tilt, 1),
                    255,
                ],
                vec![a, 1, 4, 7, z, 255],
            ]
        }
        Action::Focus(mode) => {
            let (cmd, param) = match mode {
                Focus::Auto => (0x38, 2),
                Focus::Manual => (0x38, 3),
                Focus::Far(_) => (8, 2),
                Focus::Near(_) => (8, 3),
                Focus::Stop => (8, 0),
            };
            vec![vec![a, 1, 4, cmd, param, 255]]
        }
        Action::Home => vec![vec![a, 1, 6, 4, 255]],
        Action::Save(p) | Action::Recall(p) => vec![vec![
            a,
            1,
            4,
            0x3f,
            if matches!(action, Action::Save(_)) {
                1
            } else {
                2
            },
            p.slot - 1,
            255,
        ]],
    }
}
fn frame(payload: &[u8], sequence: u32) -> Vec<u8> {
    let mut out = vec![1, 0];
    out.extend(
        u16::try_from(payload.len())
            .expect("short VISCA command")
            .to_be_bytes(),
    );
    out.extend(sequence.to_be_bytes());
    out.extend(payload);
    out
}
#[derive(Default)]
pub(super) struct Transport {
    sequence: u32,
    tcp: Option<TcpStream>,
    udp: Option<UdpSocket>,
}
impl Transport {
    pub(super) async fn send(&mut self, c: &PtzConfig, action: &Action) -> std::io::Result<()> {
        let target = (c.host.as_str(), c.port);
        for payload in packets(c.camera_address, action) {
            let bytes = if c.protocol == PtzProtocol::ViscaRawUdp {
                payload
            } else {
                let data = frame(&payload, self.sequence);
                self.sequence = self.sequence.wrapping_add(1);
                data
            };
            if c.protocol == PtzProtocol::ViscaOverIpTcp {
                let mut stream = if let Some(stream) = self.tcp.take() {
                    stream
                } else {
                    TcpStream::connect(target).await?
                };
                stream.write_all(&bytes).await?;
                self.tcp = Some(stream);
            } else {
                if self.udp.is_none() {
                    let addr = tokio::net::lookup_host(target)
                        .await?
                        .next()
                        .ok_or(std::io::ErrorKind::AddrNotAvailable)?;
                    let socket = UdpSocket::bind(if addr.is_ipv4() {
                        "0.0.0.0:0"
                    } else {
                        "[::]:0"
                    })
                    .await?;
                    socket.connect(addr).await?;
                    self.udp = Some(socket);
                }
                if let Some(socket) = &self.udp {
                    socket.send(&bytes).await?;
                }
            }
        }
        Ok(())
    }
}
