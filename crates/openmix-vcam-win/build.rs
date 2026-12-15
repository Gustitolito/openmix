#![forbid(unsafe_code)]

fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows")
        || std::env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc")
    {
        return;
    }

    // COM locates these entry points in the DLL at runtime. PRIVATE keeps them
    // exported from the DLL while excluding them from the static import library.
    for symbol in [
        "DllCanUnloadNow",
        "DllGetClassObject",
        "DllRegisterServer",
        "DllUnregisterServer",
    ] {
        println!("cargo::rustc-link-arg-cdylib=/EXPORT:{symbol},PRIVATE");
    }
}
