use crate::error::UiError;
use msi_contracts::{FanProfile, TelemetrySnapshot, UiCommand};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, TrayIcon, TrayIconBuilder, TrayIconEvent};

#[cfg(windows)]
const WM_APP_TRAY_UPDATE: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 1;
#[cfg(windows)]
const WM_APP_TRAY_QUIT: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 2;

const MAX_TOOLTIP_CHARS: usize = 127;

#[derive(Default)]
struct TraySharedState {
    thread_id: AtomicU32,
    quit_requested: AtomicBool,
    latest_snapshot: Mutex<Option<TelemetrySnapshot>>,
}

/// Thread-safe handle used by the background scheduler to push snapshot updates
/// and wake the Win32 tray message loop with zero polling.
#[derive(Clone)]
pub struct TrayUpdateHandle {
    shared: Arc<TraySharedState>,
}

/// Receiver half passed into [`run_tray_loop`].
pub struct TrayUpdateReceiver {
    shared: Arc<TraySharedState>,
}

/// Creates a paired `(TrayUpdateHandle, TrayUpdateReceiver)` for the tray message loop.
pub fn tray_channel() -> (TrayUpdateHandle, TrayUpdateReceiver) {
    let shared = Arc::new(TraySharedState::default());
    (
        TrayUpdateHandle {
            shared: Arc::clone(&shared),
        },
        TrayUpdateReceiver { shared },
    )
}

impl TrayUpdateHandle {
    /// Stores the latest telemetry snapshot and wakes the tray thread immediately.
    pub fn send_snapshot(&self, snapshot: TelemetrySnapshot) {
        if let Ok(mut guard) = self.shared.latest_snapshot.lock() {
            *guard = Some(snapshot);
        }
        self.post_wake_message(false);
    }

    /// Signals the tray message loop to exit cleanly.
    pub fn request_quit(&self) {
        self.shared.quit_requested.store(true, Ordering::Release);
        self.post_wake_message(true);
    }

    #[cfg(windows)]
    fn post_wake_message(&self, quit: bool) {
        let tid = self.shared.thread_id.load(Ordering::Acquire);
        if tid != 0 {
            let msg = if quit {
                WM_APP_TRAY_QUIT
            } else {
                WM_APP_TRAY_UPDATE
            };
            unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::PostThreadMessageW(
                    tid,
                    msg,
                    windows::Win32::Foundation::WPARAM(0),
                    windows::Win32::Foundation::LPARAM(0),
                );
            }
        }
    }

    #[cfg(not(windows))]
    fn post_wake_message(&self, _quit: bool) {}
}

/// Formats the tray icon tooltip string: `CPU {t}°C | GPU {g}°C | {Profile} | {Mode}`.
pub fn format_tray_tooltip(snapshot: &TelemetrySnapshot) -> String {
    let cpu = format_temp(snapshot.cpu_temp_c);
    let gpu = format_temp(snapshot.gpu.as_ref().and_then(|g| g.temp_c));
    let profile = format_profile_name(snapshot.active_profile);
    let mode = if snapshot.fan_write_enabled {
        "Active"
    } else {
        "Read-Only"
    };
    truncate_tooltip(format!("CPU {cpu} | GPU {gpu} | {profile} | {mode}"))
}

fn format_temp(temp: Option<f32>) -> String {
    match temp {
        Some(v) if v.is_finite() => format!("{v:.0}°C"),
        _ => "N/A".to_string(),
    }
}

fn format_profile_name(profile: FanProfile) -> &'static str {
    match profile {
        FanProfile::Silent => "Silent",
        FanProfile::Balanced => "Balanced",
        FanProfile::Gaming => "Gaming",
        FanProfile::BiosAuto => "BIOS Auto",
        FanProfile::Custom => "Custom",
    }
}

fn mode_menu_label(fan_write_enabled: bool) -> &'static str {
    if fan_write_enabled {
        "Mode: Active"
    } else {
        "Mode: Read-Only"
    }
}

