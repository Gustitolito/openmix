use super::model::{MidiBackend, MidiInboundEvent, OscBackend, OscInboundEvent};
use std::{net::SocketAddr, sync::Mutex};
use tokio::sync::mpsc;

#[derive(Debug)]
struct MockPort<E, M> {
    inbound: mpsc::Sender<E>,
    receiver: Mutex<Option<mpsc::Receiver<E>>>,
    sent: Mutex<Vec<M>>,
}
impl<E, M> Default for MockPort<E, M> {
    fn default() -> Self {
        let (inbound, rx) = mpsc::channel(128);
        Self {
            inbound,
            receiver: Mutex::new(Some(rx)),
            sent: Mutex::default(),
        }
    }
}
impl<E, M> MockPort<E, M> {
    fn record(&self, msg: M) {
        self.sent
            .lock()
            .expect("mock output mutex poisoned")
            .push(msg);
    }
    fn take_sent(&self) -> Vec<M> {
        std::mem::take(&mut *self.sent.lock().expect("mock output mutex poisoned"))
    }
    fn receiver(&self) -> Option<mpsc::Receiver<E>> {
        self.receiver
            .lock()
            .expect("mock input mutex poisoned")
            .take()
    }
}
#[derive(Debug, Default)]
pub struct MockMidiBackend(MockPort<MidiInboundEvent, (Option<String>, [u8; 3])>);
impl MockMidiBackend {
    #[must_use]
    pub fn inbound_sender(&self) -> mpsc::Sender<MidiInboundEvent> {
        self.0.inbound.clone()
    }
    #[must_use]
    pub fn take_sent(&self) -> Vec<(Option<String>, [u8; 3])> {
        self.0.take_sent()
    }
}
impl MidiBackend for MockMidiBackend {
    fn send_message(&self, device: Option<&str>, bytes: [u8; 3]) -> Result<(), String> {
        self.0.record((device.map(str::to_owned), bytes));
        Ok(())
    }
    fn take_inbound_rx(&self) -> Option<mpsc::Receiver<MidiInboundEvent>> {
        self.0.receiver()
    }
}
#[derive(Debug, Default)]
pub struct MockOscBackend(MockPort<OscInboundEvent, (SocketAddr, String, f32)>);
impl MockOscBackend {
    #[must_use]
    pub fn inbound_sender(&self) -> mpsc::Sender<OscInboundEvent> {
        self.0.inbound.clone()
    }
    #[must_use]
    pub fn take_sent(&self) -> Vec<(SocketAddr, String, f32)> {
        self.0.take_sent()
    }
}
impl OscBackend for MockOscBackend {
    fn send_osc(&self, addr: SocketAddr, path: &str, arg: f32) -> Result<(), String> {
        self.0.record((addr, path.into(), arg));
        Ok(())
    }
    fn take_inbound_rx(&self) -> Option<mpsc::Receiver<OscInboundEvent>> {
        self.0.receiver()
    }
}
