//! Private, per-process leases survive crashes as regular files. The OS releases
//! the lock on exit. Only a lease owner may publish, rotate or retire its files.
use std::{
    fs::{self, File, Metadata, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use chrono::DateTime;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::{Offer, sanitize};

const KEEP: usize = 3;
const MAX_ENTRIES: usize = 4096;

fn invalid() -> io::Error {
    io::Error::other("invalid recovery storage")
}

fn check_link(meta: &Metadata) -> io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // Includes junctions and other reparse points.
        if meta.file_attributes() & 0x400 != 0 {
            return Err(invalid());
        }
    }
    if meta.is_symlink() {
        return Err(invalid());
    }
    Ok(())
}

fn check_dir(path: &Path) -> io::Result<()> {
    let meta = path.symlink_metadata()?;
    check_link(&meta)?;
    if !meta.is_dir() {
        return Err(invalid());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.uid() != rustix::process::geteuid().as_raw() || meta.mode() & 0o077 != 0 {
            return Err(invalid());
        }
    }
    Ok(())
}

fn create_dir(path: &Path) -> io::Result<()> {
    let dir = &mut fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        dir.mode(0o700);
    }
    dir.create(path)?;
    check_dir(path)
}

fn open_regular(path: &Path, write: bool) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(write);
    #[cfg(unix)]
    {
        use rustix::fs::OFlags;
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(
            i32::try_from((OFlags::NOFOLLOW | OFlags::NONBLOCK).bits()).map_err(|_| invalid())?,
        );
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x0020_0000); // FILE_FLAG_OPEN_REPARSE_POINT
    }
    let meta = path.symlink_metadata()?;
    check_link(&meta)?;
    if !meta.is_file() {
        return Err(invalid());
    }
    let file = options.open(path)?;
    let meta = file.metadata()?;
    check_link(&meta)?;
    if !meta.is_file() {
        return Err(invalid());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.nlink() != 1 || meta.uid() != rustix::process::geteuid().as_raw() {
            return Err(invalid());
        }
    }
    Ok(file)
}

fn sync_dir(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    File::open(path)?.sync_all()?;
    #[cfg(not(unix))]
    check_dir(path)?;
    Ok(())
}

pub fn user_root(sandbox: Option<&Path>) -> io::Result<PathBuf> {
    #[cfg(windows)]
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    #[cfg(not(windows))]
    let base = std::env::home_dir();
    let base = base.filter(|dir| dir.is_absolute()).ok_or_else(invalid)?;
    private_root(&base, sandbox)
}

pub fn private_root(base: &Path, sandbox: Option<&Path>) -> io::Result<PathBuf> {
    let base = base.canonicalize()?;
    let root = base.join(".openmix-recovery-v1");
    if let Some(sandbox) = sandbox {
        let sandbox = sandbox.canonicalize()?;
        #[cfg(windows)]
        let (root, sandbox) = (
            PathBuf::from(root.to_string_lossy().to_lowercase()),
            PathBuf::from(sandbox.to_string_lossy().to_lowercase()),
        );
        if root.starts_with(&sandbox) || sandbox.starts_with(&root) {
            return Err(invalid());
        }
    }
    match create_dir(&root) {
        Ok(()) => sync_dir(&base)?,
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => check_dir(&root)?,
        Err(err) => return Err(err),
    }
    Ok(root)
}

// A checksum covers the exact bytes. Only complete, correctly named generations
// are candidates. The sequence number orders edits even if the wall clock moves.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct Generation {
    number: u64,
    millis: i64,
    hash: String,
}

impl Generation {
    fn parse(name: &str) -> Option<Self> {
        let mut fields = name.strip_suffix(".omx")?.split('.');
        let number = fields.next()?.parse().ok()?;
        let millis = fields.next()?.parse().ok()?;
        let hash = fields.next()?;
        if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let generation = Self {
            number,
            millis,
            hash: hash.into(),
        };
        (generation.name() == name).then_some(generation)
    }

    fn name(&self) -> String {
        format!("{}.{}.{}.omx", self.number, self.millis, self.hash)
    }

