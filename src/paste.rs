use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::fd::AsRawFd;
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use zbus::blocking::{Connection, MessageIterator, Proxy};
use zbus::zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value};

const EV_SYN: u16 = 0x00;
const EV_KEY: u16 = 0x01;
const SYN_REPORT: u16 = 0x00;
const KEY_LEFTCTRL: u16 = 29;
const KEY_V: u16 = 47;

// Linux uinput ioctl numbers (x86_64)
const UI_DEV_CREATE: libc::c_ulong = 0x5501;
const UI_DEV_DESTROY: libc::c_ulong = 0x5502;
const UI_DEV_SETUP: libc::c_ulong = 0x405c_5503;
const UI_SET_EVBIT: libc::c_ulong = 0x4004_5564;
const UI_SET_KEYBIT: libc::c_ulong = 0x4004_5565;

const BUS_VIRTUAL: u16 = 0x06;

#[repr(C)]
struct InputId {
    bustype: u16,
    vendor: u16,
    product: u16,
    version: u16,
}

#[repr(C)]
struct UinputSetup {
    id: InputId,
    name: [u8; 80],
    ff_effects_max: u32,
}

#[repr(C)]
struct InputEvent {
    tv_sec: libc::time_t,
    tv_usec: libc::suseconds_t,
    type_: u16,
    code: u16,
    value: i32,
}

struct PortalSession {
    conn: Connection,
    session_path: OwnedObjectPath,
}

fn portal_cache() -> &'static Mutex<Option<PortalSession>> {
    static CACHE: OnceLock<Mutex<Option<PortalSession>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(None))
}

fn portal_token_path() -> PathBuf {
    let base = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let home = std::env::var_os("HOME").unwrap_or_default();
            PathBuf::from(home).join(".local/share")
        });
    base.join("clipbox").join("portal_token.txt")
}

/// Triggers Ctrl+V using the best available mechanism on Ubuntu 26 Wayland/X11:
/// 1. Direct /dev/uinput (if writable)
/// 2. GNOME xdg-desktop-portal RemoteDesktop (works natively on Wayland without sudo!)
/// 3. External CLI helpers (ydotool / wtype / xdotool)
pub fn trigger_ctrl_v() -> Result<(), String> {
    if send_ctrl_v_uinput().is_ok() {
        return Ok(());
    }
    if send_ctrl_v_portal().is_ok() {
        return Ok(());
    }
    if run_cmd("ydotool", &["key", "29:1", "47:1", "47:0", "29:0"]) {
        return Ok(());
    }
    if run_cmd("wtype", &["-M", "ctrl", "-k", "v", "-m", "ctrl"]) {
        return Ok(());
    }
    if run_cmd("xdotool", &["key", "--clearmodifiers", "ctrl+v"]) {
        return Ok(());
    }
    Err("Không thể gửi phím Ctrl+V tự động.".to_string())
}

fn send_ctrl_v_portal() -> Result<(), String> {
    let mut guard = portal_cache().lock().unwrap();

    // Try existing live session first
    if let Some(sess) = guard.as_ref() {
        if portal_emit_ctrl_v(&sess.conn, &sess.session_path).is_ok() {
            return Ok(());
        }
        *guard = None;
    }

    // Create/restore a new RemoteDesktop portal session
    let sess = open_portal_session()?;
    let res = portal_emit_ctrl_v(&sess.conn, &sess.session_path);
    if res.is_ok() {
        *guard = Some(sess);
    }
    res
}