fn truncate_tooltip(mut text: String) -> String {
    if text.chars().count() > MAX_TOOLTIP_CHARS {
        text = text.chars().take(MAX_TOOLTIP_CHARS).collect();
    }
    text
}

/// Generates a 32x32 RGBA tray icon procedurally in memory (no external `.ico` file required).
fn build_procedural_tray_icon() -> Result<Icon, UiError> {
    const SIZE: usize = 32;
    let mut rgba = vec![0u8; SIZE * SIZE * 4];
    let center = (SIZE as f32 - 1.0) / 2.0;

    for y in 0..SIZE {
        for x in 0..SIZE {
            let idx = (y * SIZE + x) * 4;
            let dx = x as f32 - center;
            let dy = y as f32 - center;
            let dist = (dx * dx + dy * dy).sqrt();

            // Rounded dark badge background
            let corner_dist = dx.abs().max(dy.abs());
            let in_rounded_box =
                corner_dist <= 14.5 && !((dx.abs() > 11.0 && dy.abs() > 11.0) && dist > 15.8);

            if !in_rounded_box {
                continue;
            }

            let is_border =
                corner_dist >= 13.0 || (dx.abs() > 10.5 && dy.abs() > 10.5 && dist > 14.4);
            if is_border {
                // Crisp cyan-blue accent border (#38BDF8)
                rgba[idx] = 56;
                rgba[idx + 1] = 189;
                rgba[idx + 2] = 248;
                rgba[idx + 3] = 255;
                continue;
            }

            // Inner 4-blade fan rotor motif
            let angle = dy.atan2(dx);
            let blade_wave = (angle * 4.0 + dist * 0.22).sin();
            let in_hub = dist <= 3.1;
            let in_blade = (3.4..=10.8).contains(&dist) && blade_wave > 0.25;

            if in_hub {
                rgba[idx] = 248;
                rgba[idx + 1] = 250;
                rgba[idx + 2] = 252;
                rgba[idx + 3] = 255;
            } else if in_blade {
                rgba[idx] = 56;
                rgba[idx + 1] = 189;
                rgba[idx + 2] = 248;
                rgba[idx + 3] = 255;
            } else {
                // Slate background (#121826)
                rgba[idx] = 18;
                rgba[idx + 1] = 24;
                rgba[idx + 2] = 38;
                rgba[idx + 3] = 255;
            }
        }
    }

    Icon::from_rgba(rgba, SIZE as u32, SIZE as u32).map_err(|e| UiError::Tray(e.to_string()))
}

struct TrayMenuHandles {
    open_dashboard: MenuItem,
    silent: CheckMenuItem,
    balanced: CheckMenuItem,
    gaming: CheckMenuItem,
    bios_auto: CheckMenuItem,
    mode_status: MenuItem,
    exit_item: MenuItem,
}

impl TrayMenuHandles {
    fn build(
        initial_profile: FanProfile,
        initial_fan_write_enabled: bool,
    ) -> Result<(Menu, Self), UiError> {
        let menu = Menu::new();
        let open_dashboard = MenuItem::new("Mở bảng điều khiển", true, None);
        let silent = CheckMenuItem::new("Silent", true, initial_profile == FanProfile::Silent, None);
        let balanced = CheckMenuItem::new(
            "Balanced",
            true,
            initial_profile == FanProfile::Balanced,
            None,
        );
        let gaming = CheckMenuItem::new("Gaming", true, initial_profile == FanProfile::Gaming, None);
        let bios_auto = CheckMenuItem::new(
            "BIOS Auto",
            true,
            initial_profile == FanProfile::BiosAuto,
            None,
        );
        let mode_status =
            MenuItem::new(mode_menu_label(initial_fan_write_enabled), false, None);
        let exit_item = MenuItem::new("Thoát (Trả quạt về BIOS Auto)", true, None);

        let sep1 = PredefinedMenuItem::separator();
        let sep2 = PredefinedMenuItem::separator();
        let sep3 = PredefinedMenuItem::separator();

        menu.append_items(&[
            &open_dashboard,
            &sep1,
            &silent,
            &balanced,
            &gaming,
            &bios_auto,
            &sep2,
            &mode_status,
            &sep3,
            &exit_item,
        ])
        .map_err(|e| UiError::Tray(e.to_string()))?;

        Ok((
            menu,
            Self {
                open_dashboard,
                silent,
                balanced,
                gaming,
                bios_auto,
                mode_status,
                exit_item,
            },
        ))
    }

