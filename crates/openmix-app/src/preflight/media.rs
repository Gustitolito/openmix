use std::{
    fs::{self, File},
    io::{self, Read as _},
    path::{Component, Path, PathBuf, Prefix},
    sync::atomic::{AtomicBool, Ordering},
};

use openmix_core::{
    InputRecord, InputSourceConfig, StudioSnapshot,
    preflight::{CheckCode as C, CheckTarget, MediaField, MediaTarget, RelinkEdit},
};
use openmix_video::{FfmpegCliBackend, preflight::LocalProbe};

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

#[derive(Debug)]
pub(super) struct Asset {
    pub target: Option<MediaTarget>,
    pub category: CheckTarget,
    pub path: PathBuf,
    pub kind: Kind,
    pub item: openmix_core::InputId,
    pub channel: Option<u32>,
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
        let (path, kind) = match &input.source {
            InputSourceConfig::VideoFile { path } => (path, Kind::Video),
            InputSourceConfig::Image { path } => (path, Kind::Image),
            InputSourceConfig::ImageSequence { directory, .. } => (directory, Kind::Sequence),
            InputSourceConfig::AudioFile { path } => (path, Kind::Audio),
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
) -> C {
    if stop.load(Ordering::Relaxed) {
        return C::MediaUnchecked;
    }
    if !local_path(&asset.path) {
        return C::MediaUnsupported;
    }
    if let Some(root) = &asset.template_root {
        if root.as_os_str().is_empty() {
            return C::MediaUnsupported;
        }
        if let (Ok(root), Ok(image)) = (root.canonicalize(), asset.path.canonicalize())
            && !image.starts_with(root)
        {
            return C::MediaUnsupported;
        }
    }
    let result = probe_path(&asset.path, asset.kind, backend, ffprobe, stop);
    if result == C::MediaReadable && asset.binding_error {
        return C::MediaUnsupported;
    }
    result
}

fn probe_path(
    path: &Path,
    kind: Kind,
    backend: &FfmpegCliBackend,
    ffprobe: bool,
    stop: &AtomicBool,
) -> C {
    if !local_path(path) {
        return C::MediaUnsupported;
    }
    let metadata = match fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) => return io_code(&error),
    };
    if kind == Kind::Sequence {
        return sequence(path, stop);
    }
    if !metadata.is_file() {
        return C::MediaUnsupported;
    }
    if let Err(error) = File::open(path).and_then(|mut file| file.read(&mut [0])) {
        return io_code(&error);
    }
    let result = match kind {
        Kind::Playlist if openmix_video::preflight::is_still(path) => {
            openmix_video::preflight::image_media(path, false)
        }
        Kind::Video | Kind::Audio | Kind::Playlist if ffprobe => {
            // Give FFprobe an absolute path so relative filenames cannot be parsed
            // as an input protocol. Reject symlinks that resolve off the local disk.
            let Ok(path) = path.canonicalize() else {
                return C::MediaInaccessible;
            };
            if !local_path(&path) {
                return C::MediaUnsupported;
            }
            let path = windows_path(path);
            if kind == Kind::Playlist {
                openmix_video::preflight::playlist_media(backend, &path, stop)
            } else {
                openmix_video::preflight::local_media(backend, &path, kind == Kind::Audio, stop)
            }
        }
        Kind::Video | Kind::Audio | Kind::Playlist => LocalProbe::Unknown,
        Kind::Image | Kind::TitleImage => {
            if kind == Kind::TitleImage && metadata.len() > 16 * 1024 * 1024 {
                return C::MediaUnsupported;
            }
            openmix_video::preflight::image_media(path, kind == Kind::TitleImage)
        }
        Kind::Template if openmix_video::inspect_local_title_images(path).is_ok() => {
            LocalProbe::Readable
        }
        Kind::Template => LocalProbe::Unsupported,
        Kind::Sequence => unreachable!(),
    };
    match result {
        LocalProbe::Readable => C::MediaReadable,
        LocalProbe::Unsupported => C::MediaUnsupported,
        LocalProbe::Unknown => C::MediaUnchecked,
    }
}

fn sequence(path: &Path, stop: &AtomicBool) -> C {
    let entries = match fs::read_dir(path) {
        Ok(entries) => entries,
        Err(error) => return io_code(&error),
    };
    let mut found = false;
    for (index, entry) in entries.enumerate() {
        if stop.load(Ordering::Relaxed) || index >= MAX_DIRECTORY_ENTRIES {
            return C::MediaUnchecked;
        }
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => return io_code(&error),
        };
        let path = entry.path();
        if openmix_video::preflight::is_still(&path) {
            let metadata = match fs::metadata(&path) {
                Ok(metadata) => metadata,
                Err(error) => return io_code(&error),
            };
            if !metadata.is_file() {
                continue;
            }
            if let Err(error) = File::open(&path).and_then(|mut file| file.read(&mut [0])) {
                return io_code(&error);
            }
            if !matches!(
                openmix_video::preflight::image_media(&path, false),
                LocalProbe::Readable
            ) {
                return C::MediaUnsupported;
            }
            found = true;
        }
    }
    if found {
        C::MediaReadable
    } else {
        C::MediaUnsupported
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
    if probe_path(&path, asset.kind, backend, true, stop) != C::MediaReadable {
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
                .all(|asset| probe(asset, backend, false, stop) == C::MediaReadable)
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
                &backend,
                false,
                &stop
            ),
            C::MediaMissing
        );
        assert_eq!(
            probe_path(directory.path(), Kind::Image, &backend, false, &stop),
            C::MediaUnsupported
        );
        assert_eq!(
            io_code(&io::Error::from(io::ErrorKind::PermissionDenied)),
            C::MediaInaccessible
        );
        let malformed = directory.path().join("malformed.png");
        fs::write(&malformed, b"not a PNG").unwrap();
        assert_eq!(
            probe_path(&malformed, Kind::Playlist, &backend, false, &stop),
            C::MediaUnsupported
        );
        assert_eq!(
            probe_path(&malformed, Kind::Image, &backend, false, &stop),
            C::MediaUnsupported
        );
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
