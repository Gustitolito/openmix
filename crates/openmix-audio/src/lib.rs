//! Real-time multi-bus audio mixer and DSP engine for OpenMix.

/// Audio routing bus identifiers (Master + auxiliary buses A through G).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AudioBus {
    Master,
    BusA,
    BusB,
    BusC,
    BusD,
    BusE,
    BusF,
    BusG,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn master_bus_differs_from_aux() {
        assert_ne!(AudioBus::Master, AudioBus::BusA);
    }
}