    fn read(&self, path: &Path) -> io::Result<Offer> {
        let time = DateTime::from_timestamp_millis(self.millis).ok_or_else(invalid)?;
        let file = open_regular(&path.join(self.name()), false)?;
        let mut text = String::new();
        file.take(sanitize::MAX_BYTES + 1)
            .read_to_string(&mut text)?;
        if text.len() as u64 > sanitize::MAX_BYTES
            || format!("{:x}", Sha256::digest(text.as_bytes())) != self.hash
        {
            return Err(invalid());
        }
        let preset = sanitize::decode(&text).ok_or_else(invalid)?;
        let id = path
            .file_name()
            .and_then(|p| p.to_str())
            .ok_or_else(invalid)?;
        Ok(Offer {
            source: id.get(..8).ok_or_else(invalid)?.into(),
            timestamp: time.format("%Y-%m-%d %H:%M:%S UTC").to_string(),
            fallback: false,
            preset,
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Step {
    Created,
    Written,
    Flushed,
    Synced,
    Published,
    Durable,
}

pub struct Session {
    path: PathBuf,
    lease: Option<File>,
    // Oldest first. Only the worker touches this list.
    generations: Vec<Generation>,
}

impl Session {
    pub fn create(root: &Path) -> io::Result<Self> {
        check_dir(root)?;
        let path = root.join(Uuid::new_v4().to_string());
        create_dir(&path)?;
        let lock = File::create_new(path.join("lease"))?;
        lock.try_lock().map_err(|_| invalid())?;
        sync_dir(&path)?;
        sync_dir(root)?;
        Ok(Self {
            path,
            lease: Some(lock),
            generations: vec![],
        })
    }

    fn check(&self) -> io::Result<&Path> {
        check_dir(self.path.parent().ok_or_else(invalid)?)?;
        check_dir(&self.path)?;
        Ok(&self.path)
    }

    fn claim(path: PathBuf) -> io::Result<Option<Self>> {
        check_dir(&path)?;
        let lock = open_regular(&path.join("lease"), true)?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(fs::TryLockError::WouldBlock) => return Ok(None),
            Err(fs::TryLockError::Error(err)) => return Err(err),
        }
        let mut generations = Vec::new();
        for (index, entry) in fs::read_dir(&path)?.enumerate() {
            if index >= MAX_ENTRIES {
                return Err(invalid());
            }
            let entry = entry?;
            let name = entry.file_name();
            let name = name.to_str().ok_or_else(invalid)?;
            if let Some(generation) = Generation::parse(name) {
                generations.push(generation);
            } else if name.starts_with(".pending-") && entry.file_type()?.is_file() {
                // A crash before the atomic rename must never publish this file.
                fs::remove_file(entry.path())?;
            }
        }
        generations.sort_unstable();
        Ok(Some(Self {
            path,
            lease: Some(lock),
            generations,
        }))
    }

    pub fn publish(&mut self, bytes: &[u8], current: impl Fn() -> bool) -> io::Result<()> {
        self.publish_with(bytes, current, |_| Ok(()))
    }

    fn publish_with(
        &mut self,
        bytes: &[u8],
        current: impl Fn() -> bool,
        check: impl Fn(Step) -> io::Result<()>,
    ) -> io::Result<()> {
        if bytes.len() as u64 > sanitize::MAX_BYTES {
            return Err(invalid());
        }
        // A previous successful publication may have been interrupted before
        // rotation. Retry that cleanup now, so repeated failures stay bounded.
        self.rotate()?;
        let latest = self.generations.last().map_or(0, |g| g.number);
        let millis = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| invalid())?
            .as_millis();
        let generation = Generation {
            number: latest.checked_add(1).ok_or_else(invalid)?,
            millis: millis.try_into().map_err(|_| invalid())?,
            hash: format!("{:x}", Sha256::digest(bytes)),
        };
        let mut temp = tempfile::Builder::new()
            .prefix(".pending-")
            .tempfile_in(self.check()?)?;
        check(Step::Created)?;
        temp.write_all(bytes)?;
        check(Step::Written)?;
        temp.flush()?;
        check(Step::Flushed)?;
        temp.as_file().sync_all()?;
        check(Step::Synced)?;
        if !current() {
            return Ok(());
        }
        temp.persist_noclobber(self.check()?.join(generation.name()))
            .map_err(|err| err.error)?;
        self.generations.push(generation);
        check(Step::Published)?;
        sync_dir(self.check()?)?;
        check(Step::Durable)?;
        self.rotate()
    }

    fn rotate(&mut self) -> io::Result<()> {
        // Never evict a known-good fallback because a newer file was corrupt.
        if self.generations.len() > KEEP {
            let mut valid = 0;
            let mut obsolete = Vec::new();
            for (index, generation) in self.generations.iter().enumerate().rev() {
                if valid >= KEEP || generation.read(self.check()?).is_err() {
                    obsolete.push(index);
                } else {
                    valid += 1;
                }
            }
            if valid >= 1 {
                for index in obsolete {
                    self.remove(index)?;
                }
            } else {
                return Err(invalid());
            }
        }
        Ok(())
    }

    fn remove(&mut self, index: usize) -> io::Result<()> {
        let path = self.check()?.join(self.generations[index].name());
        let meta = path.symlink_metadata()?;
        check_link(&meta)?;
        if !meta.is_file() {
            return Err(invalid());
        }
        fs::remove_file(path)?;
        self.generations.remove(index);
        Ok(())
    }

    pub fn retire(&mut self) -> io::Result<()> {
        while !self.generations.is_empty() {
            self.remove(0)?;
        }
        sync_dir(self.check()?)?;
        drop(self.lease.take());
        fs::remove_file(self.path.join("lease"))?;
        fs::remove_dir(&self.path)?;
        sync_dir(self.path.parent().ok_or_else(invalid)?)
    }
}

pub fn discover(root: &Path) -> io::Result<(Option<(Session, Offer)>, bool)> {
    check_dir(root)?;
    let mut newest = None;
    let mut best_time = i64::MIN;
    let mut latest_invalid = i64::MIN;
    let mut warning = false;
    for (index, entry) in fs::read_dir(root)?.enumerate() {
        if index >= MAX_ENTRIES {
            return Err(invalid());
        }
        let entry = entry?;
        if entry
            .file_name()
            .to_str()
            .is_none_or(|s| Uuid::try_parse(s).is_err())
        {
            continue;
        }
        let session = match Session::claim(entry.path()) {
            Ok(Some(session)) => session,
            Ok(None) => continue,
            Err(_) => {
                warning = true;
                continue;
            }
        };
        if session.generations.is_empty() {
            // Never remove an empty session here: its creator may still be
            // acquiring the initial lock. It has no recovery data to offer.
            continue;
        }
        let mut found = false;
        for (index, generation) in session.generations.iter().rev().enumerate() {
            if generation.millis <= best_time {
                found = true;
                break;
            }
            if let Ok(mut offer) = generation.read(session.check()?) {
                offer.fallback = index != 0;
                best_time = generation.millis;
                newest = Some((session, offer));
                found = true;
                break;
            }
            latest_invalid = latest_invalid.max(generation.millis);
        }
        warning |= !found;
    }
    if let Some((_, offer)) = &mut newest {
        offer.fallback |= latest_invalid > best_time;
    }
    Ok((newest, warning))
}

#[cfg(test)]
mod tests;
