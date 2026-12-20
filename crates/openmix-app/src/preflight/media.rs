use std::{
    fs::{self, File},
    io::{self, Read as _},
    path::{Component, Path, PathBuf, Prefix},
    sync::atomic::{AtomicBool, Ordering},
};

use openmix_core::{
    FrameRate, InputRecord, InputSourceConfig, StudioSnapshot,
    preflight::{CheckCode as C, CheckTarget, MediaField, MediaTarget, RelinkEdit},
};
use openmix_video::{
    FfmpegCliBackend,
    preflight::{LocalMediaProbe, LocalProbe},
};

const MAX_DIRECTORY_ENTRIES: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Video,
    Playlist,
    Audio,
    Image,
    Sequence,
    Template,
    TitleImage,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ProbeResult {
    pub code: C,
    pub duration_ms: Option<u64>,
}

impl ProbeResult {
    const fn status(code: C) -> Self {
        Self {
            code,
            duration_ms: None,
        }
    }
}

#[derive(Debug)]
pub(super) struct Asset {
    pub target: Option<MediaTarget>,
    pub category: CheckTarget,
    pub path: PathBuf,
    pub kind: Kind,
    pub item: openmix_core::InputId,
    pub channel: Option<u32>,
    sequence_fps: Option<FrameRate>,
    template_root: Option<PathBuf>,
    binding_error: bool,
}

impl Asset {
    fn new(
        input: &InputRecord,
        field: MediaField,
        path: impl Into<PathBuf>,
        kind: Kind,
        category: CheckTarget,
    ) -> Self {
        Self {
            target: Some(MediaTarget {
                input: input.id,
                field,
            }),
            category,
            path: path.into(),
            kind,
            item: input.id,
            channel: None,
            sequence_fps: None,
            template_root: None,
            binding_error: false,
        }
    }
}

pub(super) fn assets(snapshot: &StudioSnapshot, stop: &AtomicBool) -> Vec<Asset> {
    let mut result = Vec::new();
    for input in &snapshot.inputs {
        if result.len() > super::MAX_ASSETS {
            stop.store(true, Ordering::Relaxed);
        }
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let (path, kind, sequence_fps) = match &input.source {
            InputSourceConfig::VideoFile { path } => (path, Kind::Video, None),
            InputSourceConfig::Image { path } => (path, Kind::Image, None),
            InputSourceConfig::ImageSequence { directory, fps } => {
                (directory, Kind::Sequence, Some(*fps))
            }
            InputSourceConfig::AudioFile { path } => (path, Kind::Audio, None),
            InputSourceConfig::Title { template_path } => {
                title_assets(input, template_path, &mut result);
                continue;
            }
            InputSourceConfig::Playlist { items, .. } => {
                if items.len() > super::MAX_ASSETS.saturating_sub(result.len()) {
                    stop.store(true, Ordering::Relaxed);
                    break;
                }
                for (index, entry) in items.iter().enumerate() {
                    let mut asset = Asset::new(
                        input,
                        MediaField::PlaylistEntry(index),
                        &entry.path,
                        Kind::Playlist,
                        CheckTarget::PlaylistEntry,
                    );
                    asset.channel = u32::try_from(index + 1).ok();
                    result.push(asset);
                }
                continue;
            }
            _ => continue,
        };
        let mut asset = Asset::new(
            input,
            MediaField::Source,
            path,
            kind,
            CheckTarget::InputMedia,
        );
        asset.sequence_fps = sequence_fps;
        if let Some(stinger) = snapshot
            .transitions
            .stingers
            .iter()
            .position(|stinger| stinger.input_id == Some(input.id))
        {
            asset.category = CheckTarget::Stinger;
            asset.channel = u32::try_from(stinger + 1).ok();
        }
        result.push(asset);
    }
    if result.len() > super::MAX_ASSETS {
        stop.store(true, Ordering::Relaxed);
    }
    result
}

fn title_assets(input: &InputRecord, template: &str, assets: &mut Vec<Asset>) {
    let builtin = openmix_video::BUILTIN_TITLE_TEMPLATES
        .iter()
        .any(|item| item.id == template);
    if builtin {
        // The embedded templates do not have local image references.
        return;
    }
    let path = Path::new(template);
    let mut asset = Asset::new(
        input,
        MediaField::Source,
        template,
        Kind::Template,
        CheckTarget::TitleTemplate,
    );
    let images = local_path(path)
        .then(|| openmix_video::inspect_bound_title_images(path, &input.dynamic_fields).ok())
        .flatten();
    asset.binding_error = images.is_none();
    assets.push(asset);
    let mut seen = std::collections::BTreeSet::new();
    for (field, value) in images.unwrap_or_default() {
        if seen.insert((field.clone(), value.clone())) {
            append_title_image(input, field, &value, parent(path), assets);
        }
    }
}

