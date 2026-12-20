//! Destination path, sandbox, recovery-directory, disk-space and atomic no-overwrite guards.

use std::{
    cell::RefCell,
    fs,
    io::{self, Read as _, Write as _},
    path::{Component, Path, PathBuf},
};

#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, PermissionsExt};

use uuid::Uuid;

use crate::{DiskSpace, MIN_START_DISK_BYTES, WARN_DISK_BYTES};

use super::{MediaJobError, invalid};

/// Recovery directory name that export targets must never enter.
const RECOVERY_DIR_NAME: &str = ".openmix-recovery-v1";

/// Supported output container derived from a validated destination extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ExportContainer {
    Mp4,
    Mkv,
    Mov,
    Wav,
    Flac,
    M4a,
    Ogg,
}

impl ExportContainer {
    pub(crate) fn from_path(path: &Path) -> Result<Self, MediaJobError> {
        let ext = path
            .extension()
            .and_then(|ext| ext.to_str())
            .map(str::to_ascii_lowercase);
        match ext.as_deref() {
            Some("mp4") => Ok(Self::Mp4),
            Some("mkv") => Ok(Self::Mkv),
            Some("mov") => Ok(Self::Mov),
            Some("wav") => Ok(Self::Wav),
            Some("flac") => Ok(Self::Flac),
            Some("m4a") => Ok(Self::M4a),
            Some("ogg") => Ok(Self::Ogg),
            _ => Err(invalid(
                "destination",
                "expected .mp4, .mkv, .mov (or .wav, .flac, .m4a, .ogg for audio-only)",
            )),
        }
    }

    pub(crate) const fn extension(self) -> &'static str {
        match self {
            Self::Mp4 => "mp4",
            Self::Mkv => "mkv",
            Self::Mov => "mov",
            Self::Wav => "wav",
            Self::Flac => "flac",
            Self::M4a => "m4a",
            Self::Ogg => "ogg",
        }
    }

    pub(crate) const fn ffmpeg_muxer(self) -> &'static str {
        match self {
            Self::Mp4 | Self::M4a => "mp4",
            Self::Mkv => "matroska",
            Self::Mov => "mov",
            Self::Wav => "wav",
            Self::Flac => "flac",
            Self::Ogg => "ogg",
        }
    }

    pub(crate) const fn uses_faststart(self) -> bool {
        matches!(self, Self::Mp4 | Self::Mov | Self::M4a)
    }

    pub(crate) const fn allows_video(self) -> bool {
        matches!(self, Self::Mp4 | Self::Mkv | Self::Mov)
    }

    pub(crate) const fn default_audio_encoder(self) -> &'static str {
        match self {
            Self::Mp4 | Self::Mkv | Self::Mov | Self::M4a => "aac",
            Self::Wav => "pcm_s16le",
            Self::Flac => "flac",
            Self::Ogg => "libopus",
        }
    }

    pub(crate) const fn audio_supports_bitrate(self) -> bool {
        matches!(
            self,
            Self::Mp4 | Self::Mkv | Self::Mov | Self::M4a | Self::Ogg
        )
    }
}

/// Validated export target with canonical parent directory and container classification.
#[derive(Debug, Clone)]
pub(crate) struct ValidatedDestination {
    pub(crate) path: PathBuf,
    pub(crate) parent: PathBuf,
    pub(crate) container: ExportContainer,
    sandbox_root: Option<PathBuf>,
}

impl ValidatedDestination {
    pub(crate) fn reverify_parent(&self) -> Result<(), MediaJobError> {
        let forbidden = || MediaJobError::ForbiddenPath(self.path.display().to_string());
        let ancestors: Vec<_> = self.parent.ancestors().collect();
        for ancestor in ancestors.into_iter().rev() {
            let metadata = fs::symlink_metadata(ancestor)
                .map_err(|error| MediaJobError::Io(error.to_string()))?;
            if is_link_or_reparse_point(&metadata) || !metadata.is_dir() {
                return Err(forbidden());
            }
        }
        let parent =
            fs::canonicalize(&self.parent).map_err(|error| MediaJobError::Io(error.to_string()))?;
        if !paths_match(&parent, &self.parent)
            || is_in_recovery_dir(&parent)
            || self
                .sandbox_root
                .as_ref()
                .is_some_and(|root| !parent.starts_with(root))
        {
            return Err(forbidden());
        }
        Ok(())
    }
}

