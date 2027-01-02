//! Shared input/bus editor and broadcast monitoring controls.
#![forbid(unsafe_code)]
use crate::{
    app::StudioApp,
    i18n::{decimal, format, tr},
    palette::{
        BG_CANVAS, BORDER_FOCUS, BORDER_SUBTLE, METER_GREEN, METER_RED, METER_YELLOW, TEXT_PRIMARY,
        TEXT_SECONDARY,
    },
};
use egui::{Color32, Rect, Sense, Stroke, Ui, pos2, vec2};
use openmix_core::{
    AudioBusId, AudioDspConfig, AudioDspPresetKind as Preset, AudioDuckEndpoint as Endpoint,
    AudioMeterFrame, AutoDuckRule, CoreCommand as C, CoreEqBandKind as Kind, CoreHpfSlope,
    LoudnessStandard as Standard, LoudnessTargetConfig as Target, MAX_DUCK_RULES,
    StereoMeterReading, StudioSnapshot,
};
use openmix_i18n::Message as M;

fn reading(frame: &AudioMeterFrame, endpoint: Endpoint) -> StereoMeterReading {
    match endpoint {
        Endpoint::Input(id) => frame.inputs.get(&id).copied().unwrap_or_default(),
        Endpoint::Bus(bus) => frame.buses[bus.index()],
    }
}
fn db(value: f32) -> String {
    format(M::DesktopDecibels, &[("value", &decimal(value, 1))])
}
fn reduction(ui: &mut Ui, label: M, value: f32) {
    ui.horizontal(|ui| {
        ui.label(tr(label));
        ui.add(
            egui::ProgressBar::new((-value / 36.0).clamp(0.0, 1.0))
                .desired_width(ui.available_width().min(200.0))
                .fill(METER_YELLOW)
                .text(db(value)),
        );
    });
}
fn drag(ui: &mut Ui, label: M, v: &mut f32, min: f32, max: f32) {
    ui.horizontal(|ui| {
        ui.label(tr(label));
        ui.add(
            egui::DragValue::new(v)
                .range(min..=max)
                .speed(if max >= 500.0 { 1.0 } else { 0.1 }),
        );
    });
}
impl StudioApp {
    pub(super) fn dsp_editor(
        &mut self,
        ui: &mut Ui,
        endpoint: Endpoint,
        original: AudioDspConfig,
        rate: u32,
    ) {
        ui.separator();
        let mut choice = None;
        ui.horizontal_wrapped(|ui| {
            for (preset, label) in [
                (Preset::Flat, M::DspFlat),
                (Preset::BroadcastVoice, M::DspVoice),
                (Preset::PodcastVocal, M::DspPodcast),
                (Preset::MusicBed, M::DspMusic),
                (Preset::MasterEbuR128, M::DspEbu),
                (Preset::MasterStreaming14, M::DspStream),
            ] {
                if ui.button(tr(label)).clicked() {
                    choice = Some(preset);
                }
            }
        });
        if let Some(preset) = choice {
            self.core(match endpoint {
                Endpoint::Input(id) => C::ApplyInputAudioDspPreset { id, preset },
                Endpoint::Bus(bus) => C::ApplyBusAudioDspPreset { bus, preset },
            });
            return;
        }
        let meter = reading(&self.backend.meters(), endpoint);
        reduction(ui, M::DspReduction, meter.gain_reduction_db);
        reduction(ui, M::DspAttenuation, meter.duck_reduction_db);
        let mut d = original;
        d.pro.eq_bands = original.effective_eq_bands();
        ui.horizontal_wrapped(|ui| {
            ui.checkbox(&mut d.hpf_enabled, tr(M::DspHpf));
            drag(ui, M::DspFrequency, &mut d.hpf_freq_hz, 20.0, 500.0);
            ui.selectable_value(
                &mut d.pro.hpf_slope,
                CoreHpfSlope::Db12PerOct,
                tr(M::DspSlope12),
            );
            ui.selectable_value(
                &mut d.pro.hpf_slope,
                CoreHpfSlope::Db24PerOct,
                tr(M::DspSlope24),
            );
        });
        ui.checkbox(&mut d.eq_enabled, tr(M::PanelSettingsEqualizer));
        curve(ui, &mut d, rate);
        bands(ui, &mut d);
        dynamics(ui, &mut d);
        [d.eq_low_gain_db, d.eq_mid_gain_db, d.eq_high_gain_db] =
            [0, 2, 4].map(|i| d.pro.eq_bands[i].gain_db);
        d.normalize_eq_sync(None);
        if d != original && d.validate().is_ok() {
            self.core(match endpoint {
                Endpoint::Input(id) => C::SetInputAudioDsp { id, dsp: d },
                Endpoint::Bus(bus) => C::SetBusDsp { bus, dsp: d },
            });
        }
    }
}
fn curve(ui: &mut Ui, d: &mut AudioDspConfig, rate: u32) {
    let (outer, response) =
        ui.allocate_exact_size(vec2(ui.available_width(), 175.0), Sense::hover());
    response.on_hover_text(tr(M::DspEqHint));
    let painter = ui.painter_at(outer);
    painter.rect_filled(outer, 4.0, BG_CANVAS);
    let area = outer.shrink2(vec2(23.0, 18.0));
    let x = |hz: f32| area.left() + area.width() * (hz / 20.0).log10() / 3.0;
    let y = |db: f32| area.center().y - db.clamp(-18.0, 18.0) * area.height() / 36.0;
    for hz in [20.0, 100.0, 500.0, 1000.0, 5000.0, 20000.0] {
        let px = x(hz);
        painter.vline(px, area.y_range(), Stroke::new(1.0, BORDER_SUBTLE));
        painter.text(
            pos2(px, area.bottom() + 3.0),
            egui::Align2::CENTER_TOP,
            decimal(hz, 0),
            egui::FontId::monospace(10.0),
            TEXT_SECONDARY,
        );
    }
    for gain in [-18.0, -9.0, 0.0, 9.0, 18.0] {
        painter.hline(
            area.x_range(),
            y(gain),
            Stroke::new(
                1.0,
                if gain == 0.0 {
                    TEXT_SECONDARY
                } else {
                    BORDER_SUBTLE
                },
            ),
        );
        painter.text(
            pos2(area.left() - 2.0, y(gain)),
            egui::Align2::RIGHT_CENTER,
            decimal(gain, 0),
            egui::FontId::monospace(10.0),
            TEXT_SECONDARY,
        );
    }
    let points = (0..=200_u16)
        .map(|i| {
            let hz = 20.0 * 1000.0_f32.powf(f32::from(i) / 200.0);
            pos2(x(hz), y(openmix_audio::eq_response_db(d, rate, hz)))
        })
        .collect();
    painter.add(egui::Shape::line(points, Stroke::new(2.0, METER_GREEN)));
    for (i, b) in d.pro.eq_bands.iter_mut().enumerate() {
        let center = pos2(x(b.freq_hz), y(b.gain_db));
        let response = ui.interact(
            Rect::from_center_size(center, vec2(20.0, 20.0)),
            ui.scope_id().with(("eq", i)),
            Sense::drag(),
        );
        if response.dragged()
            && area.width() > 0.0
            && area.height() > 0.0
            && let Some(pos) = response.interact_pointer_pos()
        {
            let (lo, hi, _, _) = b.kind.limits();
            b.freq_hz =
                (20.0 * 1000.0_f32.powf((pos.x - area.left()) / area.width())).clamp(lo, hi);
            b.gain_db = ((area.center().y - pos.y) * 36.0 / area.height()).clamp(-18.0, 18.0);
            d.eq_enabled = true;
            b.enabled = true;
        }
        painter.circle_filled(
            center,
            8.0,
            if b.enabled && d.eq_enabled {
                BORDER_FOCUS
            } else {
                BORDER_SUBTLE
            },
        );
        painter.text(
            center,
            egui::Align2::CENTER_CENTER,
            (i + 1).to_string(),
            egui::FontId::monospace(11.0),
            TEXT_PRIMARY,
        );
    }
}

