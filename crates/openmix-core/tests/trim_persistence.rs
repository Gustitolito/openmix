//! Per-entry trim, skip and cue persistence: JSON/TOML round-trips, legacy
//! defaults, validation and playlist mark precedence.

mod common;

use common::{add, apply, engine, id, video_source};
use openmix_core::{
    CoreCommand, CueId, CuePoint, InputSourceConfig, PlaylistEntry, PresetFormat, SkipSegment,
    StudioPreset, TrimPosition, deserialize_preset, serialize_preset,
};

const FORMATS: [PresetFormat; 2] = [PresetFormat::Json, PresetFormat::Toml];

fn skip(start_ms: u64, end_ms: u64, label: Option<&str>) -> SkipSegment {
    SkipSegment {
        start_ms,
        end_ms,
        label: label.map(str::to_owned),
    }
}

fn cue(n: u128, position_ms: u64) -> CuePoint {
    CuePoint {
        id: CueId(uuid_from(n)),
        label: format!("Chapter {n}"),
        position_ms,
    }
}

fn uuid_from(n: u128) -> uuid::Uuid {
    uuid::Uuid::from_u128(n)
}

fn base_preset() -> StudioPreset {
    let mut studio = engine();
    add(&mut studio, id(1), "Clip", video_source("clip.mp4"));
    add(
        &mut studio,
        id(2),
        "List",
        InputSourceConfig::Playlist {
            items: vec![
                PlaylistEntry::new("a.mp4", "A", 4_000),
                PlaylistEntry::new("b.mp4", "B", 6_000),
            ],
            shuffle: false,
        },
    );
    studio.export_preset("Trim", "")
}

fn edited_preset() -> StudioPreset {
    let mut preset = base_preset();
    let clip = &mut preset.inputs[0].playback;
    clip.mark_in_ms = Some(500);
    clip.mark_out_ms = Some(9_000);
    clip.skip_segments = vec![
        skip(1_000, 2_000, Some("dead air")),
        skip(2_000, 2_500, None),
    ];
    clip.cues = vec![cue(1, 600), cue(2, 3_000)];
    let InputSourceConfig::Playlist { items, .. } = &mut preset.inputs[1].source else {
        unreachable!()
    };
    items[1].mark_in_ms = Some(100);
    items[1].skip_segments = vec![skip(200, 300, None)];
    items[1].cues = vec![cue(3, 150)];
    preset
}

#[test]
fn preset_rejects_conflicting_inherited_playlist_marks() {
    let mut preset = base_preset();
    let playlist = &mut preset.inputs[1];
    playlist.playback.mark_in_ms = Some(1_000);
    let InputSourceConfig::Playlist { items, .. } = &mut playlist.source else {
        unreachable!()
    };
    items[0].mark_out_ms = Some(500);
    assert!(matches!(
        preset.validate(),
        Err(openmix_core::CoreError::InvalidParameter {
            field: "mark_out_ms",
            ..
        })
    ));
}

#[test]
fn edits_round_trip_in_json_and_toml_and_survive_load() {
    let preset = edited_preset();
    preset.validate().unwrap();
    for format in FORMATS {
        let text = serialize_preset(&preset, format).unwrap();
        let back = deserialize_preset(&text, format).unwrap();
        assert_eq!(back, preset, "{format:?}");
        assert_eq!(serialize_preset(&back, format).unwrap(), text);
    }
    let mut studio = engine();
    apply(
        &mut studio,
        CoreCommand::LoadPreset {
            preset: Box::new(preset.clone()),
        },
    );
    assert_eq!(studio.export_preset("Trim", ""), preset);
}

#[test]
fn legacy_presets_omit_and_default_the_new_fields() {
    let preset = base_preset();
    for format in FORMATS {
        let text = serialize_preset(&preset, format).unwrap();
        assert!(!text.contains("skip_segments") && !text.contains("cues"));
        let back = deserialize_preset(&text, format).unwrap();
        assert!(
            back.inputs[0].playback.skip_segments.is_empty(),
            "unexpected entries in {}",
            stringify!(back.inputs[0].playback.skip_segments)
        );
        assert!(
            back.inputs[0].playback.cues.is_empty(),
            "unexpected entries in {}",
            stringify!(back.inputs[0].playback.cues)
        );
        let InputSourceConfig::Playlist { items, .. } = &back.inputs[1].source else {
            unreachable!()
        };
        assert!(items.iter().all(|item| item.skip_segments.is_empty()
            && item.cues.is_empty()
            && item.mark_in_ms.is_none()));
    }
}

