fn main() {
    // Windows: tray-icon/muda import TaskDialogIndirect (comctl32 v6), so embed
    // a Common Controls v6 manifest into the daemon binary.
    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        embed_manifest::embed_manifest(embed_manifest::new_manifest("Hushbox.Daemon"))
            .expect("unable to embed manifest");
    }
    // Windows: embed the app icon and version info, so Explorer, Task Manager
    // and the startup-apps list show the Hushbox icon and name.
    #[cfg(windows)]
    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        println!("cargo:rerun-if-changed=icon.rc");
        println!("cargo:rerun-if-changed=../../src-tauri/icons/icon.ico");
        let version = ["MAJOR", "MINOR", "PATCH"].map(|part| {
            let value = std::env::var(format!("CARGO_PKG_VERSION_{part}")).expect("set by Cargo");
            format!("HUSHBOX_VERSION_{part}={value}")
        });
        embed_resource::compile("icon.rc", embed_resource::ParamsMacros(&version))
            .manifest_required()
            .expect("unable to embed app icon");
    }
    println!("cargo:rerun-if-changed=build.rs");
}