fn kind_label(k: Kind) -> M {
    match k {
        Kind::LowShelf => M::DspLow,
        Kind::Peaking => M::DspBell,
        Kind::HighShelf => M::DspHigh,
    }
}
fn bands(ui: &mut Ui, d: &mut AudioDspConfig) {
    egui::ScrollArea::horizontal()
        .id_salt("band table")
        .show(ui, |ui| {
            egui::Grid::new("bands").striped(true).show(ui, |ui| {
                for label in [
                    M::DspOn,
                    M::DspKind,
                    M::DspFrequency,
                    M::DspQ,
                    M::PanelSettingsGainDb,
                ] {
                    ui.label(tr(label));
                }
                ui.end_row();
                for (i, b) in d.pro.eq_bands.iter_mut().enumerate() {
                    ui.checkbox(&mut b.enabled, (i + 1).to_string());
                    egui::ComboBox::from_id_salt(("kind", i))
                        .selected_text(tr(kind_label(b.kind)))
                        .show_ui(ui, |ui| {
                            for k in [Kind::LowShelf, Kind::Peaking, Kind::HighShelf] {
                                ui.selectable_value(&mut b.kind, k, tr(kind_label(k)));
                            }
                        });
                    let (lo, hi, qlo, qhi) = b.kind.limits();
                    b.freq_hz = b.freq_hz.clamp(lo, hi);
                    b.q = b.q.clamp(qlo, qhi);
                    ui.add(egui::DragValue::new(&mut b.freq_hz).range(lo..=hi));
                    ui.add(egui::DragValue::new(&mut b.q).range(qlo..=qhi).speed(0.01));
                    ui.add(
                        egui::DragValue::new(&mut b.gain_db)
                            .range(-18.0..=18.0)
                            .speed(0.1),
                    );
                    ui.end_row();
                }
            });
        });
}
fn dynamics(ui: &mut Ui, d: &mut AudioDspConfig) {
    let p = &mut d.pro;
    let de = &mut p.deesser;
    ui.separator();
    ui.checkbox(&mut de.enabled, tr(M::DspDeEsser));
    ui.horizontal_wrapped(|ui| {
        drag(ui, M::DspFrequency, &mut de.freq_hz, 3000.0, 12000.0);
        drag(ui, M::DspQ, &mut de.q, 0.5, 8.0);
        drag(ui, M::DspThreshold, &mut de.threshold_db, -60.0, 0.0);
        drag(ui, M::DspMax, &mut de.max_reduction_db, 0.0, 24.0);
        drag(ui, M::DspAttack, &mut de.attack_ms, 0.2, 20.0);
        drag(ui, M::DspRelease, &mut de.release_ms, 10.0, 300.0);
    });
    ui.separator();
    ui.checkbox(&mut d.gate_enabled, tr(M::PanelSettingsGate));
    ui.horizontal_wrapped(|ui| {
        drag(ui, M::DspThreshold, &mut d.gate_threshold_db, -80.0, 0.0);
        drag(ui, M::DspHysteresis, &mut p.gate_hysteresis_db, 0.0, 12.0);
        drag(ui, M::DspRange, &mut p.gate_range_db, -80.0, 0.0);
        drag(ui, M::DspAttack, &mut p.gate_attack_ms, 0.1, 50.0);
        drag(ui, M::DspHold, &mut p.gate_hold_ms, 0.0, 1000.0);
        drag(ui, M::DspRelease, &mut p.gate_release_ms, 5.0, 2000.0);
    });
    ui.separator();
    ui.checkbox(&mut d.comp_enabled, tr(M::PanelSettingsCompressor));
    ui.horizontal_wrapped(|ui| {
        drag(ui, M::DspThreshold, &mut d.comp_threshold_db, -60.0, 0.0);
        drag(
            ui,
            M::PanelSettingsCompressorRatio,
            &mut d.comp_ratio,
            1.0,
            20.0,
        );
        drag(ui, M::DspKnee, &mut p.comp_knee_db, 0.0, 24.0);
        drag(ui, M::DspAttack, &mut p.comp_attack_ms, 0.1, 200.0);
        drag(ui, M::DspRelease, &mut p.comp_release_ms, 10.0, 2000.0);
        drag(ui, M::DspMakeup, &mut p.comp_makeup_db, -12.0, 24.0);
        ui.checkbox(&mut p.comp_auto_makeup, tr(M::DspAutoMakeup));
    });
    ui.separator();
    ui.checkbox(&mut d.limiter_enabled, tr(M::PanelSettingsLimiter));
    ui.horizontal_wrapped(|ui| {
        drag(ui, M::DspCeiling, &mut d.limiter_ceiling_db, -12.0, 0.0);
        drag(ui, M::DspLookahead, &mut p.limiter_lookahead_ms, 1.0, 10.0);
        drag(ui, M::DspRelease, &mut p.limiter_release_ms, 10.0, 500.0);
        ui.checkbox(&mut p.limiter_true_peak, tr(M::DspTruePeak));
    });
}