#[test]
fn invalid_edits_are_rejected_on_validation() {
    let mut overlapping = edited_preset();
    overlapping.inputs[0].playback.skip_segments =
        vec![skip(1_000, 2_000, None), skip(1_500, 2_500, None)];
    assert!(overlapping.validate().is_err());

    let mut no_playable = edited_preset();
    no_playable.inputs[0].playback.skip_segments = vec![skip(500, 9_000, None)];
    assert!(no_playable.validate().is_err());

    let mut bad_entry = edited_preset();
    let InputSourceConfig::Playlist { items, .. } = &mut bad_entry.inputs[1].source else {
        unreachable!()
    };
    items[0].mark_in_ms = Some(50);
    items[0].mark_out_ms = Some(50);
    assert!(bad_entry.validate().is_err());

    let mut unsorted_cues = edited_preset();
    unsorted_cues.inputs[0].playback.cues.reverse();
    assert!(unsorted_cues.validate().is_err());

    let mut wrong_kind = base_preset();
    let InputSourceConfig::Playlist { .. } = wrong_kind.inputs[1].source else {
        unreachable!()
    };
    wrong_kind.inputs[1].playback.cues = vec![cue(9, 10)];
    assert!(wrong_kind.validate().is_err());
}

#[test]
fn set_mark_points_rejects_marks_that_orphan_existing_skips() {
    let mut studio = engine();
    apply(
        &mut studio,
        CoreCommand::LoadPreset {
            preset: Box::new(edited_preset()),
        },
    );
    let clip = id(1);
    let rejected = CoreCommand::SetInputMarkPoints {
        id: clip,
        mark_in_ms: Some(500),
        mark_out_ms: Some(1_500),
    };
    assert!(studio.apply(rejected).is_err());
    apply(
        &mut studio,
        CoreCommand::SetInputMarkPoints {
            id: clip,
            mark_in_ms: Some(500),
            mark_out_ms: Some(20_000),
        },
    );
}

#[test]
fn playlist_entry_marks_govern_with_input_level_fallback() {
    let mut studio = engine();
    let mut preset = edited_preset();
    preset.inputs[1].playback.mark_out_ms = Some(5_000);
    apply(
        &mut studio,
        CoreCommand::LoadPreset {
            preset: Box::new(preset),
        },
    );
    let list = studio.state().input_by_id(id(2)).unwrap().clone();
    // Item 0 has no edits: input-level out point applies.
    let first = list.active_trim_view();
    assert_eq!(first.bounds(4_000), (0, 4_000));
    assert_eq!(first.bounds(0), (0, 5_000));
    // Item 1 overrides mark_in, keeps the fallback out, owns its skips and cues.
    apply(
        &mut studio,
        CoreCommand::SelectPlaylistItem {
            id: id(2),
            index: 1,
        },
    );
    let list = studio.state().input_by_id(id(2)).unwrap().clone();
    let second = list.active_trim_view();
    assert_eq!(second.bounds(6_000), (100, 5_000));
    assert_eq!(second.resolve(250, 6_000), TrimPosition::At(300));
    assert_eq!(second.cues.len(), 1);
}

#[test]
fn editing_one_entry_preserves_its_sibling_and_jumps_across_a_cut() {
    let mut studio = engine();
    let preset = base_preset();
    let input = preset.inputs[1].id;
    apply(
        &mut studio,
        CoreCommand::LoadPreset {
            preset: Box::new(preset),
        },
    );
    let point = cue(12, 300);
    apply(
        &mut studio,
        CoreCommand::SetInputTrim {
            input,
            entry: Some(1),
            mark_in_ms: Some(100),
            mark_out_ms: Some(800),
            skip_segments: vec![skip(250, 400, None)],
            cues: vec![point.clone()],
        },
    );
    assert!(studio.state().preset_dirty);
    assert_eq!(
        studio
            .state()
            .input_by_id(input)
            .unwrap()
            .playback
            .position_ms,
        0
    );
    apply(
        &mut studio,
        CoreCommand::SelectPlaylistItem {
            id: input,
            index: 1,
        },
    );
    assert_eq!(
        studio
            .state()
            .input_by_id(input)
            .unwrap()
            .playback
            .position_ms,
        100
    );
    apply(
        &mut studio,
        CoreCommand::JumpToCue {
            input,
            cue: point.id,
        },
    );
    assert_eq!(
        studio
            .state()
            .input_by_id(input)
            .unwrap()
            .playback
            .position_ms,
        400
    );
    apply(
        &mut studio,
        CoreCommand::SelectPlaylistItem {
            id: input,
            index: 0,
        },
    );
    assert!(
        studio
            .state()
            .input_by_id(input)
            .unwrap()
            .active_trim_view()
            .cues
            .is_empty(),
        "unexpected entries in {}",
        stringify!(
            studio
                .state()
                .input_by_id(input)
                .unwrap()
                .active_trim_view()
                .cues
        )
    );
}
