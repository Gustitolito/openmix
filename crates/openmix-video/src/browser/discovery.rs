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

#[cfg(not(windows))]
fn platform() -> Option<BrowserBinaryInfo> {
    let path = env::var_os("PATH")?;
    first_binary(
        [
            "google-chrome-stable",
            "google-chrome",
            "microsoft-edge",
            "brave-browser",
            "chromium",
            "chromium-browser",
        ]
        .into_iter()
        .flat_map(|name| env::split_paths(&path).map(move |dir| dir.join(name))),
    )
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
