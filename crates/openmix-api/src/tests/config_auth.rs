use crate::{auth::*, config::validate_xml_element_name, *};
use base64::{Engine, engine::general_purpose::STANDARD};
use std::{fs, path::Path};

#[test]
fn binding_and_alias_validation() {
    let mut cfg = ApiConfig::default();
    assert_eq!((cfg.http_port(), cfg.tcp_port()), (8088, 8099));
    assert_eq!(cfg.http_error_mode(), HttpErrorMode::Legacy500);
    cfg.validate().unwrap();
    for invalid in ["", "xmlReport", "<ok>", "a b", "1x", "a/", "a\"", "a'"] {
        assert!(!validate_xml_element_name(invalid));
    }
    cfg.xml_root_mode = XmlRootMode::CompatAlias("bad name".into());
    assert!(cfg.validate().is_err());
    cfg.xml_root_mode = XmlRootMode::CompatAlias("_studio-2.a".into());
    cfg.tcp_bind = "[::1]:9000".parse().unwrap();
    cfg.validate().unwrap();
    cfg.tcp_bind = "[::]:9000".parse().unwrap();
    assert!(cfg.validate().is_err());
    cfg.allow_lan_bind = true;
    cfg.validate().unwrap();
    cfg.http_bind = "0.0.0.0:8088".parse().unwrap();
    cfg.tcp_bind = ApiConfig::default().tcp_bind;
    cfg.allow_lan_bind = false;
    assert!(cfg.validate().is_err());
}

#[test]
fn bearer_and_basic_authentication() {
    let mut cfg = ApiConfig::default();
    verify_http_authorization(&cfg.auth, None, false).unwrap();
    assert_eq!(www_authenticate_header_value(&cfg.auth.mode), None);
    cfg.auth.mode = AuthMode::BearerToken {
        token: "sensitive".into(),
    };
    assert_eq!(
        www_authenticate_header_value(&cfg.auth.mode),
        Some("Bearer realm=\"OpenMix\"")
    );
    verify_http_authorization(&cfg.auth, Some("bEaReR sensitive "), false).unwrap();
    for h in [
        None,
        Some("bearer"),
        Some("Basic sensitive"),
        Some("Bearer sens"),
        Some("Bearer SENSITIVE"),
    ] {
        assert_eq!(
            verify_http_authorization(&cfg.auth, h, true),
            Err(ApiError::Unauthorized)
        );
    }
    assert!(!format!("{cfg:?}").contains("sensitive"));
    cfg.auth.allow_unauthenticated_health = true;
    verify_http_authorization(&cfg.auth, None, true).unwrap();
    assert!(verify_http_authorization(&cfg.auth, None, false).is_err());
    cfg.auth.mode = AuthMode::Basic {
        username: "alice".into(),
        password: "p:a ss".into(),
    };
    assert_eq!(
        www_authenticate_header_value(&cfg.auth.mode),
        Some("Basic realm=\"OpenMix\"")
    );
    let basic = |bytes: &[u8]| format!("bAsIc {}", STANDARD.encode(bytes));
    verify_http_authorization(&cfg.auth, Some(&basic(b"alice:p:a ss")), false).unwrap();
    for h in [
        basic(b"alice"),
        basic(b"alice:p"),
        basic(b"bob:p:a ss"),
        basic(&[255]),
        "Basic !".into(),
    ] {
        assert!(verify_http_authorization(&cfg.auth, Some(&h), false).is_err());
    }
    for debug in [
        format!("{cfg:?}"),
        format!("{:?}", cfg.auth),
        format!("{:?}", cfg.auth.mode),
    ] {
        assert!(debug.contains("[REDACTED]"));
        assert!(!debug.contains("p:a ss"));
    }
}

