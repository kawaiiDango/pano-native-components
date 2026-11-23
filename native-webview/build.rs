use std::{env, fs, path::PathBuf};

fn main() {
    build_support::embed_windows_version_info();

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let arch = match env::var("CARGO_CFG_TARGET_ARCH").unwrap().as_str() {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        other => panic!("unsupported arch: {other}"),
    };

    let metadata = cargo_metadata::MetadataCommand::new()
        .exec()
        .expect("failed to run cargo metadata");

    let pkg = metadata
        .packages
        .iter()
        .find(|p| p.name == "webview2-com-sys")
        .expect("webview2-com-sys not found");

    let src = pkg
        .manifest_path
        .parent()
        .unwrap()
        .join(arch)
        .join("WebView2Loader.dll");

    // OUT_DIR is .../<profile>/build/<pkg>[-hash]/[hash/]out
    // Find the "build" dir in that path; its parent is the profile dir.
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let profile_dir = out_dir
        .ancestors()
        .find(|p| p.file_name().is_some_and(|n| n == "build"))
        .and_then(|p| p.parent())
        .expect("couldn't locate profile dir from OUT_DIR");

    let dest = profile_dir.join("WebView2Loader.dll");
    fs::copy(&src, &dest).unwrap_or_else(|e| panic!("failed to copy {src:?}: {e}"));
}