    fn sync_profile(&self, profile: FanProfile) {
        self.silent.set_checked(profile == FanProfile::Silent);
        self.balanced.set_checked(profile == FanProfile::Balanced);
        self.gaming.set_checked(profile == FanProfile::Gaming);
        self.bios_auto.set_checked(profile == FanProfile::BiosAuto);
    }

    fn apply_snapshot(&self, tray_icon: &TrayIcon, snapshot: &TelemetrySnapshot) {
        self.sync_profile(snapshot.active_profile);
        self.mode_status
            .set_text(mode_menu_label(snapshot.fan_write_enabled));
        let tooltip = format_tray_tooltip(snapshot);
        if let Err(err) = tray_icon.set_tooltip(Some(tooltip)) {
            tracing::warn!("failed to update tray tooltip: {err}");
        }
    }
}

/// Runs the native Win32 system tray message loop on the current (main) thread.
///
/// This blocks in `GetMessageW` with zero polling until either a Windows tray/menu
/// event arrives or [`TrayUpdateHandle`] posts a thread wake message.
#[cfg(windows)]
pub fn run_tray_loop(
    initial_profile: FanProfile,
    initial_fan_write_enabled: bool,
    receiver: TrayUpdateReceiver,
    mut on_open_dashboard: Box<dyn FnMut() + Send>,
    mut on_command: Box<dyn FnMut(UiCommand) + Send>,
) -> Result<(), UiError> {
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, GetMessageW, MSG, PM_NOREMOVE, PeekMessageW, PostQuitMessage,
        TranslateMessage,
    };

    let (menu, handles) = TrayMenuHandles::build(initial_profile, initial_fan_write_enabled)?;
    let icon = build_procedural_tray_icon()?;
    let initial_tooltip = format!(
        "CPU N/A | GPU N/A | {} | {}",
        format_profile_name(initial_profile),
        if initial_fan_write_enabled {
            "Active"
        } else {
            "Read-Only"
        }
    );

    let tray_icon = TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_menu_on_left_click(false)
        .with_tooltip(initial_tooltip)
        .with_icon(icon)
        .build()
        .map_err(|e| UiError::Tray(e.to_string()))?;

    // Ensure the thread message queue exists before publishing the thread ID.
    let mut msg = MSG::default();
    unsafe {
        let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
        let tid = GetCurrentThreadId();
        receiver.shared.thread_id.store(tid, Ordering::Release);
    }

    // Apply any snapshot sent before the message loop published its thread ID.
    if let Ok(mut guard) = receiver.shared.latest_snapshot.lock() {
        if let Some(snapshot) = guard.take() {
            handles.apply_snapshot(&tray_icon, &snapshot);
        }
    }

    if receiver.shared.quit_requested.load(Ordering::Acquire) {
        receiver.shared.thread_id.store(0, Ordering::Release);
        return Ok(());
    }

    let mut should_exit = false;
    while !should_exit {
        let ret = unsafe { GetMessageW(&mut msg, None, 0, 0) };
        if ret.0 <= 0 {
            break;
        }

        match msg.message {
            WM_APP_TRAY_UPDATE => {
                if let Ok(mut guard) = receiver.shared.latest_snapshot.lock() {
                    if let Some(snapshot) = guard.take() {
                        handles.apply_snapshot(&tray_icon, &snapshot);
                    }
                }
            }
            WM_APP_TRAY_QUIT => {
                unsafe { PostQuitMessage(0) };
                break;
            }
            _ => unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            },
        }

        while let Ok(event) = MenuEvent::receiver().try_recv() {
            if event.id == handles.open_dashboard.id() {
                on_open_dashboard();
            } else if event.id == handles.silent.id() {
                handles.sync_profile(FanProfile::Silent);
                on_command(UiCommand::SetProfile(FanProfile::Silent));
            } else if event.id == handles.balanced.id() {
                handles.sync_profile(FanProfile::Balanced);
                on_command(UiCommand::SetProfile(FanProfile::Balanced));
            } else if event.id == handles.gaming.id() {
                handles.sync_profile(FanProfile::Gaming);
                on_command(UiCommand::SetProfile(FanProfile::Gaming));
            } else if event.id == handles.bios_auto.id() {
                handles.sync_profile(FanProfile::BiosAuto);
                on_command(UiCommand::SetProfile(FanProfile::BiosAuto));
            } else if event.id == handles.exit_item.id() {
                on_command(UiCommand::RestoreBiosAuto);
                on_command(UiCommand::Shutdown);
                should_exit = true;
                unsafe { PostQuitMessage(0) };
                break;
            }
        }

        while let Ok(event) = TrayIconEvent::receiver().try_recv() {
            if matches!(
                event,
                TrayIconEvent::DoubleClick {
                    button: MouseButton::Left,
                    ..
                }
            ) {
                on_open_dashboard();
            }
        }

        if receiver.shared.quit_requested.load(Ordering::Acquire) {
            unsafe { PostQuitMessage(0) };
            break;
        }
    }

    receiver.shared.thread_id.store(0, Ordering::Release);
    drop(tray_icon);
    Ok(())
}

