use crate::clipboard::{ClipboardCommand, WakeHandle};
use crate::paste;
use crate::storage::{ClipHistory, ClipItem};
use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

#[derive(Debug, Serialize, Deserialize)]
pub enum Request {
    Ping,
    List,
    Select { id: u64, auto_paste: bool },
    Delete { id: u64 },
    Clear,
}

#[derive(Debug, Serialize, Deserialize)]
pub enum Response {
    Ok,
    Items(Vec<ClipItem>),
    Error(String),
}

pub fn socket_path() -> PathBuf {
    if let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR") {
        PathBuf::from(dir).join("clipbox.sock")
    } else {
        let uid = unsafe { libc::geteuid() };
        PathBuf::from(format!("/tmp/clipbox-{uid}.sock"))
    }
}

pub fn ui_pid_path() -> PathBuf {
    if let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR") {
        PathBuf::from(dir).join("clipbox-ui.pid")
    } else {
        let uid = unsafe { libc::geteuid() };
        PathBuf::from(format!("/tmp/clipbox-ui-{uid}.pid"))
    }
}

pub fn send_request(req: &Request) -> Result<Response, String> {
    let path = socket_path();
    let mut stream = UnixStream::connect(&path).map_err(|e| {
        format!(
            "Không kết nối được daemon clipbox ({}): {e}. Hãy chạy `clipbox daemon` trước.",
            path.display()
        )
    })?;
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .map_err(|e| e.to_string())?;

    let mut payload = serde_json::to_string(req).map_err(|e| e.to_string())?;
    payload.push('\n');
    stream
        .write_all(payload.as_bytes())
        .map_err(|e| e.to_string())?;
    stream.flush().map_err(|e| e.to_string())?;

    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).map_err(|e| e.to_string())?;
    serde_json::from_str(&line).map_err(|e| format!("Phản hồi IPC không hợp lệ: {e}"))
}

pub fn run_ipc_server(
    history: Arc<Mutex<ClipHistory>>,
    cmd_tx: mpsc::Sender<ClipboardCommand>,
    wake: WakeHandle,
) -> Result<(), String> {
    let path = socket_path();
    if path.exists() {
        // Check if another daemon is alive
        if send_request(&Request::Ping).is_ok() {
            return Err("Daemon clipbox đang chạy rồi.".to_string());
        }
        let _ = std::fs::remove_file(&path);
    }

    let listener = UnixListener::bind(&path)
        .map_err(|e| format!("Không thể bind socket {}: {e}", path.display()))?;

    // Restrict socket permissions to owner only (0600)
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }

    for stream in listener.incoming() {
        let Ok(mut stream) = stream else { continue };
        let mut line = String::new();
        {
            let mut reader = BufReader::new(&stream);
            if reader.read_line(&mut line).is_err() {
                continue;
            }
        }

        let resp = match serde_json::from_str::<Request>(&line) {
            Ok(Request::Ping) => Response::Ok,
            Ok(Request::List) => {
                let hist = history.lock().unwrap();
                Response::Items(hist.items.clone())
            }
            Ok(Request::Select { id, auto_paste }) => {
                let item = {
                    let hist = history.lock().unwrap();
                    hist.get(id)
                };
                if let Some(item) = item {
                    let _ = cmd_tx.send(ClipboardCommand::SetItem(item));
                    wake.wake();
                    if auto_paste {
                        // Spawn background thread to send Ctrl+V after popup closes & focus returns
                        std::thread::spawn(|| {
                            std::thread::sleep(Duration::from_millis(140));
                            if let Err(e) = paste::trigger_ctrl_v() {
                                eprintln!("clipbox auto-paste: {e}");
                            }
                        });
                    }
                    Response::Ok
                } else {
                    Response::Error(format!("Không tìm thấy mục #{id}"))
                }
            }
            Ok(Request::Delete { id }) => {
                let mut hist = history.lock().unwrap();
                if hist.delete(id) {
                    let _ = hist.save();
                }
                Response::Ok
            }
            Ok(Request::Clear) => {
                let mut hist = history.lock().unwrap();
                hist.clear();
                let _ = hist.save();
                Response::Ok
            }
            Err(e) => Response::Error(format!("Yêu cầu không hợp lệ: {e}")),
        };

        if let Ok(mut out) = serde_json::to_string(&resp) {
            out.push('\n');
            let _ = stream.write_all(out.as_bytes());
            let _ = stream.flush();
        }
    }

    Ok(())
}
