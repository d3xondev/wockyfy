// Windows: put the app icon and version info into wockyfy.exe (Explorer,
// taskbar, Alt+Tab). Nothing to do on other platforms.
fn main() {
    println!("cargo:rerun-if-changed=assets/icon.ico");
    #[cfg(windows)]
    {
        if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
            let mut res = winresource::WindowsResource::new();
            res.set_icon("assets/icon.ico");
            res.set("ProductName", "WOCKYFY");
            res.set("FileDescription", "WOCKYFY music player");
            if let Err(e) = res.compile() {
                println!("cargo:warning=couldn't embed the Windows icon: {e}");
            }
        }
    }
}
