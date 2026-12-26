//! Windows: the window program's icon (taskbar, Task Manager) and file description.

fn main() {
    #[cfg(windows)]
    {
        let mut resource = tauri_winres::WindowsResource::new();
        resource.set_icon("../hearthsync-app/icons/icon.ico");
        resource.set("FileDescription", "HearthSync settings");
        resource.set("ProductName", "HearthSync");
        if let Err(e) = resource.compile() {
            println!("cargo:warning=no icon for the window program: {e}");
        }
    }
}
