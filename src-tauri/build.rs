fn main() {
    // Listing the commands puts them under the access list: without this,
    // every window on a local page could invoke them. They are granted in
    // capabilities/settings.json only.
    let commands = &[
        "settings_state",
        "settings_load",
        "settings_change",
        "settings_check_update",
        "settings_install_update",
        "settings_open_release_page",
        "settings_test_notification",
    ];
    let manifest = tauri_build::AppManifest::new().commands(commands);
    tauri_build::try_build(tauri_build::Attributes::new().app_manifest(manifest))
        .expect("tauri build");
}
