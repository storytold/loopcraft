fn main() -> std::io::Result<()> {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") && std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("gnu") {
        // GNU ld does not process MSVC manifest directives. The CLI and its test
        // binaries import TaskDialog and TaskDialogIndirect before main runs.
        println!("cargo:rerun-if-changed=windows-gnu.manifest");
        winresource::WindowsResource::new().set_manifest_file("windows-gnu.manifest").compile()?;
    }
    Ok(())
}