pub(crate) fn lufs_color(value: f32, target: Target) -> Color32 {
    if !value.is_finite() || value <= -70.0 {
        return TEXT_SECONDARY;
    }
    let delta = value - target.target_lufs;
    if delta.abs() <= target.tolerance_lu {
        METER_GREEN
    } else if delta > 0.0 {
        METER_RED
    } else {
        METER_YELLOW
    }
}

pub(crate) fn true_peak_color(value: f32, target: Target) -> Color32 {
    if !value.is_finite() || value <= -70.0 {
        return TEXT_SECONDARY;
    }
    if value > target.true_peak_ceiling_dbtp {
        METER_RED
    } else {
        METER_GREEN
    }
}
fn loudness(ui: &mut Ui, target: &mut Target, meters: &AudioMeterFrame) -> bool {
    ui.heading(tr(M::DspLoudness));
    ui.horizontal_wrapped(|ui| {
        for (s, label) in [
            (Standard::EbuR128, M::DspEbuStandard),
            (Standard::AtscA85, M::DspAtscStandard),
            (Standard::Streaming14, M::DspStreamStandard),
            (Standard::Podcast16, M::DspPodcastStandard),
            (Standard::Custom, M::DspCustom),
        ] {
            if ui
                .selectable_label(target.standard == s, tr(label))
                .clicked()
            {
                if s == Standard::Custom {
                    target.standard = s;
                } else {
                    *target = Target::for_standard(s);
                }
            }
        }
    });
    ui.add_enabled_ui(target.standard == Standard::Custom, |ui| {
        ui.horizontal_wrapped(|ui| {
            drag(ui, M::DspTargetLufs, &mut target.target_lufs, -36.0, -6.0);
            drag(
                ui,
                M::DspCeiling,
                &mut target.true_peak_ceiling_dbtp,
                -6.0,
                0.0,
            );
            drag(ui, M::DspTolerance, &mut target.tolerance_lu, 0.2, 6.0);
        });
    });
    let l = meters.master_loudness;
    ui.horizontal_wrapped(|ui| {
        for (label, value) in [
            (M::DspMomentary, l.momentary_lufs),
            (M::DspShort, l.short_term_lufs),
            (M::DspIntegrated, l.integrated_lufs),
        ] {
            ui.colored_label(
                lufs_color(value, *target),
                format!("{} {} {}", tr(label), decimal(value, 1), tr(M::DspLufs)),
            );
        }
        let color = true_peak_color(l.true_peak_dbtp, *target);
        ui.colored_label(
            color,
            format!(
                "{} {} {}",
                tr(M::DspPeak),
                decimal(l.true_peak_dbtp, 1),
                tr(M::DspDbtp)
            ),
        );
        ui.button(tr(M::DspReset)).clicked()
    })
    .inner
}

