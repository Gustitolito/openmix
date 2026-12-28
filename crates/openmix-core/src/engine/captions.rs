use super::{Dispatch, StudioEngine, tx::Tx};
use crate::{CaptionCue, CaptionSttStatus, CoreCommand as C, CoreError, StudioEventKind as Event};

fn clean(text: &str, max: usize) -> String {
    let mut result = String::new();
    for ch in text.chars() {
        if ch.is_control() || ch.is_whitespace() {
            if !result.is_empty() && !result.ends_with(' ') {
                result.push(' ');
            }
        } else if result.len() + ch.len_utf8() <= max {
            result.push(ch);
        } else {
            break;
        }
    }
    result.truncate(result.trim_end().len());
    result
}
impl StudioEngine {
    pub(super) fn tick_captions(&mut self, tx: &mut Tx) {
        let state = &mut self.state.captions;
        let delay = state.config.clear_after_ms;
        if delay > 0
            && self
                .state
                .clock_us
                .saturating_sub(state.runtime.last_activity_clock_us)
                >= u64::from(delay) * 1000
            && state.clear()
        {
            tx.event(Event::CaptionsUpdated);
        }
    }
    pub(super) fn dispatch_captions(&mut self, cmd: C, tx: &mut Tx) -> Result<Dispatch, CoreError> {
        let config = match cmd {
            C::SetCaptionConfig { config } => config,
            C::SetCaptionsEnabled { enabled } => crate::CaptionConfig {
                enabled,
                ..self.state.captions.config.clone()
            },
            C::ClearCaptions => {
                if self.state.captions.clear() {
                    tx.event(Event::CaptionsUpdated);
                }
                return Ok(Dispatch::Handled);
            }
            C::ReportCaptionRuntimeStatus {
                mut stt_status,
                cea608_packets_emitted,
            } => {
                if let Some(CaptionSttStatus::Error(ref mut msg)) = stt_status {
                    *msg = if msg.contains("://") || msg.contains('@') || msg.contains('?') {
                        "STT unavailable".into()
                    } else {
                        clean(msg, 240)
                    };
                }
                let r = &mut self.state.captions.runtime;
                let count = cea608_packets_emitted.unwrap_or(r.cea608_packets_emitted);
                if count != r.cea608_packets_emitted
                    || stt_status
                        .as_ref()
                        .is_some_and(|status| status != &r.stt_status)
                {
                    r.cea608_packets_emitted = count;
                    if let Some(status) = stt_status {
                        r.stt_status = status;
                    }
                    tx.event(Event::CaptionsUpdated);
                }
                return Ok(Dispatch::Handled);
            }
            C::PushCaptionText {
                text,
                is_final,
                speaker,
            } => {
                let text = clean(&text, 512);
                if text.is_empty() {
                    return Ok(Dispatch::Handled);
                }
                let speaker = speaker.map(|s| clean(&s, 64)).filter(|s| !s.is_empty());
                let state = &mut self.state.captions;
                let r = &mut state.runtime;
                let cue_id = r.revision + 1;
                r.last_activity_clock_us = self.state.clock_us;
                r.interim_text = speaker
                    .as_ref()
                    .map_or_else(|| text.clone(), |s| clean(&format!("{s}: {text}"), 512));
                if is_final {
                    if r.recent_cues.len() >= 32 {
                        r.recent_cues.remove(0);
                    }
                    r.recent_cues.push(CaptionCue {
                        id: cue_id,
                        clock_us: self.state.clock_us,
                        speaker,
                        text,
                        is_final,
                    });
                }
                state.reflow();
                if is_final {
                    state
                        .runtime
                        .finalized_lines
                        .clone_from(&state.runtime.active_lines);
                    state.runtime.interim_text.clear();
                }
                tx.event(Event::CaptionCuePublished { cue_id, is_final });
                return Ok(Dispatch::Handled);
            }
            other => return Ok(Dispatch::Unhandled(other)),
        };
        config.validate(|id| self.require_input(id).map(|_| ()))?;
        if config != self.state.captions.config {
            self.state.captions.configure(config);
            tx.dirty();
            tx.event(Event::CaptionsUpdated);
        }
        Ok(Dispatch::Handled)
    }
}
