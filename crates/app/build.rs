//! The app icon and version details in the Windows .exe, so Explorer, the
//! Start menu and the installer's shortcuts show it.

fn main() {
    println!("cargo:rerun-if-changed=../../packaging/icons/icon.ico");
    #[cfg(windows)]
    windows_resources();
}

#[cfg(windows)]
fn windows_resources() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let mut res = winresource::WindowsResource::new();
    res.set_icon("../../packaging/icons/icon.ico")
        .set("ProductName", sloppy_core_api::APP_NAME)
        .set("FileDescription", sloppy_core_api::APP_NAME);
    if let Err(e) = res.compile() {
        // Build scripts report failure by panicking; this is not app code.
        panic!("could not add the icon to the .exe: {e}");
    }
}
