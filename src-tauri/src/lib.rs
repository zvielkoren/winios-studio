//! WinIOS Studio Tauri v2 backend.

/// Application entry point.
pub fn run() {
    if let Err(err) = tauri::Builder::default().run(tauri::generate_context!()) {
        eprintln!("failed to start WinIOS Studio: {err}");
        std::process::exit(1);
    }
}