/// Validates that a local source file exists, is UTF-8 representable and is a regular file.
pub(crate) fn validate_source_path(source: &Path) -> Result<PathBuf, MediaJobError> {
    let raw = source
        .to_str()
        .ok_or_else(|| invalid("source", "path is not valid UTF-8"))?;
    if raw.trim().is_empty() || raw.contains('\0') {
        return Err(invalid("source", "empty path or embedded NUL"));
    }
    let canonical = fs::canonicalize(source)
        .map_err(|error| MediaJobError::SourceUnreadable(error.to_string()))?;
    let meta = fs::metadata(&canonical)
        .map_err(|error| MediaJobError::SourceUnreadable(error.to_string()))?;
    if !meta.is_file() {
        return Err(MediaJobError::SourceUnreadable(
            "source path is not a regular file".into(),
        ));
    }
    Ok(canonical)
}

/// Validates destination path policy matching Replay export plus recovery and no-overwrite guards.
pub(crate) fn validate_destination(
    source_canonical: &Path,
    destination: &Path,
    sandbox_dir: Option<&Path>,
) -> Result<ValidatedDestination, MediaJobError> {
    let raw = destination
        .to_str()
        .ok_or_else(|| invalid("destination", "path is not valid UTF-8"))?;
    if raw.trim().is_empty() || raw.contains('\0') {
        return Err(invalid("destination", "empty path or embedded NUL"));
    }
    if raw.split(['/', '\\']).any(|part| part == "..")
        || destination
            .components()
            .any(|component| matches!(component, Component::ParentDir))
    {
        return Err(MediaJobError::ForbiddenPath(raw.to_owned()));
    }
    if has_windows_unsafe_component(destination) || is_in_recovery_dir(destination) {
        return Err(MediaJobError::ForbiddenPath(raw.to_owned()));
    }
    let container = ExportContainer::from_path(destination)?;
    let (resolved, sandbox_root) = if let Some(sandbox) = sandbox_dir {
        let (path, root) = resolve_sandboxed(raw, destination, sandbox)?;
        (path, Some(root))
    } else {
        (resolve_unsandboxed(raw, destination)?, None)
    };
    if is_in_recovery_dir(&resolved) {
        return Err(MediaJobError::ForbiddenPath(raw.to_owned()));
    }
    let parent = resolved
        .parent()
        .filter(|parent| parent.is_dir())
        .ok_or_else(|| MediaJobError::Io("destination parent directory does not exist".into()))?
        .to_path_buf();
    if is_same_as_source(&resolved, source_canonical) {
        return Err(MediaJobError::ForbiddenPath(
            "cannot overwrite source file in place".into(),
        ));
    }
    if fs::symlink_metadata(&resolved).is_ok() {
        return Err(MediaJobError::DestinationExists(
            resolved.display().to_string(),
        ));
    }
    let destination = ValidatedDestination {
        path: resolved,
        parent,
        container,
        sandbox_root,
    };
    destination.reverify_parent()?;
    Ok(destination)
}

fn has_windows_unsafe_component(path: &Path) -> bool {
    path.components().any(|component| {
        matches!(
            component,
            Component::Normal(name)
                if name
                    .to_str()
                    .is_some_and(|text| text.contains(':') || text.ends_with([' ', '.']))
        )
    })
}

fn is_in_recovery_dir(path: &Path) -> bool {
    path.components().any(|component| {
        matches!(
            component,
            Component::Normal(name)
                if name
                    .to_str()
                    .is_some_and(|text| text.eq_ignore_ascii_case(RECOVERY_DIR_NAME))
        )
    })
}

fn resolve_unsandboxed(raw: &str, path: &Path) -> Result<PathBuf, MediaJobError> {
    if matches!(raw.as_bytes(), [b'\\' | b'/', b'\\' | b'/', ..]) || raw.starts_with(r"\??\") {
        return Err(MediaJobError::ForbiddenPath(raw.to_owned()));
    }
    let absolute =
        std::path::absolute(path).map_err(|error| MediaJobError::Io(error.to_string()))?;
    let parent = absolute
        .parent()
        .ok_or_else(|| MediaJobError::ForbiddenPath(raw.to_owned()))?;
    let file_name = absolute
        .file_name()
        .ok_or_else(|| MediaJobError::ForbiddenPath(raw.to_owned()))?;
    let canonical_parent = fs::canonicalize(parent)
        .map_err(|error| MediaJobError::Io(format!("invalid destination parent: {error}")))?;
    if !canonical_parent.is_dir() {
        return Err(MediaJobError::Io(
            "destination parent is not a directory".into(),
        ));
    }
    Ok(canonical_parent.join(file_name))
}