fn open_portal_session() -> Result<PortalSession, String> {
    let conn = Connection::session().map_err(|e| format!("D-Bus session error: {e}"))?;
    let proxy = Proxy::new(
        &conn,
        "org.freedesktop.portal.Desktop",
        "/org/freedesktop/portal/desktop",
        "org.freedesktop.portal.RemoteDesktop",
    )
    .map_err(|e| format!("Portal proxy error: {e}"))?;

    let unique = conn
        .unique_name()
        .ok_or_else(|| "No D-Bus unique name".to_string())?
        .as_str()
        .trim_start_matches(':')
        .replace('.', "_");

    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);

    // 1. CreateSession
    let t1 = format!("clipbox_cs_{nonce}");
    let sess_tok = format!("clipbox_s_{nonce}");
    let req1_path = format!("/org/freedesktop/portal/desktop/request/{unique}/{t1}");
    let mut iter1 = subscribe_portal_response(&conn, &req1_path)?;

    let mut opts1: HashMap<&str, Value<'_>> = HashMap::new();
    opts1.insert("handle_token", Value::from(t1.as_str()));
    opts1.insert("session_handle_token", Value::from(sess_tok.as_str()));
    let _: OwnedObjectPath = proxy
        .call("CreateSession", &(opts1,))
        .map_err(|e| format!("CreateSession failed: {e}"))?;

    let (code1, res1) = wait_portal_response(&mut iter1)?;
    if code1 != 0 {
        return Err(format!("CreateSession rejected (code={code1})"));
    }
    let session_str: String = res1
        .get("session_handle")
        .and_then(|v| v.downcast_ref::<String>().ok())
        .ok_or_else(|| "Missing session_handle in CreateSession response".to_string())?;
    let session_path = OwnedObjectPath::try_from(session_str)
        .map_err(|e| format!("Invalid session_handle: {e}"))?;

    // 2. SelectDevices (keyboard only = 1, persist_mode = 2)
    let t2 = format!("clipbox_sd_{nonce}");
    let req2_path = format!("/org/freedesktop/portal/desktop/request/{unique}/{t2}");
    let mut iter2 = subscribe_portal_response(&conn, &req2_path)?;

    let saved_token = fs::read_to_string(portal_token_path())
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let mut opts2: HashMap<&str, Value<'_>> = HashMap::new();
    opts2.insert("handle_token", Value::from(t2.as_str()));
    opts2.insert("types", Value::from(1u32)); // Keyboard
    opts2.insert("persist_mode", Value::from(2u32)); // Persist until explicitly revoked
    if let Some(ref tok) = saved_token {
        opts2.insert("restore_token", Value::from(tok.as_str()));
    }

    let sess_obj = ObjectPath::from(session_path.clone());
    let _: OwnedObjectPath = proxy
        .call("SelectDevices", &(sess_obj.clone(), opts2))
        .map_err(|e| format!("SelectDevices failed: {e}"))?;

    let (code2, _) = wait_portal_response(&mut iter2)?;
    if code2 != 0 {
        return Err(format!("SelectDevices rejected (code={code2})"));
    }

    // 3. Start
    let t3 = format!("clipbox_st_{nonce}");
    let req3_path = format!("/org/freedesktop/portal/desktop/request/{unique}/{t3}");
    let mut iter3 = subscribe_portal_response(&conn, &req3_path)?;

    let mut opts3: HashMap<&str, Value<'_>> = HashMap::new();
    opts3.insert("handle_token", Value::from(t3.as_str()));
    let _: OwnedObjectPath = proxy
        .call("Start", &(sess_obj, "", opts3))
        .map_err(|e| format!("Start failed: {e}"))?;

    let (code3, res3) = wait_portal_response(&mut iter3)?;
    if code3 != 0 {
        return Err(format!("RemoteDesktop Start cancelled/rejected (code={code3})"));
    }

    // Save restore_token so GNOME remembers permission without asking again
    if let Some(new_tok) = res3
        .get("restore_token")
        .and_then(|v| v.downcast_ref::<String>().ok())
        && !new_tok.is_empty()
    {
        let path = portal_token_path();
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let _ = fs::write(&path, new_tok);
    }

    Ok(PortalSession { conn, session_path })
}

fn subscribe_portal_response(conn: &Connection, req_path: &str) -> Result<MessageIterator, String> {
    let rule = zbus::MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .sender("org.freedesktop.portal.Desktop")
        .map_err(|e| e.to_string())?
        .interface("org.freedesktop.portal.Request")
        .map_err(|e| e.to_string())?
        .member("Response")
        .map_err(|e| e.to_string())?
        .path(req_path)
        .map_err(|e| e.to_string())?
        .build();
    MessageIterator::for_match_rule(rule, conn, None).map_err(|e| e.to_string())
}

fn wait_portal_response(
    iter: &mut MessageIterator,
) -> Result<(u32, HashMap<String, OwnedValue>), String> {
    for msg_res in iter {
        let msg = msg_res.map_err(|e| e.to_string())?;
        let body: (u32, HashMap<String, OwnedValue>) =
            msg.body().deserialize().map_err(|e| e.to_string())?;
        return Ok(body);
    }
    Err("Portal Response stream ended unexpectedly".to_string())
}