fn append_title_image(
    input: &InputRecord,
    field: Option<String>,
    value: &str,
    root: &Path,
    assets: &mut Vec<Asset>,
) {
    let mut asset = Asset::new(
        input,
        MediaField::Source,
        value,
        Kind::TitleImage,
        CheckTarget::TitleImage,
    );
    let path = Path::new(value);
    if path.is_relative() && local_path(path) {
        asset.path = root.join(path);
        asset.template_root = Some(root.to_owned());
    } else if field
        .as_ref()
        .is_none_or(|name| !input.dynamic_fields.image.contains_key(name))
    {
        // Absolute template defaults are not permitted by title rendering.
        asset.template_root = Some(PathBuf::new());
    }
    asset.target = field.map(|name| MediaTarget {
        input: input.id,
        field: MediaField::TitleImage(name),
    });
    assets.push(asset);
}

fn parent(path: &Path) -> &Path {
    path.parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

pub(super) fn local_path(path: &Path) -> bool {
    let name = path.as_os_str().to_string_lossy();
    if let Some(Component::Prefix(prefix)) = path.components().next() {
        return matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_));
    }
    !name.is_empty() && !name.contains("://") && !name.starts_with("//") && !name.starts_with(r"\\")
}

pub(super) fn probe(
    asset: &Asset,
    backend: &FfmpegCliBackend,
    ffprobe: bool,
    stop: &AtomicBool,
) -> ProbeResult {
    if stop.load(Ordering::Relaxed) {
        return ProbeResult::status(C::MediaUnchecked);
    }
    if !local_path(&asset.path) {
        return ProbeResult::status(C::MediaUnsupported);
    }
    if let Some(root) = &asset.template_root {
        if root.as_os_str().is_empty() {
            return ProbeResult::status(C::MediaUnsupported);
        }
        if let (Ok(root), Ok(image)) = (root.canonicalize(), asset.path.canonicalize())
            && !image.starts_with(root)
        {
            return ProbeResult::status(C::MediaUnsupported);
        }
    }
    let result = probe_path(
        &asset.path,
        asset.kind,
        asset.sequence_fps,
        backend,
        ffprobe,
        stop,
    );
    if result.code == C::MediaReadable && asset.binding_error {
        return ProbeResult::status(C::MediaUnsupported);
    }
    result
}

pub(super) fn stale_trim_duration(
    snapshot: &StudioSnapshot,
    asset: &Asset,
    probed_duration_ms: Option<u64>,
) -> Option<u64> {
    if !matches!(
        asset.kind,
        Kind::Video | Kind::Audio | Kind::Sequence | Kind::Playlist
    ) {
        return None;
    }
    let input = snapshot.input_by_id(asset.item)?;
    let (view, snapshot_duration_ms) = match (&input.source, &asset.target) {
        (
            InputSourceConfig::Playlist { items, .. },
            Some(MediaTarget {
                field: MediaField::PlaylistEntry(index),
                ..
            }),
        ) => {
            let entry = items.get(*index)?;
            let duration = if input.playback.active_playlist_index == Some(*index)
                && input.playback.duration_ms > 0
            {
                input.playback.duration_ms
            } else {
                entry.duration_ms
            };
            (
                entry.trim_view(input.playback.mark_in_ms, input.playback.mark_out_ms),
                duration,
            )
        }
        (
            InputSourceConfig::VideoFile { .. }
            | InputSourceConfig::AudioFile { .. }
            | InputSourceConfig::ImageSequence { .. },
            Some(MediaTarget {
                field: MediaField::Source,
                ..
            }),
        ) => (input.playback.trim_view(), input.playback.duration_ms),
        _ => return None,
    };
    let duration_ms = probed_duration_ms
        .filter(|&ms| ms > 0)
        .or((snapshot_duration_ms > 0).then_some(snapshot_duration_ms))?;
    view.is_stale(duration_ms).then_some(duration_ms)
}