fn endpoint_name(snapshot: &StudioSnapshot, e: Endpoint) -> String {
    match e {
        Endpoint::Input(id) => snapshot.input_by_id(id).map_or_else(String::new, |input| {
            format!("#{} {}", input.slot.get(), input.title)
        }),
        Endpoint::Bus(bus) => {
            let name = &snapshot.audio.bus(bus).name;
            if name == bus.default_name() {
                crate::mixer::bus_name(bus)
            } else {
                name.clone()
            }
        }
    }
}
fn endpoint(
    ui: &mut Ui,
    snapshot: &StudioSnapshot,
    label: M,
    value: &mut Endpoint,
    other: Endpoint,
) {
    ui.label(tr(label));
    egui::ComboBox::from_id_salt(label)
        .selected_text(endpoint_name(snapshot, *value))
        .show_ui(ui, |ui| {
            for e in AudioBusId::ALL.map(Endpoint::Bus).into_iter().chain(
                snapshot
                    .inputs
                    .iter()
                    .map(|input| Endpoint::Input(input.id)),
            ) {
                if e != other {
                    ui.selectable_value(value, e, endpoint_name(snapshot, e));
                }
            }
        });
}
fn rule_editor(
    ui: &mut Ui,
    snapshot: &StudioSnapshot,
    rule: &mut AutoDuckRule,
    meters: &AudioMeterFrame,
) -> bool {
    let remove = ui
        .horizontal_wrapped(|ui| {
            ui.checkbox(&mut rule.enabled, tr(M::DspOn));
            ui.label(tr(M::DspRuleName));
            ui.add(
                egui::TextEdit::singleline(&mut rule.name)
                    .char_limit(64)
                    .desired_width(165.0),
            );
            ui.button(tr(M::DspRemove)).clicked()
        })
        .inner;
    ui.horizontal_wrapped(|ui| {
        endpoint(ui, snapshot, M::DspSource, &mut rule.source, rule.target);
        endpoint(ui, snapshot, M::DspTarget, &mut rule.target, rule.source);
    });
    ui.horizontal_wrapped(|ui| {
        drag(ui, M::DspThreshold, &mut rule.threshold_db, -70.0, -6.0);
        drag(ui, M::DspAmount, &mut rule.duck_amount_db, -36.0, -1.0);
        drag(ui, M::DspAttack, &mut rule.attack_ms, 1.0, 500.0);
        drag(ui, M::DspHold, &mut rule.hold_ms, 0.0, 3000.0);
        drag(ui, M::DspRelease, &mut rule.release_ms, 20.0, 5000.0);
    });
    reduction(
        ui,
        M::DspAttenuation,
        reading(meters, rule.target).duck_reduction_db,
    );
    remove
}
impl StudioApp {
    pub(super) fn ducking_panel(&mut self, ui: &mut Ui, snapshot: &StudioSnapshot) {
        let meters = self.backend.meters();
        let mut target = snapshot.audio.loudness_target;
        if loudness(ui, &mut target, &meters) {
            self.audio(openmix_audio::AudioCommand::ResetLoudness);
        }
        if target != snapshot.audio.loudness_target && target.validate().is_ok() {
            self.core(C::SetLoudnessTarget { target });
        }
        ui.separator();
        let mut config = snapshot.audio.ducking.clone();
        ui.horizontal_wrapped(|ui| {
            ui.checkbox(&mut config.enabled, tr(M::DspDucking));
            if ui
                .add_enabled(
                    config.rules.len() < MAX_DUCK_RULES,
                    egui::Button::new(tr(M::DspAdd)),
                )
                .clicked()
            {
                let source = snapshot
                    .inputs
                    .iter()
                    .find(|i| i.audio.has_audio)
                    .map_or(Endpoint::Bus(AudioBusId::BusA), |i| Endpoint::Input(i.id));
                let mut rule = AutoDuckRule::new(source, Endpoint::Bus(AudioBusId::Master));
                rule.enabled = false;
                config.rules.push(rule);
            }
        });
        config.rules.retain_mut(|r| {
            !ui.push_id(r.id, |ui| {
                ui.group(|ui| rule_editor(ui, snapshot, r, &meters)).inner
            })
            .inner
        });
        if config != snapshot.audio.ducking && config.validate().is_ok() {
            if config.rules == snapshot.audio.ducking.rules {
                self.core(C::SetAudioDuckingEnabled {
                    enabled: config.enabled,
                });
            } else {
                self.core(C::SetAudioDuckingConfig { config });
            }
        }
    }
}