fn portal_emit_ctrl_v(conn: &Connection, session_path: &OwnedObjectPath) -> Result<(), String> {
    let proxy = Proxy::new(
        conn,
        "org.freedesktop.portal.Desktop",
        "/org/freedesktop/portal/desktop",
        "org.freedesktop.portal.RemoteDesktop",
    )
    .map_err(|e| e.to_string())?;

    let sess = ObjectPath::from(session_path.clone());
    let empty: HashMap<&str, Value<'_>> = HashMap::new();

    proxy
        .call::<_, _, ()>("NotifyKeyboardKeycode", &(sess.clone(), &empty, KEY_LEFTCTRL as i32, 1u32))
        .map_err(|e| e.to_string())?;
    std::thread::sleep(Duration::from_millis(12));

    proxy
        .call::<_, _, ()>("NotifyKeyboardKeycode", &(sess.clone(), &empty, KEY_V as i32, 1u32))
        .map_err(|e| e.to_string())?;
    std::thread::sleep(Duration::from_millis(12));

    proxy
        .call::<_, _, ()>("NotifyKeyboardKeycode", &(sess.clone(), &empty, KEY_V as i32, 0u32))
        .map_err(|e| e.to_string())?;
    std::thread::sleep(Duration::from_millis(12));

    proxy
        .call::<_, _, ()>("NotifyKeyboardKeycode", &(sess, &empty, KEY_LEFTCTRL as i32, 0u32))
        .map_err(|e| e.to_string())?;

    Ok(())
}

fn run_cmd(bin: &str, args: &[&str]) -> bool {
    Command::new(bin)
        .args(args)
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn send_ctrl_v_uinput() -> Result<(), String> {
    let mut file = OpenOptions::new()
        .write(true)
        .open("/dev/uinput")
        .map_err(|e| e.to_string())?;
    let fd = file.as_raw_fd();

    unsafe {
        if libc::ioctl(fd, UI_SET_EVBIT, EV_KEY as libc::c_int) < 0 {
            return Err("UI_SET_EVBIT failed".into());
        }
        if libc::ioctl(fd, UI_SET_KEYBIT, KEY_LEFTCTRL as libc::c_int) < 0 {
            return Err("UI_SET_KEYBIT ctrl failed".into());
        }
        if libc::ioctl(fd, UI_SET_KEYBIT, KEY_V as libc::c_int) < 0 {
            return Err("UI_SET_KEYBIT v failed".into());
        }

        let mut name = [0u8; 80];
        let label = b"clipbox-virtual-kbd";
        name[..label.len()].copy_from_slice(label);

        let setup = UinputSetup {
            id: InputId {
                bustype: BUS_VIRTUAL,
                vendor: 0x1234,
                product: 0x5678,
                version: 1,
            },
            name,
            ff_effects_max: 0,
        };
        if libc::ioctl(fd, UI_DEV_SETUP, &setup) < 0 {
            return Err("UI_DEV_SETUP failed".into());
        }
        if libc::ioctl(fd, UI_DEV_CREATE) < 0 {
            return Err("UI_DEV_CREATE failed".into());
        }
    }

    // Wait briefly so Mutter/libinput registers the virtual keyboard device
    std::thread::sleep(Duration::from_millis(80));

    let write_ev = |f: &mut std::fs::File, type_: u16, code: u16, value: i32| {
        let ev = InputEvent {
            tv_sec: 0,
            tv_usec: 0,
            type_,
            code,
            value,
        };
        let bytes = unsafe {
            std::slice::from_raw_parts(
                (&ev as *const InputEvent) as *const u8,
                std::mem::size_of::<InputEvent>(),
            )
        };
        let _ = f.write_all(bytes);
    };

    // Press Ctrl + V
    write_ev(&mut file, EV_KEY, KEY_LEFTCTRL, 1);
    write_ev(&mut file, EV_SYN, SYN_REPORT, 0);
    std::thread::sleep(Duration::from_millis(12));

    write_ev(&mut file, EV_KEY, KEY_V, 1);
    write_ev(&mut file, EV_SYN, SYN_REPORT, 0);
    std::thread::sleep(Duration::from_millis(12));

    // Release V + Ctrl
    write_ev(&mut file, EV_KEY, KEY_V, 0);
    write_ev(&mut file, EV_SYN, SYN_REPORT, 0);
    std::thread::sleep(Duration::from_millis(12));

    write_ev(&mut file, EV_KEY, KEY_LEFTCTRL, 0);
    write_ev(&mut file, EV_SYN, SYN_REPORT, 0);
    let _ = file.flush();

    std::thread::sleep(Duration::from_millis(20));
    unsafe {
        libc::ioctl(fd, UI_DEV_DESTROY);
    }
    Ok(())
}
