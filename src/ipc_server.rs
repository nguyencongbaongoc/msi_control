use msi_contracts::{TelemetrySnapshot, UiCommand, UiStateInit};
use msi_core::crossbeam_channel::{unbounded, Receiver, Sender};
use msi_core::{default_app_dir, default_config_path, AppConfig};
use msi_ui::{read_ipc_line, write_ipc_line, IpcClientMessage, IpcServerMessage};
use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::io::BufReader;
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const USB_HID_NOTE: &str =
    "0 MSI Mystic Light USB HID devices (VID_1462 / VID_0DB0) detected; RGB out of MVP scope.";
const MAX_IPC_CLIENTS: usize = 4;
const IPC_AUTH_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone)]
pub struct SharedRuntimeState {
    pub fan_write_enabled: bool,
    pub enable_fan_write_requested: bool,
    pub board_verified: bool,
    pub power_plans: Vec<msi_contracts::PowerPlanInfo>,
    pub latest_snapshot: Option<TelemetrySnapshot>,
    pub config_path: String,
    pub log_path: String,
}

impl SharedRuntimeState {
    pub fn build_state_init(&self) -> UiStateInit {
        let cfg = AppConfig::load_or_default(&default_config_path()).unwrap_or_default();
        let active_profile = self
            .latest_snapshot
            .as_ref()
            .map(|s| s.active_profile)
            .unwrap_or(cfg.active_profile);

        let super_io_chip = self
            .latest_snapshot
            .as_ref()
            .and_then(|s| s.super_io_chip.clone());

        UiStateInit {
            active_profile,
            curve: cfg.curve,
            polling: cfg.polling,
            power_plans: self.power_plans.clone(),
            fan_write_enabled: self.fan_write_enabled,
            enable_fan_write_requested: self.enable_fan_write_requested,
            board_verified: self.board_verified,
            super_io_chip,
            ui_settings: cfg.ui,
            log_path: self.log_path.clone(),
            config_path: self.config_path.clone(),
            usb_hid_notes: USB_HID_NOTE.to_string(),
            latest_snapshot: self.latest_snapshot.clone(),
        }
    }
}

pub struct IpcServerHandle {
    pub addr: String,
    pub token: String,
    snapshot_tx: Sender<IpcServerMessage>,
    shutdown: Arc<AtomicBool>,
    accept_thread: Option<JoinHandle<()>>,
}

impl IpcServerHandle {
    pub fn spawn(
        shared: Arc<Mutex<SharedRuntimeState>>,
        cmd_tx: Sender<UiCommand>,
    ) -> std::io::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        listener.set_nonblocking(true)?;
        let addr = listener.local_addr()?.to_string();
        let token = generate_ephemeral_token();
        let shutdown = Arc::new(AtomicBool::new(false));

        let (snapshot_tx, snapshot_rx) = unbounded::<IpcServerMessage>();
        let clients: Arc<Mutex<Vec<Sender<IpcServerMessage>>>> = Arc::new(Mutex::new(Vec::new()));

        let clients_for_broadcaster = Arc::clone(&clients);
        let shutdown_for_broadcaster = Arc::clone(&shutdown);
        thread::Builder::new()
            .name("msi-ipc-broadcaster".to_string())
            .spawn(move || {
                run_broadcaster(snapshot_rx, clients_for_broadcaster, shutdown_for_broadcaster);
            })?;

        let token_clone = token.clone();
        let shutdown_clone = Arc::clone(&shutdown);
        let accept_thread = thread::Builder::new()
            .name("msi-ipc-accept".to_string())
            .spawn(move || {
                while !shutdown_clone.load(Ordering::Acquire) {
                    match listener.accept() {
                        Ok((stream, _peer)) => {
                            let _ = stream.set_nonblocking(false);
                            let _ = stream.set_nodelay(true);
                            let shared_c = Arc::clone(&shared);
                            let cmd_tx_c = cmd_tx.clone();
                            let clients_c = Arc::clone(&clients);
                            let tok_c = token_clone.clone();
                            let shut_c = Arc::clone(&shutdown_clone);
                            let _ = thread::Builder::new()
                                .name("msi-ipc-client".to_string())
                                .spawn(move || {
                                    handle_client(stream, &tok_c, shared_c, cmd_tx_c, clients_c, shut_c);
                                });
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(50));
                        }
                        Err(err) => {
                            tracing::warn!(%err, "IPC listener accept error");
                            thread::sleep(Duration::from_millis(100));
                        }
                    }
                }
            })?;

        Ok(Self {
            addr,
            token,
            snapshot_tx,
            shutdown,
            accept_thread: Some(accept_thread),
        })
    }

    pub fn broadcast_snapshot(&self, snapshot: TelemetrySnapshot) {
        let _ = self.snapshot_tx.send(IpcServerMessage::Snapshot(snapshot));
    }

    pub fn shutdown(mut self) {
        self.shutdown.store(true, Ordering::Release);
        let _ = self.snapshot_tx.send(IpcServerMessage::Shutdown);
        if let Some(handle) = self.accept_thread.take() {
            let _ = handle.join();
        }
    }
}

