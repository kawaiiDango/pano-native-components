use std::env;

/// Embeds a Windows VERSIONINFO resource into the calling crate's cdylib.
/// Call from `build.rs`. Everything is derived from the calling package's
/// Cargo metadata (version, description, authors), which is inherited from
/// `[workspace.package]`. No-op on non-Windows targets.
pub fn embed_windows_version_info() {
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let name = env::var("CARGO_PKG_NAME").unwrap();
    let version = env::var("CARGO_PKG_VERSION").unwrap();
    let description = env::var("CARGO_PKG_DESCRIPTION").unwrap_or_default();
    let authors = env::var("CARGO_PKG_AUTHORS")
        .unwrap_or_default()
        .replace(':', ", ");
    let dll_name = format!("{}.dll", name.replace('-', "_"));

    let mut res = winresource::WindowsResource::new();
    res.set("FileVersion", &version)
        .set("ProductVersion", &version)
        .set("ProductName", "Pano Scrobbler")
        .set("FileDescription", &description)
        .set("OriginalFilename", &dll_name);

    if !authors.is_empty() {
        res.set("CompanyName", &authors)
            .set("LegalCopyright", &format!("(c) {authors}"));
    }

    res.compile().expect("failed to embed Windows version info");
}