fn resolve_sandboxed(
    raw: &str,
    path: &Path,
    sandbox: &Path,
) -> Result<(PathBuf, PathBuf), MediaJobError> {
    let forbidden = || MediaJobError::ForbiddenPath(raw.to_owned());
    let metadata =
        fs::symlink_metadata(sandbox).map_err(|error| MediaJobError::Io(error.to_string()))?;
    if is_link_or_reparse_point(&metadata) {
        return Err(forbidden());
    }
    let root = fs::canonicalize(sandbox)
        .map_err(|error| MediaJobError::Io(format!("invalid sandbox directory: {error}")))?;
    if !root.is_dir() {
        return Err(MediaJobError::Io(
            "configured sandbox is not a directory".into(),
        ));
    }
    let absolute_sandbox =
        std::path::absolute(sandbox).map_err(|error| MediaJobError::Io(error.to_string()))?;
    let relative = if path.is_absolute() {
        path.strip_prefix(&root)
            .or_else(|_| path.strip_prefix(&absolute_sandbox))
            .map_err(|_| forbidden())?
    } else {
        path
    };
    let mut resolved = root.clone();
    for component in relative.components() {
        match component {
            Component::CurDir => {}
            Component::Normal(name) => {
                // Joining an isolated Windows drive prefix could replace the base.
                if !Path::new(name).components().eq([Component::Normal(name)]) {
                    return Err(forbidden());
                }
                resolved.push(name);
                match fs::symlink_metadata(&resolved) {
                    Ok(metadata) if is_link_or_reparse_point(&metadata) => return Err(forbidden()),
                    Ok(_) => {}
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    Err(error) => return Err(MediaJobError::Io(error.to_string())),
                }
            }
            _ => return Err(forbidden()),
        }
    }
    if resolved == root {
        return Err(forbidden());
    }
    Ok((resolved, root))
}

fn is_link_or_reparse_point(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    {
        metadata.file_type().is_symlink()
    }
}

fn is_same_as_source(resolved: &Path, source_canonical: &Path) -> bool {
    if paths_match(resolved, source_canonical) {
        return true;
    }
    fs::canonicalize(resolved).is_ok_and(|target| paths_match(&target, source_canonical))
}

fn paths_match(a: &Path, b: &Path) -> bool {
    if cfg!(windows) {
        a.to_string_lossy()
            .eq_ignore_ascii_case(&b.to_string_lossy())
    } else {
        a == b
    }
}

/// Checks recorder disk policy: refuse below 512 MiB free; warn below 2 GiB free.
pub(crate) fn check_disk_space(
    disk: &dyn DiskSpace,
    dir: &Path,
) -> Result<Option<u64>, MediaJobError> {
    let available = disk
        .available_bytes(dir)
        .map_err(|error| MediaJobError::Io(format!("could not query free disk space: {error}")))?;
    if available < MIN_START_DISK_BYTES {
        return Err(MediaJobError::InsufficientDiskSpace {
            available_bytes: available,
            required_bytes: MIN_START_DISK_BYTES,
        });
    }
    Ok((available < WARN_DISK_BYTES).then_some(available))
}

/// Private workspace for the final output and all intermediate export files.
pub(crate) struct ExportStaging<'a> {
    dir: PathBuf,
    output: PathBuf,
    destination: &'a ValidatedDestination,
    sentinel: PathBuf,
    nonce: Uuid,
    #[cfg(unix)]
    dir_identity: (u64, u64),
    files: RefCell<Vec<PathBuf>>,
}

