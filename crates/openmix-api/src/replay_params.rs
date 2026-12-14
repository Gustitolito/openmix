use openmix_core::{MAX_REPLAY_BANKS, MAX_REPLAY_CAMERAS, ReplayChannel};

use crate::ApiError;

pub(crate) fn bank_index(number: u8) -> Result<u8, ApiError> {
    index(number, MAX_REPLAY_BANKS).ok_or_else(|| ApiError::range("bank", "expected 1..=8"))
}

pub(crate) fn camera_index(number: u8) -> Result<u8, ApiError> {
    index(number, MAX_REPLAY_CAMERAS).ok_or_else(|| ApiError::range("camera", "expected 1..=4"))
}

fn index(number: u8, count: usize) -> Option<u8> {
    number.checked_sub(1).filter(|&i| usize::from(i) < count)
}

pub(crate) fn channel_value(raw: &str) -> Result<ReplayChannel, ApiError> {
    ReplayChannel::ALL
        .into_iter()
        .find(|channel| channel.label().eq_ignore_ascii_case(raw))
        .ok_or_else(|| ApiError::invalid("channel", "expected A or B"))
}
