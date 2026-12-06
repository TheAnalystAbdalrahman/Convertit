fn main() -> Result<(), Box<dyn std::error::Error>> {
    tauri_build::try_build(tauri_build::Attributes::new().app_manifest(
        tauri_build::AppManifest::new().commands(&[
            "get_app_info",
            "choose_input_files",
            "set_input_workspace",
            "watch_input_drops",
            "choose_rename_files",
            "preview_renames",
            "inspect_inputs",
            "start_conversion",
            "cancel_conversion",
            "show_conversion_output",
        ]),
    ))?;
    Ok(())
}
