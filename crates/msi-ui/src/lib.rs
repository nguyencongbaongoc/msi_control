//! Lightweight system tray and lazy on-demand egui window for `msi_lite`.
//!
//! Architecture summary:
//! - The Tray process runs [`run_tray_loop`] on its main thread using a native Win32
//!   `GetMessageW`/`DispatchMessageW` loop with zero polling (`0%` idle CPU, ~5–15 MB RAM).
//! - Opening the dashboard spawns `msi_lite.exe --ui-window`, which calls [`run_egui_window`]
//!   and connects back over localhost TCP using the JSON-lines protocol in [`ipc`].
//! - Closing the dashboard window (`X` or `Thu gọn Tray`) sends
//!   [`msi_contracts::UiCommand::SetUiVisible(false)`] and tears down the `eframe` / `glow`
//!   render loop and process completely.

pub(crate) mod elevate;
pub mod error;
pub mod icons;
pub mod ipc;
pub mod theme;
pub mod tray;
pub(crate) mod widgets;
pub mod window;

pub use error::UiError;
pub use ipc::{
    IpcClientMessage, IpcServerMessage, decode_ipc_line, encode_ipc_line, read_ipc_line,
    write_ipc_line,
};
pub use tray::{
    TrayStatus, TrayUpdateHandle, TrayUpdateReceiver, classify_tray_status, format_tray_tooltip,
    run_tray_loop, tray_channel,
};
pub use window::{run_egui_capture, run_egui_window};

pub fn ui_ready() -> bool {
    true
}
