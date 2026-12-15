use super::*;
use openmix_core::StudioSnapshot;

fn temp() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = private_root(dir.path(), None).unwrap();
    (dir, root)
}

fn bytes(width: u32) -> String {
    let mut state = StudioSnapshot::new(openmix_core::ProductionSettings::default());
    state.production.width = width;
    sanitize::encode(&state).unwrap()
}

#[test]
fn only_complete_copies_survive_failure_at_each_step() {
    for step in [
        Step::Created,
        Step::Written,
        Step::Flushed,
        Step::Synced,
        Step::Published,
        Step::Durable,
    ] {
        let (_base, root) = temp();
        let mut active = Session::create(&root).unwrap();
        active.publish(bytes(1280).as_bytes(), || true).unwrap();
        let result = active.publish_with(
            bytes(1920).as_bytes(),
            || true,
            |at| {
                if step != at {
                    Ok(())
                } else if step == Step::Written {
                    Err(io::ErrorKind::StorageFull.into())
                } else {
                    Err(io::ErrorKind::PermissionDenied.into())
                }
            },
        );
        assert!(result.is_err());
        fs::write(active.path.join(".pending-crashed"), bytes(2560)).unwrap();
        drop(active);
        let (mut session, offer) = discover(&root).unwrap().0.unwrap();
        let published = matches!(step, Step::Published | Step::Durable);
        assert_eq!(
            offer.preset.production.width,
            if published { 1920 } else { 1280 }
        );
        assert_eq!(session.generations.len(), if published { 2 } else { 1 });
        session.retire().unwrap();
        assert!(discover(&root).unwrap().0.is_none());
    }
}

#[test]
fn rotate_only_after_publication_and_fall_back_on_corruption() {
    let (_base, root) = temp();
    let mut active = Session::create(&root).unwrap();
    for width in [640, 720, 1280, 1920] {
        active.publish(bytes(width).as_bytes(), || true).unwrap();
    }
    assert_eq!(active.generations.len(), KEEP);
    let latest = active.path.join(active.generations.last().unwrap().name());
    // Parseable but not the bytes committed by the writer.
    fs::write(latest, bytes(960)).unwrap();
    drop(active);
    let (mut session, offer) = discover(&root).unwrap().0.unwrap();
    assert!(offer.fallback);
    assert_eq!(offer.preset.production.width, 1280);
    session.publish(bytes(1440).as_bytes(), || true).unwrap();
    assert_eq!(session.generations.len(), KEEP);
    assert_eq!(
        session.generations[1]
            .read(&session.path)
            .unwrap()
            .preset
            .production
            .width,
        1280
    );
}

#[test]
fn concurrent_sessions_cannot_claim_each_other_or_commit_a_stale_write() {
    let (_base, root) = temp();
    let mut a = Session::create(&root).unwrap();
    let mut b = Session::create(&root).unwrap();
    a.publish(bytes(640).as_bytes(), || true).unwrap();
    b.publish(bytes(1280).as_bytes(), || true).unwrap();
    assert!(discover(&root).unwrap().0.is_none());
    drop(a);
    let (mut candidate, offer) = discover(&root).unwrap().0.unwrap();
    assert_eq!(offer.preset.production.width, 640);
    assert!(discover(&root).unwrap().0.is_none());
    candidate.retire().unwrap();
    b.publish(bytes(1440).as_bytes(), || false).unwrap();
    drop(b);
    assert_eq!(
        discover(&root)
            .unwrap()
            .0
            .unwrap()
            .1
            .preset
            .production
            .width,
        1280
    );
}

#[test]
fn refuses_sandbox_oversize_and_private_root_links() {
    let (base, root) = temp();
    assert!(private_root(base.path(), Some(base.path())).is_err());
    let mut active = Session::create(&root).unwrap();
    assert!(
        active
            .publish(&vec![0; 16 * 1024 * 1024 + 1], || true)
            .is_err()
    );
    active.publish(bytes(640).as_bytes(), || true).unwrap();
    let path = active.path.join(active.generations[0].name());
    File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_len(sanitize::MAX_BYTES + 1)
        .unwrap();
    drop(active);
    let (candidate, warning) = discover(&root).unwrap();
    assert!(candidate.is_none() && warning);
}

#[cfg(unix)]
#[test]
fn never_opens_a_link_in_place_of_a_directory_or_generation() {
    use std::os::unix::fs::symlink;
    let (base, root) = temp();
    let mut active = Session::create(&root).unwrap();
    let original = bytes(640);
    active.publish(original.as_bytes(), || true).unwrap();
    let path = active.path.join(active.generations[0].name());
    let external = base.path().join("operator");
    fs::rename(&path, &external).unwrap();
    symlink(&external, path).unwrap();
    drop(active);
    assert!(discover(&root).unwrap().0.is_none());
    assert_eq!(fs::read_to_string(external).unwrap(), original);
    let other = tempfile::tempdir().unwrap();
    symlink(root, other.path().join(".openmix-recovery-v1")).unwrap();
    assert!(private_root(other.path(), None).is_err());
}