fn probe_path(
    path: &Path,
    kind: Kind,
    sequence_fps: Option<FrameRate>,
    backend: &FfmpegCliBackend,
    ffprobe: bool,
    stop: &AtomicBool,
) -> ProbeResult {
    if !local_path(path) {
        return ProbeResult::status(C::MediaUnsupported);
    }
    let metadata = match fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) => return ProbeResult::status(io_code(&error)),
    };
    if kind == Kind::Sequence {
        return sequence(path, sequence_fps, stop);
    }
    if !metadata.is_file() {
        return ProbeResult::status(C::MediaUnsupported);
    }
    if let Err(error) = File::open(path).and_then(|mut file| file.read(&mut [0])) {
        return ProbeResult::status(io_code(&error));
    }
    let result = match kind {
        Kind::Playlist if openmix_video::preflight::is_still(path) => {
            LocalMediaProbe::new(openmix_video::preflight::image_media(path, false), None)
        }
        Kind::Video | Kind::Audio | Kind::Playlist if ffprobe => {
            // Give FFprobe an absolute path so relative filenames cannot be parsed
            // as an input protocol. Reject symlinks that resolve off the local disk.
            let Ok(path) = path.canonicalize() else {
                return ProbeResult::status(C::MediaInaccessible);
            };
            if !local_path(&path) {
                return ProbeResult::status(C::MediaUnsupported);
            }
            let path = windows_path(path);
            if kind == Kind::Playlist {
                openmix_video::preflight::playlist_media_probe(backend, &path, stop)
            } else {
                openmix_video::preflight::local_media_probe(
                    backend,
                    &path,
                    kind == Kind::Audio,
                    stop,
                )
            }
        }
        Kind::Video | Kind::Audio | Kind::Playlist => {
            LocalMediaProbe::new(LocalProbe::Unknown, None)
        }
        Kind::Image | Kind::TitleImage => {
            if kind == Kind::TitleImage && metadata.len() > 16 * 1024 * 1024 {
                return ProbeResult::status(C::MediaUnsupported);
            }
            LocalMediaProbe::new(
                openmix_video::preflight::image_media(path, kind == Kind::TitleImage),
                None,
            )
        }
        Kind::Template if openmix_video::inspect_local_title_images(path).is_ok() => {
            LocalMediaProbe::new(LocalProbe::Readable, None)
        }
        Kind::Template => LocalMediaProbe::new(LocalProbe::Unsupported, None),
        Kind::Sequence => unreachable!(),
    };
    match result.status {
        LocalProbe::Readable => ProbeResult {
            code: C::MediaReadable,
            duration_ms: result.duration_ms,
        },
        LocalProbe::Unsupported => ProbeResult::status(C::MediaUnsupported),
        LocalProbe::Unknown => ProbeResult::status(C::MediaUnchecked),
    }
}

fn sequence(path: &Path, fps: Option<FrameRate>, stop: &AtomicBool) -> ProbeResult {
    let entries = match fs::read_dir(path) {
        Ok(entries) => entries,
        Err(error) => return ProbeResult::status(io_code(&error)),
    };
    let mut frames = 0_usize;
    for (index, entry) in entries.enumerate() {
        if stop.load(Ordering::Relaxed) || index >= MAX_DIRECTORY_ENTRIES {
            return ProbeResult::status(C::MediaUnchecked);
        }
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => return ProbeResult::status(io_code(&error)),
        };
        let path = entry.path();
        if openmix_video::preflight::is_still(&path) {
            let metadata = match fs::metadata(&path) {
                Ok(metadata) => metadata,
                Err(error) => return ProbeResult::status(io_code(&error)),
            };
            if !metadata.is_file() {
                continue;
            }
            if let Err(error) = File::open(&path).and_then(|mut file| file.read(&mut [0])) {
                return ProbeResult::status(io_code(&error));
            }
            if !matches!(
                openmix_video::preflight::image_media(&path, false),
                LocalProbe::Readable
            ) {
                return ProbeResult::status(C::MediaUnsupported);
            }
            frames += 1;
        }
    }
    if frames > 0 {
        let duration_ms = fps
            .filter(|rate| rate.is_valid())
            .map(|rate| {
                let ms =
                    (frames as u128 * 1_000 * u128::from(rate.den)).div_ceil(u128::from(rate.num));
                u64::try_from(ms).unwrap_or(u64::MAX)
            })
            .filter(|&ms| ms > 0);
        ProbeResult {
            code: C::MediaReadable,
            duration_ms,
        }
    } else {
        ProbeResult::status(C::MediaUnsupported)
    }
}

