mod clipboard;
mod ipc;
mod paste;
mod storage;
mod ui;

use clipboard::ClipboardCommand;
use ipc::{Request, Response};
use std::sync::{Arc, Mutex, mpsc};
use storage::ClipHistory;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let cmd = args.get(1).map(|s| s.as_str()).unwrap_or("show");

    let result = match cmd {
        "daemon" => run_daemon(),
        "show" => ui::run_popup(),
        "list" => run_list(),
        "clear" => run_clear(),
        "-h" | "--help" | "help" => {
            print_help();
            Ok(())
        }
        other => {
            eprintln!("Lệnh không hợp lệ: {other}\n");
            print_help();
            std::process::exit(1);
        }
    };

    if let Err(err) = result {
        eprintln!("clipbox: {err}");
        std::process::exit(1);
    }
}

fn run_daemon() -> Result<(), String> {
    let history = Arc::new(Mutex::new(ClipHistory::load()));
    let (cmd_tx, cmd_rx) = mpsc::channel::<ClipboardCommand>();
    let (wake_read_fd, wake_handle) =
        clipboard::create_wake_pipe().map_err(|e| format!("Tạo wake pipe thất bại: {e}"))?;

    let ipc_history = Arc::clone(&history);
    let ipc_tx = cmd_tx.clone();
    let ipc_wake = wake_handle.clone();

    std::thread::spawn(move || {
        if let Err(e) = ipc::run_ipc_server(ipc_history, ipc_tx, ipc_wake) {
            eprintln!("IPC server error: {e}");
            std::process::exit(1);
        }
    });

    clipboard::run_clipboard_loop(history, cmd_rx, wake_read_fd)
}

fn run_list() -> Result<(), String> {
    match ipc::send_request(&Request::List)? {
        Response::Items(items) => {
            if items.is_empty() {
                println!("(Trống)");
            } else {
                for (i, item) in items.iter().enumerate() {
                    let badges = item.format_badges();
                    let fmt_tag = if badges.is_empty() {
                        String::new()
                    } else {
                        format!(" [{}]", badges.join(","))
                    };
                    let one_line: String = item
                        .plain_text
                        .replace('\n', " ↵ ")
                        .chars()
                        .take(80)
                        .collect();
                    println!("{:>2}. #{}{}  {}", i + 1, item.id, fmt_tag, one_line);
                }
            }
            Ok(())
        }
        Response::Error(e) => Err(e),
        _ => Ok(()),
    }
}

fn run_clear() -> Result<(), String> {
    match ipc::send_request(&Request::Clear)? {
        Response::Ok => {
            println!("Đã xóa toàn bộ lịch sử clipboard.");
            Ok(())
        }
        Response::Error(e) => Err(e),
        _ => Ok(()),
    }
}

fn print_help() {
    println!(
        "clipbox - Công cụ quản lý lịch sử clipboard bằng Rust cho Ubuntu 26\n\
         \n\
         Cách dùng:\n\
         \x20 clipbox daemon   Chạy nền theo dõi copy (chỉ văn bản + giữ định dạng, tối đa 10 mục)\n\
         \x20 clipbox show     Mở/đóng cửa sổ danh sách mục đã lưu (gán phím tắt Super+V)\n\
         \x20 clipbox list     Xem danh sách mục đang lưu trong terminal\n\
         \x20 clipbox clear    Xóa toàn bộ mục đã lưu"
    );
}
