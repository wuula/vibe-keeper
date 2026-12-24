use std::{
    env, fs,
    path::{Path, PathBuf},
};

// Debug quoting emits a valid Rust string literal, including Windows backslashes.
#[allow(clippy::unnecessary_debug_formatting)]
fn collect(root: &Path, current: &Path, entries: &mut Vec<String>, total: &mut u64) {
    let mut paths: Vec<_> = fs::read_dir(current)
        .expect("web assets directory")
        .map(|entry| entry.expect("web entry").path())
        .collect();
    paths.sort();
    for path in paths {
        let metadata = fs::symlink_metadata(&path).expect("asset metadata");
        assert!(
            !metadata.file_type().is_symlink(),
            "web assets cannot be symlinks"
        );
        if metadata.is_dir() {
            collect(root, &path, entries, total);
            continue;
        }
        let extension = path.extension().and_then(|value| value.to_str());
        let mime = match extension {
            Some("html") => "text/html; charset=utf-8",
            Some("js") => "text/javascript; charset=utf-8",
            Some("css") => "text/css; charset=utf-8",
            Some("woff2") => "font/woff2",
            Some("svg") => "image/svg+xml",
            Some("png") => "image/png",
            Some("ico") => "image/x-icon",
            Some("webmanifest") => "application/manifest+json",
            _ => continue,
        };
        *total += metadata.len();
        assert!(*total <= 8 * 1024 * 1024, "web assets exceed release limit");
        let relative = format!(
            "/{}",
            path.strip_prefix(root)
                .expect("asset root")
                .to_string_lossy()
                .replace('\\', "/")
        );
        // ADR0520: text assets are embedded gzip-compressed (when that is smaller); Vite's
        // content-hashed `/assets/name-<hash>.ext` files may be cached forever by browsers.
        let source = path.canonicalize().expect("asset path");
        let (embedded, gzip) = if matches!(
            extension,
            Some("html" | "js" | "css" | "svg" | "webmanifest")
        ) {
            compress(&source, &relative)
        } else {
            (source, false)
        };
        let immutable = relative.starts_with("/assets/") && hashed_name(&relative);
        entries.push(format!("vibe_remote::WebAsset {{ path: {relative:?}, bytes: include_bytes!({embedded:?}), content_type: {mime:?}, gzip: {gzip}, immutable: {immutable} }}"));
    }
}
/// Writes a gzip copy under `OUT_DIR` and returns it when it is smaller than the original.
fn compress(source: &Path, relative: &str) -> (PathBuf, bool) {
    use std::io::Write;

    let original = fs::read(source).expect("asset bytes");
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
    encoder.write_all(&original).expect("compress asset");
    let compressed = encoder.finish().expect("finish asset");
    if compressed.len() >= original.len() {
        return (source.to_path_buf(), false);
    }
    let target = PathBuf::from(env::var_os("OUT_DIR").expect("out dir"))
        .join("web")
        .join(format!("{}.gz", relative.trim_start_matches('/')));
    fs::create_dir_all(target.parent().expect("asset parent")).expect("asset directory");
    fs::write(&target, compressed).expect("compressed asset");
    (target, true)
}

/// Vite names build files `name-<8 base64url characters>.ext`; the hash itself may contain `-`.
fn hashed_name(relative: &str) -> bool {
    let name = relative.rsplit('/').next().unwrap_or_default();
    let stem = name
        .rsplit_once('.')
        .map_or(name, |(stem, _)| stem)
        .as_bytes();
    stem.len() > 9
        && stem[stem.len() - 9] == b'-'
        && stem[stem.len() - 8..]
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || *byte == b'_' || *byte == b'-')
}

fn main() {
    let root =
        PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("manifest")).join("../web/dist");
    println!("cargo:rerun-if-changed={}", root.display());
    println!("cargo:rerun-if-env-changed=VIBE_REQUIRE_WEB_ASSETS");
    let mut entries = Vec::new();
    if root.join("index.html").is_file() {
        collect(&root, &root, &mut entries, &mut 0);
    }
    assert!(
        env::var_os("VIBE_REQUIRE_WEB_ASSETS").is_none() || !entries.is_empty(),
        "release requires npm web build before Service"
    );
    fs::write(
        PathBuf::from(env::var_os("OUT_DIR").expect("out dir")).join("web_assets.rs"),
        format!(
            "pub static WEB_ASSETS: &[vibe_remote::WebAsset] = &[{}];",
            entries.join(",")
        ),
    )
    .expect("asset manifest");
}