fn io_code(error: &io::Error) -> C {
    if error.kind() == io::ErrorKind::NotFound {
        C::MediaMissing
    } else {
        C::MediaInaccessible
    }
}

pub(super) fn validate_replacement(
    snapshot: &StudioSnapshot,
    asset: &Asset,
    replacement: &Path,
    backend: &FfmpegCliBackend,
    stop: &AtomicBool,
) -> Option<RelinkEdit> {
    if !local_path(replacement) {
        return None;
    }
    let path = replacement.canonicalize().ok()?;
    let path = windows_path(path);
    if probe_path(&path, asset.kind, asset.sequence_fps, backend, true, stop).code
        != C::MediaReadable
    {
        return None;
    }
    let target = asset.target.clone()?;
    let record = snapshot
        .inputs
        .iter()
        .find(|input| input.id == target.input)?;
    let expected_override = if let MediaField::TitleImage(name) = &target.field {
        record.dynamic_fields.image.get(name).cloned()
    } else {
        None
    };
    Some(RelinkEdit {
        target,
        expected_input: record.clone(),
        expected_override,
        replacement: path.to_str()?.to_owned(),
    })
}

// Check the resulting template and its effective image references as a unit,
// including any image overrides supplied in the same folder selection.
pub(super) fn validate_templates(
    edits: &[RelinkEdit],
    backend: &FfmpegCliBackend,
    stop: &AtomicBool,
) -> bool {
    let mut titles = std::collections::BTreeMap::new();
    for edit in edits {
        if edit.target.field == MediaField::Source
            && matches!(edit.expected_input.source, InputSourceConfig::Title { .. })
        {
            let mut record = edit.expected_input.as_ref().clone();
            record.source = InputSourceConfig::Title {
                template_path: edit.replacement.clone(),
            };
            titles.insert(edit.target.input, record);
        }
    }
    for edit in edits {
        if let MediaField::TitleImage(field) = &edit.target.field
            && let Some(record) = titles.get_mut(&edit.target.input)
        {
            record
                .dynamic_fields
                .image
                .insert(field.clone(), edit.replacement.clone());
        }
    }
    titles.values().all(|record| {
        let InputSourceConfig::Title { template_path } = &record.source else {
            return false;
        };
        let mut dependencies = Vec::new();
        title_assets(record, template_path, &mut dependencies);
        !dependencies.is_empty()
            && dependencies
                .iter()
                .all(|asset| probe(asset, backend, false, stop).code == C::MediaReadable)
    })
}

