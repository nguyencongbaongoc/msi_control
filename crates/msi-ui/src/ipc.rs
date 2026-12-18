use crate::error::UiError;
use msi_contracts::{TelemetrySnapshot, UiCommand, UiStateInit};
use serde::{Deserialize, Serialize};
use std::io::{BufRead, Read, Write};

const MAX_IPC_LINE_BYTES: u64 = 64 * 1024;

/// Messages sent from the `--ui-window` client process to the tray IPC server.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "payload")]
pub enum IpcClientMessage {
    /// First message sent on connect to authenticate against the per-session token.
    Auth { token: String },
    /// User interaction forwarded to the core scheduler.
    Command(UiCommand),
}

/// Messages sent from the tray IPC server to the `--ui-window` client process.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "payload")]
pub enum IpcServerMessage {
    /// Initial configuration and latest snapshot sent immediately after authentication.
    StateInit(UiStateInit),
    /// Live telemetry update pushed on each scheduler tick.
    Snapshot(TelemetrySnapshot),
    /// Non-fatal error message from the IPC server or command handler.
    Error { message: String },
    /// Notification that the tray process is exiting and the UI window should close.
    Shutdown,
}

/// Serializes any IPC message into a single newline-terminated JSON line.
pub fn encode_ipc_line<T: Serialize>(msg: &T) -> Result<String, UiError> {
    let mut line = serde_json::to_string(msg)?;
    line.push('\n');
    Ok(line)
}

/// Deserializes a single JSON line into an IPC message, ignoring surrounding whitespace.
pub fn decode_ipc_line<T: for<'de> Deserialize<'de>>(line: &str) -> Result<T, UiError> {
    Ok(serde_json::from_str(line.trim())?)
}

/// Writes one JSON-line message and flushes the stream.
pub fn write_ipc_line<W: Write, T: Serialize>(writer: &mut W, msg: &T) -> Result<(), UiError> {
    let line = encode_ipc_line(msg)?;
    writer.write_all(line.as_bytes())?;
    writer.flush()?;
    Ok(())
}

/// Reads the next non-empty JSON line from `reader`. Returns `Ok(None)` on clean EOF.
pub fn read_ipc_line<R: BufRead, T: for<'de> Deserialize<'de>>(
    reader: &mut R,
) -> Result<Option<T>, UiError> {
    let mut buf = String::new();
    loop {
        buf.clear();
        let mut limited = reader.take(MAX_IPC_LINE_BYTES + 1);
        let bytes = limited.read_line(&mut buf)?;
        if bytes == 0 {
            return Ok(None);
        }
        if (bytes as u64) > MAX_IPC_LINE_BYTES && !buf.ends_with('\n') {
            return Err(UiError::Protocol(format!(
                "IPC line exceeded maximum size ({MAX_IPC_LINE_BYTES} bytes)"
            )));
        }
        if !buf.trim().is_empty() {
            return decode_ipc_line(&buf).map(Some);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use msi_contracts::{
        BackendKind, CurveConfig, FanProfile, PollingConfig, SafetyState, TelemetrySnapshot,
        UiSettings,
    };
    use std::io::Cursor;

    fn sample_snapshot() -> TelemetrySnapshot {
        TelemetrySnapshot {
            timestamp_unix_ms: 1_700_000_000_000,
            cpu_temp_c: Some(52.5),
            mobo_temp_c: Some(38.0),
            cpu_usage_pct: 14.2,
            ram_used_mb: 6400,
            ram_total_mb: 16260,
            fan_rpm: vec![],
            gpu: None,
            active_power_plan: None,
            backend_kind: BackendKind::Hybrid,
            stale_ticks: 0,
            safety_state: SafetyState::ReadOnly,
            active_profile: FanProfile::Balanced,
            target_duty_pct: Some(45),
            fan_write_enabled: false,
            board_verified: false,
            super_io_chip: None,
            conflict_apps: vec![],
            pawnio_ready: false,
            is_admin: false,
            status_note: Some("Read-only mode".to_string()),
        }
    }

    #[test]
    fn client_message_json_line_roundtrip() {
        let auth = IpcClientMessage::Auth {
            token: "secret-123".to_string(),
        };
        let cmd = IpcClientMessage::Command(UiCommand::SetProfile(FanProfile::Gaming));

        let mut wire = Vec::new();
        write_ipc_line(&mut wire, &auth).expect("write auth");
        write_ipc_line(&mut wire, &cmd).expect("write cmd");

        let mut cursor = Cursor::new(wire);
        let decoded_auth: Option<IpcClientMessage> =
            read_ipc_line(&mut cursor).expect("read auth");
        let decoded_cmd: Option<IpcClientMessage> = read_ipc_line(&mut cursor).expect("read cmd");
        let eof: Option<IpcClientMessage> = read_ipc_line(&mut cursor).expect("read eof");

        assert_eq!(decoded_auth, Some(auth));
        assert_eq!(decoded_cmd, Some(cmd));
        assert_eq!(eof, None);
    }

    #[test]
    fn server_message_json_line_roundtrip() {
        let init = IpcServerMessage::StateInit(UiStateInit {
            active_profile: FanProfile::Balanced,
            curve: CurveConfig::default(),
            polling: PollingConfig::default(),
            power_plans: vec![],
            fan_write_enabled: false,
            enable_fan_write_requested: false,
            board_verified: false,
            super_io_chip: Some("Nuvoton NCT6687D".to_string()),
            ui_settings: UiSettings::default(),
            log_path: "logs/msi_lite.log".to_string(),
            config_path: "config/msi_lite.toml".to_string(),
            usb_hid_notes: "0 MSI Mystic Light USB HID devices detected".to_string(),
            latest_snapshot: Some(sample_snapshot()),
        });
        let snap = IpcServerMessage::Snapshot(sample_snapshot());

        let mut wire = Vec::new();
        write_ipc_line(&mut wire, &init).expect("write init");
        write_ipc_line(&mut wire, &snap).expect("write snap");
        write_ipc_line(&mut wire, &IpcServerMessage::Shutdown).expect("write shutdown");

        let mut cursor = Cursor::new(wire);
        assert_eq!(read_ipc_line(&mut cursor).unwrap(), Some(init));
        assert_eq!(read_ipc_line(&mut cursor).unwrap(), Some(snap));
        assert_eq!(
            read_ipc_line::<_, IpcServerMessage>(&mut cursor).unwrap(),
            Some(IpcServerMessage::Shutdown)
        );
    }
}
