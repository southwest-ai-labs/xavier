#[cfg(feature = "tauri")]
use std::sync::OnceLock;

#[cfg(feature = "tauri")]
use tauri::{AppHandle, Wry};

#[cfg(feature = "tauri")]
static TAURI_APP_HANDLE: OnceLock<AppHandle<Wry>> = OnceLock::new();

#[cfg(feature = "tauri")]
/// Set tauri app handle.
pub fn set_tauri_app_handle(handle: AppHandle<Wry>) {
    let _ = TAURI_APP_HANDLE.set(handle);
}

#[cfg(feature = "tauri")]
/// Get tauri app handle.
pub fn get_tauri_app_handle() -> Option<&'static AppHandle<Wry>> {
    TAURI_APP_HANDLE.get()
}