fn windows_path(path: PathBuf) -> PathBuf {
    // Keep the canonical drive path, but FFmpeg interprets Win32's verbatim
    // prefix differently from std's filesystem APIs.
    if cfg!(windows)
        && let Some(path) = path.to_str().and_then(|path| path.strip_prefix(r"\\?\"))
    {
        return PathBuf::from(path);
    }
    path
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_inaccessible_and_unsupported_media_are_distinct() {
        let directory = tempfile::tempdir().unwrap();
        let backend = FfmpegCliBackend::new(openmix_video::FfmpegPaths::default());
        let stop = AtomicBool::new(false);
        assert_eq!(
            probe_path(
                &directory.path().join("missing.png"),
                Kind::Image,
                None,
                &backend,
                false,
                &stop
            )
            .code,
            C::MediaMissing
        );
        assert_eq!(
            probe_path(directory.path(), Kind::Image, None, &backend, false, &stop).code,
            C::MediaUnsupported
        );
        assert_eq!(
            io_code(&io::Error::from(io::ErrorKind::PermissionDenied)),
            C::MediaInaccessible
        );
        let malformed = directory.path().join("malformed.png");
        fs::write(&malformed, b"not a PNG").unwrap();
        assert_eq!(
            probe_path(&malformed, Kind::Playlist, None, &backend, false, &stop).code,
            C::MediaUnsupported
        );
        assert_eq!(
            probe_path(&malformed, Kind::Image, None, &backend, false, &stop).code,
            C::MediaUnsupported
        );
    }

    #[test]
    fn stale_trim_duration_uses_probed_or_fallback_duration_and_playlist_inheritance() {
        use openmix_core::{
            CoreCommand, InputCategory, InputId, PlaylistEntry, ProductionSettings, SkipSegment,
            StudioEngine,
        };

        let mut engine = StudioEngine::new(ProductionSettings::default());
        let video_id = InputId::new();
        engine
            .apply(CoreCommand::AddInput {
                id: Some(video_id),
                title: "Clip".into(),
                short_title: None,
                category: InputCategory::None,
                source: InputSourceConfig::VideoFile {
                    path: "clip.mp4".into(),
                },
                insert_at: None,
                auto_assign_bus: false,
            })
            .unwrap();
        engine
            .apply(CoreCommand::SetInputTrim {
                input: video_id,
                entry: None,
                mark_in_ms: Some(1_000),
                mark_out_ms: Some(5_000),
                skip_segments: vec![SkipSegment {
                    start_ms: 2_000,
                    end_ms: 3_000,
                    label: None,
                }],
                cues: Vec::new(),
            })
            .unwrap();

        let playlist_id = InputId::new();
        let mut entry_a = PlaylistEntry::new("a.bmp", "Entry A", 2_000);
        entry_a.mark_out_ms = Some(1_500);
        let entry_b = PlaylistEntry::new("b.bmp", "Entry B", 3_000);
        engine
            .apply(CoreCommand::AddInput {
                id: Some(playlist_id),
                title: "Playlist".into(),
                short_title: None,
                category: InputCategory::None,
                source: InputSourceConfig::Playlist {
                    items: vec![entry_a, entry_b],
                    shuffle: false,
                },
                insert_at: None,
                auto_assign_bus: false,
            })
            .unwrap();
        engine
            .apply(CoreCommand::SetInputMarkPoints {
                id: playlist_id,
                mark_in_ms: None,
                mark_out_ms: Some(4_000),
            })
            .unwrap();

        let snapshot = engine.snapshot();
        let found = assets(&snapshot, &AtomicBool::new(false));
        assert_eq!(found.len(), 3);
        // Video asset: probed shorter duration triggers stale warning; valid duration does not.
        assert_eq!(
            stale_trim_duration(&snapshot, &found[0], Some(3_000)),
            Some(3_000)
        );
        assert_eq!(stale_trim_duration(&snapshot, &found[0], Some(5_000)), None);
        // Entry A has explicit mark_out_ms = 1_500 <= duration 2_000 -> not stale.
        assert_eq!(stale_trim_duration(&snapshot, &found[1], None), None);
        // Entry B inherits input mark_out_ms = 4_000 > entry duration 3_000 -> stale.
        assert_eq!(stale_trim_duration(&snapshot, &found[2], None), Some(3_000));
    }
}

#[cfg(test)]
mod title_tests {
    use super::*;
    use openmix_core::{CoreCommand, InputCategory, InputId, ProductionSettings, StudioEngine};
    use std::sync::Arc;

    #[test]
    fn title_text_edits_invalidate_checks_and_missing_replacement_images_abort() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("candidate.svg");
        fs::write(&path, r#"<svg><image href="{{team}}.png"/></svg>"#).unwrap();
        let id = InputId::new();
        let mut engine = StudioEngine::new(ProductionSettings::default());
        engine
            .apply(CoreCommand::AddInput {
                id: Some(id),
                title: "Score".into(),
                short_title: None,
                category: InputCategory::Blue,
                source: InputSourceConfig::Title {
                    template_path: "lost.svg".into(),
                },
                insert_at: None,
                auto_assign_bus: false,
            })
            .unwrap();
        let mut snapshot = engine.snapshot();
        Arc::make_mut(&mut snapshot.inputs[0])
            .dynamic_fields
            .text
            .insert("team".into(), "away".into());
        assert!(super::super::inputs_changed(engine.state(), &snapshot));
        let edit = RelinkEdit {
            target: MediaTarget {
                input: id,
                field: MediaField::Source,
            },
            expected_input: snapshot.inputs[0].clone(),
            expected_override: None,
            replacement: path.to_str().unwrap().to_owned(),
        };
        let backend = FfmpegCliBackend::new(openmix_video::FfmpegPaths::default());
        let stop = AtomicBool::new(false);
        assert!(!validate_templates(
            std::slice::from_ref(&edit),
            &backend,
            &stop
        ));
        fs::write(&path, "<svg/>").unwrap();
        assert!(validate_templates(&[edit], &backend, &stop));
    }
}
