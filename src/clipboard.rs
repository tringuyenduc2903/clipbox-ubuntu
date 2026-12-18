use crate::storage::{ClipHistory, ClipItem, RICH_TEXT_MIMES};
use std::collections::{BTreeMap, HashMap};
use std::os::fd::{AsRawFd, RawFd};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};
use x11rb::connection::Connection;
use x11rb::protocol::Event;
use x11rb::protocol::xfixes::{self, ConnectionExt as XFixesExt};
use x11rb::protocol::xproto::{
    Atom, AtomEnum, ChangeWindowAttributesAux, ConnectionExt, CreateWindowAux, EventMask,
    PropMode, SELECTION_NOTIFY_EVENT, SelectionNotifyEvent, SelectionRequestEvent, Window,
    WindowClass,
};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as WrapperExt;

const MAX_FORMAT_BYTES: usize = 4 * 1024 * 1024; // 4 MiB cap per MIME format
const INCR_CHUNK_SIZE: usize = 128 * 1024; // 128 KiB chunks for INCR transfers

pub enum ClipboardCommand {
    SetItem(ClipItem),
}

struct Atoms {
    clipboard: Atom,
    targets: Atom,
    timestamp: Atom,
    multiple: Atom,
    incr: Atom,
    utf8_string: Atom,
    string: Atom,
    text: Atom,
    text_plain: Atom,
    text_plain_utf8: Atom,
    atom_pair: Atom,
    clipbox_prop: Atom,
    gnome_copied_files: Atom,
    uri_list: Atom,
}

impl Atoms {
    fn intern(conn: &RustConnection) -> Result<Self, String> {
        let get = |name: &str| -> Result<Atom, String> {
            conn.intern_atom(false, name.as_bytes())
                .map_err(|e| e.to_string())?
                .reply()
                .map_err(|e| e.to_string())
                .map(|r| r.atom)
        };
        Ok(Self {
            clipboard: get("CLIPBOARD")?,
            targets: get("TARGETS")?,
            timestamp: get("TIMESTAMP")?,
            multiple: get("MULTIPLE")?,
            incr: get("INCR")?,
            utf8_string: get("UTF8_STRING")?,
            string: AtomEnum::STRING.into(),
            text: get("TEXT")?,
            text_plain: get("text/plain")?,
            text_plain_utf8: get("text/plain;charset=utf-8")?,
            atom_pair: get("ATOM_PAIR")?,
            clipbox_prop: get("CLIPBOX_SELECTION")?,
            gnome_copied_files: get("x-special/gnome-copied-files")?,
            uri_list: get("text/uri-list")?,
        })
    }
}

struct ActiveSelection {
    plain_text: String,
    /// Atom -> (MIME name, raw bytes)
    rich_formats: HashMap<Atom, (String, Vec<u8>)>,
    timestamp: u32,
}

struct IncrTransfer {
    requestor: Window,
    property: Atom,
    target: Atom,
    data: Vec<u8>,
    offset: usize,
}

/// Pipe-based wake handle so IPC threads can immediately wake the X11 poll loop.
#[derive(Clone)]
pub struct WakeHandle {
    write_fd: RawFd,
}

impl WakeHandle {
    pub fn wake(&self) {
        let byte: u8 = 1;
        unsafe {
            libc::write(self.write_fd, &byte as *const u8 as *const libc::c_void, 1);
        }
    }
}

pub fn create_wake_pipe() -> std::io::Result<(RawFd, WakeHandle)> {
    let mut fds = [0i32; 2];
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    for fd in fds {
        unsafe {
            let flags = libc::fcntl(fd, libc::F_GETFL);
            libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
        }
    }
    Ok((fds[0], WakeHandle { write_fd: fds[1] }))
}

fn drain_pipe(read_fd: RawFd) {
    let mut buf = [0u8; 64];
    loop {
        let n = unsafe { libc::read(read_fd, buf.as_mut_ptr() as *mut libc::c_void, buf.len()) };
        if n <= 0 {
            break;
        }
    }
}

