//! Lightweight system tray and lazy on-demand egui window for `msi_lite`.
//!
//! Architecture summary:
//! - The Tray process runs [`run_tray_loop`] on its main thread using a native Win32
//!   `GetMessageW`/`DispatchMessageW` loop with zero polling (`0%` idle CPU, ~5–15 MB RAM).
//! - Opening the dashboard spawns `msi_lite.exe --ui-window`, which calls [`run_egui_window`]
//!   and connects back over localhost TCP using the JSON-lines protocol in [`ipc`].
//! - Closing the dashboard window (`X`) sends [`msi_contracts::UiCommand::SetUiVisible(false)`]
//!   and tears down the `eframe` / `glow` render loop and process completely.

pub mod error;
pub mod ipc;
pub mod tray;
pub mod window;

pub use error::UiError;
pub use ipc::{
    IpcClientMessage, IpcServerMessage, decode_ipc_line, encode_ipc_line, read_ipc_line,
    write_ipc_line,
};
pub use tray::{TrayUpdateHandle, TrayUpdateReceiver, format_tray_tooltip, run_tray_loop, tray_channel};
pub use window::run_egui_window;

pub fn ui_ready() -> bool {
    true
}