/// Non-Windows placeholder so workspace builds can type-check on any target.
#[cfg(not(windows))]
pub fn run_tray_loop(
    _initial_profile: FanProfile,
    _initial_fan_write_enabled: bool,
    _receiver: TrayUpdateReceiver,
    _on_open_dashboard: Box<dyn FnMut() + Send>,
    _on_command: Box<dyn FnMut(UiCommand) + Send>,
) -> Result<(), UiError> {
    Err(UiError::Tray(
        "native Win32 tray loop is only supported on Windows".to_string(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use msi_contracts::{BackendKind, GpuMetrics, SafetyState};

    #[test]
    fn tooltip_formats_present_and_missing_sensors() {
        let mut snap = TelemetrySnapshot {
            timestamp_unix_ms: 0,
            cpu_temp_c: Some(54.2),
            mobo_temp_c: None,
            cpu_usage_pct: 12.0,
            ram_used_mb: 4000,
            ram_total_mb: 16000,
            fan_rpm: vec![],
            gpu: Some(GpuMetrics {
                name: "GTX 1660 Ti".to_string(),
                temp_c: Some(59.0),
                utilization_pct: Some(3),
                vram_used_mb: Some(512),
                vram_total_mb: Some(6144),
                clock_mhz: Some(300),
                power_w: Some(15.2),
                fan_pct: Some(0),
                fan_rpm: Some(0),
            }),
            active_power_plan: None,
            backend_kind: BackendKind::Hybrid,
            stale_ticks: 0,
            safety_state: SafetyState::ReadOnly,
            active_profile: FanProfile::Balanced,
            target_duty_pct: None,
            fan_write_enabled: false,
            board_verified: false,
            super_io_chip: None,
            conflict_apps: vec![],
            status_note: None,
        };

        assert_eq!(
            format_tray_tooltip(&snap),
            "CPU 54°C | GPU 59°C | Balanced | Read-Only"
        );

        snap.cpu_temp_c = None;
        snap.gpu = None;
        snap.active_profile = FanProfile::BiosAuto;
        snap.fan_write_enabled = true;
        assert_eq!(
            format_tray_tooltip(&snap),
            "CPU N/A | GPU N/A | BIOS Auto | Active"
        );
    }

    #[test]
    fn procedural_icon_builds_valid_32x32_rgba() {
        let icon = build_procedural_tray_icon().expect("icon should build");
        drop(icon);
    }
}