pub fn run_clipboard_loop(
    history: Arc<Mutex<ClipHistory>>,
    cmd_rx: mpsc::Receiver<ClipboardCommand>,
    wake_read_fd: RawFd,
) -> Result<(), String> {
    let (conn, screen_num) = RustConnection::connect(None)
        .map_err(|e| format!("Không kết nối được X11/XWayland (DISPLAY): {e}"))?;

    let screen = &conn.setup().roots[screen_num];
    let atoms = Atoms::intern(&conn)?;

    // Query XFixes extension
    conn.xfixes_query_version(5, 0)
        .map_err(|e| format!("XFixes query failed: {e}"))?
        .reply()
        .map_err(|e| format!("XFixes reply failed: {e}"))?;

    let win = conn.generate_id().map_err(|e| e.to_string())?;
    conn.create_window(
        x11rb::COPY_DEPTH_FROM_PARENT,
        win,
        screen.root,
        0,
        0,
        1,
        1,
        0,
        WindowClass::INPUT_OUTPUT,
        0,
        &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
    )
    .map_err(|e| e.to_string())?;

    conn.xfixes_select_selection_input(
        win,
        atoms.clipboard,
        xfixes::SelectionEventMask::SET_SELECTION_OWNER,
    )
    .map_err(|e| e.to_string())?;
    conn.flush().map_err(|e| e.to_string())?;

    let mut active: Option<ActiveSelection> = None;
    let mut incr_transfers: HashMap<(Window, Atom), IncrTransfer> = HashMap::new();
    let mut atom_name_cache: HashMap<Atom, String> = HashMap::new();
    let mut name_atom_cache: HashMap<String, Atom> = HashMap::new();

    let x11_fd = conn.stream().as_raw_fd();

    loop {
        // 1. Process all pending commands from IPC
        while let Ok(cmd) = cmd_rx.try_recv() {
            match cmd {
                ClipboardCommand::SetItem(item) => {
                    let mut rich_formats = HashMap::new();
                    for (mime, bytes) in item.decoded_formats() {
                        if let Ok(atom) = intern_cached(&conn, &mut name_atom_cache, &mime) {
                            rich_formats.insert(atom, (mime, bytes));
                        }
                    }
                    active = Some(ActiveSelection {
                        plain_text: item.plain_text,
                        rich_formats,
                        timestamp: x11rb::CURRENT_TIME,
                    });
                    let _ = conn.set_selection_owner(win, atoms.clipboard, x11rb::CURRENT_TIME);
                    let _ = conn.flush();
                }
            }
        }

        // 2. Drain all already-queued X11 events
        while let Some(event) = conn.poll_for_event().map_err(|e| e.to_string())? {
            handle_event(
                &conn,
                win,
                &atoms,
                event,
                &history,
                &mut active,
                &mut incr_transfers,
                &mut atom_name_cache,
            );
        }

        // 3. Block cleanly on both X11 socket and IPC wake pipe
        let mut pollfds = [
            libc::pollfd {
                fd: x11_fd,
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: wake_read_fd,
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        unsafe {
            libc::poll(pollfds.as_mut_ptr(), 2, -1);
        }
        if (pollfds[1].revents & libc::POLLIN) != 0 {
            drain_pipe(wake_read_fd);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_event(
    conn: &RustConnection,
    win: Window,
    atoms: &Atoms,
    event: Event,
    history: &Arc<Mutex<ClipHistory>>,
    active: &mut Option<ActiveSelection>,
    incr_transfers: &mut HashMap<(Window, Atom), IncrTransfer>,
    atom_name_cache: &mut HashMap<Atom, String>,
) {
    match event {
        Event::XfixesSelectionNotify(ev) => {
            if ev.selection != atoms.clipboard {
                return;
            }
            if ev.owner == win || ev.owner == x11rb::NONE {
                return;
            }
            // Capture clipboard text + rich text formats
            if let Some((plain, formats)) = capture_clipboard(
                conn,
                win,
                atoms,
                active,
                incr_transfers,
                atom_name_cache,
            ) {
                let mut hist = history.lock().unwrap();
                if hist.push(plain, formats) {
                    let _ = hist.save();
                }
            }
        }
        Event::SelectionRequest(req) => {
            handle_selection_request(conn, atoms, &req, active, incr_transfers);
        }
        Event::SelectionClear(ev) => {
            if ev.selection == atoms.clipboard {
                *active = None;
                incr_transfers.clear();
            }
        }
        Event::PropertyNotify(ev) => {
            // Continue outgoing INCR transfer when requestor deletes the property
            if ev.state == x11rb::protocol::xproto::Property::DELETE
                && let Some(mut tr) = incr_transfers.remove(&(ev.window, ev.atom))
            {
                let end = (tr.offset + INCR_CHUNK_SIZE).min(tr.data.len());
                let chunk = &tr.data[tr.offset..end];
                let _ = conn.change_property8(
                    PropMode::REPLACE,
                    tr.requestor,
                    tr.property,
                    tr.target,
                    chunk,
                );
                let _ = conn.flush();
                if !chunk.is_empty() {
                    tr.offset = end;
                    incr_transfers.insert((ev.window, ev.atom), tr);
                }
            }
        }
        _ => {}
    }
}

fn capture_clipboard(
    conn: &RustConnection,
    win: Window,
    atoms: &Atoms,
    active: &mut Option<ActiveSelection>,
    incr_transfers: &mut HashMap<(Window, Atom), IncrTransfer>,
    atom_name_cache: &mut HashMap<Atom, String>,
) -> Option<(String, BTreeMap<String, Vec<u8>>)> {
    // Small settle delay for slow Wayland->XWayland bridge sources
    std::thread::sleep(Duration::from_millis(25));

    let target_atoms = read_targets(conn, win, atoms, active, incr_transfers)?;
    if target_atoms.is_empty() {
        return None;
    }

    let mut target_names: Vec<(Atom, String)> = Vec::new();
    for atom in target_atoms {
        if let Some(name) = get_atom_name_cached(conn, atom_name_cache, atom) {
            target_names.push((atom, name));
        }
    }

    let has_rich = target_names
        .iter()
        .any(|(_, name)| RICH_TEXT_MIMES.contains(&name.as_str()));

    // Ignore file copies from Nautilus / file managers (unless rich text is also present)
    let is_file_copy = target_names.iter().any(|(atom, name)| {
        *atom == atoms.gnome_copied_files
            || *atom == atoms.uri_list
            || name == "x-special/gnome-copied-files"
            || name == "text/uri-list"
    });
    if is_file_copy && !has_rich {
        return None;
    }

    // Choose best plain-text target
    let plain_candidates = [
        atoms.utf8_string,
        atoms.text_plain_utf8,
        atoms.text_plain,
        atoms.string,
    ];
    let plain_target = plain_candidates
        .into_iter()
        .find(|cand| target_names.iter().any(|(a, _)| a == cand))?;

    let plain_bytes = read_selection_bytes(conn, win, atoms, plain_target, active, incr_transfers)?;
    let plain_text = String::from_utf8(plain_bytes)
        .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned());
    if plain_text.is_empty() {
        return None;
    }

    // Read all available rich-text formats
    let mut formats = BTreeMap::new();
    for (atom, name) in &target_names {
        if RICH_TEXT_MIMES.contains(&name.as_str())
            && !formats.contains_key(name)
            && let Some(bytes) =
                read_selection_bytes(conn, win, atoms, *atom, active, incr_transfers)
            && !bytes.is_empty()
            && bytes.len() <= MAX_FORMAT_BYTES
        {
            formats.insert(name.clone(), bytes);
        }
    }

    Some((plain_text, formats))
}

fn read_targets(
    conn: &RustConnection,
    win: Window,
    atoms: &Atoms,
    active: &mut Option<ActiveSelection>,
    incr_transfers: &mut HashMap<(Window, Atom), IncrTransfer>,
) -> Option<Vec<Atom>> {
    let bytes = read_selection_bytes(conn, win, atoms, atoms.targets, active, incr_transfers)?;
    let mut out = Vec::with_capacity(bytes.len() / 4);
    for chunk in bytes.chunks_exact(4) {
        out.push(u32::from_ne_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]));
    }
    Some(out)
}

fn read_selection_bytes(
    conn: &RustConnection,
    win: Window,
    atoms: &Atoms,
    target: Atom,
    active: &mut Option<ActiveSelection>,
    incr_transfers: &mut HashMap<(Window, Atom), IncrTransfer>,
) -> Option<Vec<u8>> {
    let _ = conn.delete_property(win, atoms.clipbox_prop);
    conn.convert_selection(
        win,
        atoms.clipboard,
        target,
        atoms.clipbox_prop,
        x11rb::CURRENT_TIME,
    )
    .ok()?;
    conn.flush().ok()?;

    let deadline = Instant::now() + Duration::from_millis(1200);
    let mut is_incr = false;
    let mut incr_buf = Vec::new();

    loop {
        if Instant::now() >= deadline {
            return if is_incr && !incr_buf.is_empty() {
                Some(incr_buf)
            } else {
                None
            };
        }

        if let Ok(Some(ev)) = conn.poll_for_event() {
            match ev {
                Event::SelectionNotify(sn)
                    if sn.requestor == win && sn.selection == atoms.clipboard =>
                {
                    if sn.property == x11rb::NONE {
                        return None;
                    }
                    let reply = conn
                        .get_property(true, win, sn.property, AtomEnum::ANY, 0, (MAX_FORMAT_BYTES / 4) as u32)
                        .ok()?
                        .reply()
                        .ok()?;
                    if reply.type_ == atoms.incr {
                        is_incr = true;
                        let _ = conn.flush();
                    } else {
                        return Some(reply.value);
                    }
                }
                Event::PropertyNotify(pn)
                    if is_incr
                        && pn.window == win
                        && pn.atom == atoms.clipbox_prop
                        && pn.state == x11rb::protocol::xproto::Property::NEW_VALUE =>
                {
                    let reply = conn
                        .get_property(true, win, atoms.clipbox_prop, AtomEnum::ANY, 0, (MAX_FORMAT_BYTES / 4) as u32)
                        .ok()?
                        .reply()
                        .ok()?;
                    if reply.value.is_empty() {
                        return Some(incr_buf);
                    }
                    if incr_buf.len() + reply.value.len() <= MAX_FORMAT_BYTES {
                        incr_buf.extend_from_slice(&reply.value);
                    }
                    let _ = conn.flush();
                }
                Event::SelectionRequest(req) => {
                    handle_selection_request(conn, atoms, &req, active, incr_transfers);
                }
                _ => {}
            }
        } else {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

fn handle_selection_request(
    conn: &RustConnection,
    atoms: &Atoms,
    req: &SelectionRequestEvent,
    active: &Option<ActiveSelection>,
    incr_transfers: &mut HashMap<(Window, Atom), IncrTransfer>,
) {
    let property = if req.property == x11rb::NONE {
        req.target
    } else {
        req.property
    };

    let mut fulfilled = false;

    if let Some(sel) = active {
        if req.target == atoms.targets {
            let mut supported = vec![
                atoms.targets,
                atoms.timestamp,
                atoms.multiple,
                atoms.utf8_string,
                atoms.text_plain_utf8,
                atoms.text_plain,
                atoms.text,
                atoms.string,
            ];
            for &atom in sel.rich_formats.keys() {
                if !supported.contains(&atom) {
                    supported.push(atom);
                }
            }
            if conn
                .change_property32(PropMode::REPLACE, req.requestor, property, AtomEnum::ATOM, &supported)
                .is_ok()
            {
                fulfilled = true;
            }
        } else if req.target == atoms.timestamp {
            if conn
                .change_property32(
                    PropMode::REPLACE,
                    req.requestor,
                    property,
                    AtomEnum::INTEGER,
                    &[sel.timestamp],
                )
                .is_ok()
            {
                fulfilled = true;
            }
        } else if req.target == atoms.multiple && req.property != x11rb::NONE {
            if let Ok(cookie) = conn.get_property(false, req.requestor, property, atoms.atom_pair, 0, 1024)
                && let Ok(reply) = cookie.reply()
            {
                let mut pairs: Vec<u32> = reply
                    .value
                    .chunks_exact(4)
                    .map(|c| u32::from_ne_bytes([c[0], c[1], c[2], c[3]]))
                    .collect();
                for pair in pairs.chunks_exact_mut(2) {
                    let sub_target = pair[0];
                    let sub_prop = pair[1];
                    if sub_prop != x11rb::NONE
                        && !serve_data_target(conn, atoms, req.requestor, sub_prop, sub_target, sel, incr_transfers)
                    {
                        pair[1] = x11rb::NONE;
                    }
                }
                let _ = conn.change_property32(
                    PropMode::REPLACE,
                    req.requestor,
                    property,
                    atoms.atom_pair,
                    &pairs,
                );
                fulfilled = true;
            }
        } else {
            fulfilled = serve_data_target(conn, atoms, req.requestor, property, req.target, sel, incr_transfers);
        }
    }

    let notify = SelectionNotifyEvent {
        response_type: SELECTION_NOTIFY_EVENT,
        sequence: 0,
        time: req.time,
        requestor: req.requestor,
        selection: req.selection,
        target: req.target,
        property: if fulfilled { property } else { x11rb::NONE },
    };
    let _ = conn.send_event(false, req.requestor, EventMask::NO_EVENT, notify);
    let _ = conn.flush();
}

fn serve_data_target(
    conn: &RustConnection,
    atoms: &Atoms,
    requestor: Window,
    property: Atom,
    target: Atom,
    sel: &ActiveSelection,
    incr_transfers: &mut HashMap<(Window, Atom), IncrTransfer>,
) -> bool {
    let data: Option<&[u8]> = if target == atoms.utf8_string
        || target == atoms.text_plain_utf8
        || target == atoms.text_plain
        || target == atoms.text
        || target == atoms.string
    {
        Some(sel.plain_text.as_bytes())
    } else if let Some((_, bytes)) = sel.rich_formats.get(&target) {
        Some(bytes.as_slice())
    } else {
        None
    };

    let Some(bytes) = data else {
        return false;
    };

    if bytes.len() > INCR_CHUNK_SIZE {
        // Initiate INCR transfer
        let _ = conn.change_window_attributes(
            requestor,
            &ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE),
        );
        if conn
            .change_property32(
                PropMode::REPLACE,
                requestor,
                property,
                atoms.incr,
                &[bytes.len() as u32],
            )
            .is_ok()
        {
            incr_transfers.insert(
                (requestor, property),
                IncrTransfer {
                    requestor,
                    property,
                    target,
                    data: bytes.to_vec(),
                    offset: 0,
                },
            );
            return true;
        }
        return false;
    }

    conn.change_property8(PropMode::REPLACE, requestor, property, target, bytes)
        .is_ok()
}

fn get_atom_name_cached(
    conn: &RustConnection,
    cache: &mut HashMap<Atom, String>,
    atom: Atom,
) -> Option<String> {
    if let Some(name) = cache.get(&atom) {
        return Some(name.clone());
    }
    let reply = conn.get_atom_name(atom).ok()?.reply().ok()?;
    let name = String::from_utf8_lossy(&reply.name).into_owned();
    cache.insert(atom, name.clone());
    Some(name)
}

fn intern_cached(
    conn: &RustConnection,
    cache: &mut HashMap<String, Atom>,
    name: &str,
) -> Result<Atom, String> {
    if let Some(&atom) = cache.get(name) {
        return Ok(atom);
    }
    let atom = conn
        .intern_atom(false, name.as_bytes())
        .map_err(|e| e.to_string())?
        .reply()
        .map_err(|e| e.to_string())?
        .atom;
    cache.insert(name.to_string(), atom);
    Ok(atom)
}