#[test]
fn tcp_authentication_and_three_strikes() {
    assert!(TcpAuthSession::new(&AuthMode::None).authenticated());
    for (mode, good) in [
        (
            AuthMode::BearerToken {
                token: "abc".into(),
            },
            "abc",
        ),
        (
            AuthMode::Basic {
                username: "foo".into(),
                password: "a:b ".into(),
            },
            "foo:a:b ",
        ),
    ] {
        let mut s = TcpAuthSession::new(&mode);
        assert!(!s.authenticated());
        assert_eq!(
            s.authenticate("wrong"),
            TcpAuthOutcome::Failed { disconnect: false }
        );
        assert_eq!(s.authenticate(good), TcpAuthOutcome::Authenticated);
        assert_eq!(s.failed_attempts(), 0);
        assert!(s.authenticated());
        for i in 1..=3 {
            assert_eq!(
                s.authenticate("wrong"),
                TcpAuthOutcome::Failed { disconnect: i == 3 }
            );
        }
        assert_eq!(
            s.authenticate(good),
            TcpAuthOutcome::Failed { disconnect: true }
        );
    }
}

#[test]
fn sandbox_checks_existing_and_new_paths() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("sandbox");
    let outside = tmp.path().join("sandbox_evil");
    fs::create_dir_all(root.join("existing")).unwrap();
    fs::create_dir(&outside).unwrap();
    fs::write(root.join("existing/file"), b"ok").unwrap();
    let check = |s: &str| validate_sandboxed_path(s, Some(&root));
    let canonical = root.canonicalize().unwrap();
    for (raw, tail) in [
        ("existing/file", "existing/file"),
        ("existing/../new", "new"),
        ("./future/child", "future/child"),
    ] {
        assert_eq!(check(raw).unwrap(), canonical.join(tail));
    }
    assert_eq!(
        check(root.join("new").to_str().unwrap()).unwrap(),
        canonical.join("new")
    );
    for raw in [
        "../sandbox_evil/out",
        outside.to_str().unwrap(),
        "existing/../../out",
    ] {
        assert!(matches!(check(raw), Err(ApiError::ForbiddenPath(_))));
    }
    for raw in [" ", "a\0b"] {
        assert!(matches!(
            validate_sandboxed_path(raw, None),
            Err(ApiError::InvalidParameter { .. })
        ));
    }
    assert_eq!(
        validate_sandboxed_path("../ok", None).unwrap(),
        Path::new("../ok")
    );
    assert!(validate_sandboxed_path("new", Some(&tmp.path().join("absent"))).is_err());
}

#[test]
fn unsandboxed_windows_network_and_device_paths_are_forbidden() {
    for raw in [
        r"\\host\share\file.omx.json",
        "//host/share/file.omx.json",
        r"/\host\share\file.omx.json",
        r"\\?\UNC\host\share\file.omx.json",
        r"\\?\C:\file.omx.json",
        r"\\.\C:\file.omx.json",
        r"\??\C:\file.omx.json",
    ] {
        assert_eq!(
            validate_sandboxed_path(raw, None),
            Err(ApiError::ForbiddenPath(raw.into()))
        );
    }
    for raw in [r"C:\file.omx.json", "file.omx.json"] {
        assert_eq!(validate_sandboxed_path(raw, None).unwrap(), Path::new(raw));
    }
}

#[cfg(unix)]
#[test]
fn sandbox_follows_existing_links_and_rejects_dangling_ones() {
    use std::os::unix::fs::symlink;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("sandbox");
    fs::create_dir(&root).unwrap();
    for (name, target) in [
        ("outside", tmp.path().to_owned()),
        ("dangling", tmp.path().join("absent")),
    ] {
        symlink(target, root.join(name)).unwrap();
        assert!(validate_sandboxed_path(&format!("{name}/new"), Some(&root)).is_err());
    }
}

#[cfg(windows)]
#[test]
fn sandbox_resolves_directory_junctions() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("sandbox");
    let outside = tmp.path().join("outside");
    fs::create_dir(&root).unwrap();
    fs::create_dir(&outside).unwrap();
    let status = std::process::Command::new("cmd")
        .args(["/D", "/C", "mklink", "/J", "link", r"..\outside"])
        .current_dir(&root)
        .output()
        .unwrap();
    assert!(
        status.status.success(),
        "{}",
        String::from_utf8_lossy(&status.stderr)
    );
    assert!(matches!(
        validate_sandboxed_path("link/new", Some(&root)),
        Err(ApiError::ForbiddenPath(_))
    ));
}