fn run_broadcaster(
    rx: Receiver<IpcServerMessage>,
    clients: Arc<Mutex<Vec<Sender<IpcServerMessage>>>>,
    shutdown: Arc<AtomicBool>,
) {
    while let Ok(msg) = rx.recv() {
        let is_shutdown = matches!(msg, IpcServerMessage::Shutdown);
        if let Ok(mut list) = clients.lock() {
            list.retain(|tx| tx.send(msg.clone()).is_ok());
        }
        if is_shutdown || shutdown.load(Ordering::Acquire) {
            break;
        }
    }
}

fn handle_client(
    stream: TcpStream,
    expected_token: &str,
    shared: Arc<Mutex<SharedRuntimeState>>,
    cmd_tx: Sender<UiCommand>,
    clients: Arc<Mutex<Vec<Sender<IpcServerMessage>>>>,
    shutdown: Arc<AtomicBool>,
) {
    let Ok(writer_stream) = stream.try_clone() else {
        return;
    };
    let _ = stream.set_read_timeout(Some(IPC_AUTH_TIMEOUT));
    let mut reader = BufReader::new(stream);

    // First message must be Auth with matching per-session token.
    match read_ipc_line::<_, IpcClientMessage>(&mut reader) {
        Ok(Some(IpcClientMessage::Auth { token })) if constant_time_eq(&token, expected_token) => {}
        _ => {
            let mut w = writer_stream;
            let _ = write_ipc_line(
                &mut w,
                &IpcServerMessage::Error {
                    message: "unauthorized IPC client".to_string(),
                },
            );
            let _ = w.shutdown(Shutdown::Both);
            return;
        }
    }
    let _ = reader.get_ref().set_read_timeout(None);

    let state_init = match shared.lock() {
        Ok(guard) => guard.build_state_init(),
        Err(_) => return,
    };

    let (client_tx, client_rx) = unbounded::<IpcServerMessage>();
    if let Ok(mut list) = clients.lock() {
        if list.len() >= MAX_IPC_CLIENTS {
            let mut w = writer_stream;
            let _ = write_ipc_line(
                &mut w,
                &IpcServerMessage::Error {
                    message: "too many concurrent IPC UI clients".to_string(),
                },
            );
            let _ = w.shutdown(Shutdown::Both);
            return;
        }
        list.push(client_tx);
    }

    let writer_handle = thread::Builder::new()
        .name("msi-ipc-writer".to_string())
        .spawn(move || {
            let mut w = writer_stream;
            if write_ipc_line(&mut w, &IpcServerMessage::StateInit(state_init)).is_err() {
                return;
            }
            while let Ok(msg) = client_rx.recv() {
                let is_shutdown = matches!(msg, IpcServerMessage::Shutdown);
                if write_ipc_line(&mut w, &msg).is_err() || is_shutdown {
                    let _ = w.shutdown(Shutdown::Both);
                    break;
                }
            }
        });

    while !shutdown.load(Ordering::Acquire) {
        match read_ipc_line::<_, IpcClientMessage>(&mut reader) {
            Ok(Some(IpcClientMessage::Command(cmd))) => {
                let should_break = matches!(cmd, UiCommand::SetUiVisible(false) | UiCommand::Shutdown);
                let _ = cmd_tx.send(cmd);
                if should_break {
                    break;
                }
            }
            Ok(Some(IpcClientMessage::Auth { .. })) => {}
            Ok(None) | Err(_) => break,
        }
    }

    if let Ok(handle) = writer_handle {
        drop(handle);
    }
}

fn generate_ephemeral_token() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let pid = std::process::id() as u64;
    let h1 = {
        let mut h = RandomState::new().build_hasher();
        h.write_u128(nanos);
        h.write_u64(pid);
        h.finish()
    };
    let h2 = {
        let mut h = RandomState::new().build_hasher();
        h.write_u64(h1);
        h.write_u128(nanos ^ 0x9E37_79B9_7F4A_7C15);
        h.finish()
    };
    format!("{h1:016x}{h2:016x}")
}

fn constant_time_eq(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    if ab.len() != bb.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in ab.iter().zip(bb.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

pub fn default_log_dir() -> std::path::PathBuf {
    default_app_dir().join("logs")
}
