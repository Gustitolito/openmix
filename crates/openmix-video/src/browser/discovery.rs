use std::{env, path::PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserBinaryInfo {
    pub path: PathBuf,
    pub name: String,
}

fn first_binary(paths: impl IntoIterator<Item = PathBuf>) -> Option<BrowserBinaryInfo> {
    let path = paths.into_iter().find(|p| p.is_file())?;
    let name = path.file_stem()?.to_string_lossy().into_owned();
    Some(BrowserBinaryInfo { path, name })
}

#[must_use]
pub fn discover_browser_binary() -> Option<BrowserBinaryInfo> {
    first_binary(env::var_os("OPENMIX_BROWSER_PATH").map(PathBuf::from)).or_else(platform)
}

#[cfg(windows)]
fn platform() -> Option<BrowserBinaryInfo> {
    const EDGE: &str = r"Microsoft\Edge\Application\msedge.exe";
    const CHROME: &str = r"Google\Chrome\Application\chrome.exe";
    first_binary(
        [
            ("ProgramFiles(x86)", EDGE),
            ("ProgramFiles", EDGE),
            ("ProgramFiles", CHROME),
            ("ProgramFiles(x86)", CHROME),
            ("LocalAppData", CHROME),
            (
                "ProgramFiles",
                r"BraveSoftware\Brave-Browser\Application\brave.exe",
            ),
            ("LocalAppData", r"Chromium\Application\chromium.exe"),
        ]
        .into_iter()
        .filter_map(|(base, file)| Some(PathBuf::from(env::var_os(base)?).join(file))),
    )
}

#[cfg(target_os = "macos")]
fn platform() -> Option<BrowserBinaryInfo> {
    let system = macos_bundle_binaries(std::path::Path::new("/Applications"));
    let local = env::var_os("HOME")
        .into_iter()
        .flat_map(|home| macos_bundle_binaries(&PathBuf::from(home).join("Applications")));
    first_binary(system.chain(local)).or_else(path_browser)
}

#[cfg(any(target_os = "macos", test))]
fn macos_bundle_binaries(applications: &std::path::Path) -> impl Iterator<Item = PathBuf> + use<> {
    [
        "Google Chrome",
        "Microsoft Edge",
        "Brave Browser",
        "Chromium",
    ]
    .map(|name| applications.join(format!("{name}.app/Contents/MacOS/{name}")))
    .into_iter()
}

#[cfg(all(not(windows), not(target_os = "macos")))]
fn platform() -> Option<BrowserBinaryInfo> {
    path_browser()
}

#[cfg(not(windows))]
fn path_browser() -> Option<BrowserBinaryInfo> {
    let path = env::var_os("PATH")?;
    first_binary(
        [
            "google-chrome-stable",
            "google-chrome",
            "microsoft-edge",
            "msedge",
            "brave-browser",
            "brave",
            "chromium",
            "chromium-browser",
        ]
        .into_iter()
        .flat_map(|name| env::split_paths(&path).map(move |dir| dir.join(name))),
    )
}

#[test]
fn discovery_checks_macos_bundle_executables_in_order() {
    let root = tempfile::tempdir().unwrap();
    let system = root.path().join("Applications");
    let local = root.path().join("user/Applications");
    let chrome = local.join("Google Chrome.app/Contents/MacOS/Google Chrome");
    let edge = system.join("Microsoft Edge.app/Contents/MacOS/Microsoft Edge");
    let brave = system.join("Brave Browser.app/Contents/MacOS/Brave Browser");
    let chromium = system.join("Chromium.app/Contents/MacOS/Chromium");
    assert_eq!(
        macos_bundle_binaries(&system).collect::<Vec<_>>(),
        [
            system.join("Google Chrome.app/Contents/MacOS/Google Chrome"),
            edge.clone(),
            brave.clone(),
            chromium
        ]
    );
    for binary in [&chrome, &edge, &brave] {
        std::fs::create_dir_all(binary.parent().unwrap()).unwrap();
        std::fs::write(binary, []).unwrap();
    }
    let discover = || {
        first_binary(macos_bundle_binaries(&system).chain(macos_bundle_binaries(&local)))
            .unwrap()
            .path
    };
    assert_eq!(discover(), edge);
    std::fs::remove_file(edge).unwrap();
    assert_eq!(discover(), brave);
    std::fs::remove_file(brave).unwrap();
    assert_eq!(discover(), chrome);
}

#[test]
fn discovery_uses_first_existing_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("test-browser.exe");
    std::fs::write(&path, []).unwrap();
    let found = first_binary([
        dir.path().to_owned(),
        dir.path().join("missing"),
        path.clone(),
    ])
    .unwrap();
    assert_eq!(
        found,
        BrowserBinaryInfo {
            path,
            name: "test-browser".into()
        }
    );
}