impl<'a> ExportStaging<'a> {
    pub(crate) fn create(destination: &'a ValidatedDestination) -> Result<Self, MediaJobError> {
        destination.reverify_parent()?;
        let dir = destination
            .parent
            .join(format!(".openmix-export-{}", Uuid::new_v4()));
        let builder = fs::DirBuilder::new();
        #[cfg(unix)]
        let builder = {
            use std::os::unix::fs::DirBuilderExt;
            let mut builder = builder;
            builder.mode(0o700);
            builder
        };
        builder
            .create(&dir)
            .map_err(|error| MediaJobError::Io(error.to_string()))?;
        let dir_metadata = Self::verify_dir_path(destination, &dir)?;
        #[cfg(not(unix))]
        let _ = &dir_metadata;
        let sentinel = dir.join(".openmix-stage.lock");
        let nonce = Uuid::new_v4();
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&sentinel)
            .and_then(|mut file| file.write_all(nonce.as_bytes()))
            .map_err(|error| MediaJobError::Io(error.to_string()))?;
        let staging = Self {
            output: dir.join(format!("output.{}", destination.container.extension())),
            dir,
            destination,
            sentinel,
            nonce,
            #[cfg(unix)]
            dir_identity: (dir_metadata.dev(), dir_metadata.ino()),
            files: RefCell::default(),
        };
        staging.reverify_dir()?;
        Ok(staging)
    }

    pub(crate) fn dir(&self) -> &Path {
        &self.dir
    }

    pub(crate) fn path(&self) -> &Path {
        &self.output
    }

    fn verify_dir_path(
        destination: &ValidatedDestination,
        dir: &Path,
    ) -> Result<fs::Metadata, MediaJobError> {
        destination.reverify_parent()?;
        let forbidden = || MediaJobError::ForbiddenPath(dir.display().to_string());
        let metadata =
            fs::symlink_metadata(dir).map_err(|error| MediaJobError::Io(error.to_string()))?;
        if !metadata.is_dir() || is_link_or_reparse_point(&metadata) {
            return Err(forbidden());
        }
        #[cfg(unix)]
        if metadata.permissions().mode() & 0o077 != 0 {
            return Err(forbidden());
        }
        let canonical =
            fs::canonicalize(dir).map_err(|error| MediaJobError::Io(error.to_string()))?;
        if !paths_match(&canonical, dir)
            || destination
                .sandbox_root
                .as_ref()
                .is_some_and(|root| !canonical.starts_with(root))
        {
            return Err(forbidden());
        }
        Ok(metadata)
    }

    pub(super) fn reverify_dir(&self) -> Result<(), MediaJobError> {
        let dir_metadata = Self::verify_dir_path(self.destination, &self.dir)?;
        #[cfg(not(unix))]
        let _ = &dir_metadata;
        let forbidden = || MediaJobError::ForbiddenPath(self.dir.display().to_string());
        #[cfg(unix)]
        if (dir_metadata.dev(), dir_metadata.ino()) != self.dir_identity {
            return Err(forbidden());
        }
        let metadata = fs::symlink_metadata(&self.sentinel)
            .map_err(|error| MediaJobError::Io(error.to_string()))?;
        if !metadata.is_file() || is_link_or_reparse_point(&metadata) {
            return Err(forbidden());
        }
        let mut contents = Vec::new();
        fs::File::open(&self.sentinel)
            .and_then(|file| {
                file.take(self.nonce.as_bytes().len() as u64 + 1)
                    .read_to_end(&mut contents)
            })
            .map_err(|error| MediaJobError::Io(error.to_string()))?;
        if contents.as_slice() != self.nonce.as_bytes() {
            return Err(forbidden());
        }
        Ok(())
    }

    /// Register a file FFmpeg may create, including partial output on failure.
    /// FFmpeg uses `-n`; check here to reject dangling links as well.
    pub(crate) fn verify_new_output(&self, path: &Path) -> Result<(), MediaJobError> {
        self.reverify_dir()?;
        if path.parent() != Some(self.dir()) {
            return Err(MediaJobError::ForbiddenPath(path.display().to_string()));
        }
        match fs::symlink_metadata(path) {
            Ok(_) => Err(MediaJobError::ForbiddenPath(path.display().to_string())),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                self.files.borrow_mut().push(path.to_path_buf());
                Ok(())
            }
            Err(error) => Err(MediaJobError::Io(error.to_string())),
        }
    }

    pub(crate) fn verify_file(&self, path: &Path) -> Result<fs::Metadata, MediaJobError> {
        self.reverify_dir()?;
        let metadata =
            fs::symlink_metadata(path).map_err(|error| MediaJobError::Io(error.to_string()))?;
        if !metadata.is_file() || is_link_or_reparse_point(&metadata) {
            return Err(MediaJobError::ForbiddenPath(path.display().to_string()));
        }
        Ok(metadata)
    }

    pub(crate) fn write_file(&self, path: &Path, contents: &str) -> Result<(), MediaJobError> {
        self.reverify_dir()?;
        if path.parent() != Some(self.dir()) {
            return Err(MediaJobError::ForbiddenPath(path.display().to_string()));
        }
        let mut file =
            fs::File::create_new(path).map_err(|error| MediaJobError::Io(error.to_string()))?;
        self.files.borrow_mut().push(path.to_path_buf());
        file.write_all(contents.as_bytes())
            .map_err(|error| MediaJobError::Io(error.to_string()))
    }

    /// Atomically publishes the staged output without replacing an existing file.
    pub(crate) fn commit_no_overwrite(&self) -> Result<(), MediaJobError> {
        let destination = &self.destination.path;
        self.verify_file(&self.output)?;
        // A hard link is an atomic no-replace operation. Filesystems that cannot
        // create it fail the export without attempting a rename.
        match fs::hard_link(&self.output, destination) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Err(
                MediaJobError::DestinationExists(destination.display().to_string()),
            ),
            Err(error) => Err(MediaJobError::Io(error.to_string())),
        }
    }
}

impl Drop for ExportStaging<'_> {
    fn drop(&mut self) {
        for path in self.files.borrow().iter() {
            if self.reverify_dir().is_err() {
                return;
            }
            if fs::symlink_metadata(path)
                .is_ok_and(|meta| meta.is_file() && !is_link_or_reparse_point(&meta))
            {
                let _ = fs::remove_file(path);
            }
        }
        if self.reverify_dir().is_ok() && fs::remove_file(&self.sentinel).is_ok() {
            let _ = fs::remove_dir(&self.dir);
        }
    }
}
