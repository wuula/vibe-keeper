#![cfg_attr(
    all(not(debug_assertions), target_os = "windows"),
    windows_subsystem = "windows"
)]

fn main() {
    if std::env::args().nth(1).as_deref() == Some("--release-metadata") {
        println!(
            "{}",
            serde_json::to_string(&vibe_desktop::release_metadata())
                .expect("serialize release metadata")
        );
        return;
    }
    vibe_desktop::run();
}
