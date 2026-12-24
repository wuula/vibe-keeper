fn main() {
    println!("cargo:rerun-if-env-changed=VIBE_UPDATE_REPOSITORY");
    tauri_build::build();
}
