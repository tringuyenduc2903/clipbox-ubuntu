use crate::ipc::{self, Request, Response};
use crate::storage::{ClipItem, now_secs};
use eframe::egui::{self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, Key, Stroke, Vec2};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
struct WindowPos {
    x: f32,
    y: f32,
}

fn window_pos_path() -> PathBuf {
    let base = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let home = std::env::var_os("HOME").unwrap_or_default();
            PathBuf::from(home).join(".local/share")
        });
    base.join("clipbox").join("window_pos.json")
}

fn load_window_pos() -> Option<[f32; 2]> {
    let data = std::fs::read_to_string(window_pos_path()).ok()?;
    let pos: WindowPos = serde_json::from_str(&data).ok()?;
    if pos.x.is_finite() && pos.y.is_finite() {
        Some([pos.x, pos.y])
    } else {
        None
    }
}

fn save_window_pos(pos: [f32; 2]) {
    if !pos[0].is_finite() || !pos[1].is_finite() {
        return;
    }
    let path = window_pos_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string(&WindowPos { x: pos[0], y: pos[1] }) {
        let _ = std::fs::write(path, json);
    }
}

const FONT_CANDIDATES: &[&str] = &[
    "/usr/share/fonts/truetype/noto/NotoSans-Regular.ttf",
    "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
    "/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf",
    "/usr/share/fonts/truetype/droid/DroidSansFallbackFull.ttf",
];

pub fn run_popup() -> Result<(), String> {
    // Toggle behavior: if another popup instance is already open, close it and exit.
    let pid_path = ipc::ui_pid_path();
    if let Ok(pid_str) = std::fs::read_to_string(&pid_path)
        && let Ok(pid) = pid_str.trim().parse::<libc::pid_t>()
        && pid > 0
        && unsafe { libc::kill(pid, 0) } == 0
    {
        unsafe {
            libc::kill(pid, libc::SIGTERM);
        }
        let _ = std::fs::remove_file(&pid_path);
        return Ok(());
    }

    let my_pid = std::process::id();
    let _ = std::fs::write(&pid_path, my_pid.to_string());

    let items = match ipc::send_request(&Request::List) {
        Ok(Response::Items(items)) => items,
        Ok(Response::Error(e)) => {
            let _ = std::fs::remove_file(&pid_path);
            return Err(e);
        }
        Ok(_) => Vec::new(),
        Err(e) => {
            let _ = std::fs::remove_file(&pid_path);
            return Err(e);
        }
    };

    // On GNOME Wayland, native Wayland windows cannot read/restore screen (x, y) coordinates.
    // Using XWayland (when DISPLAY is available) allows dragging + remembering exact window position.
    if std::env::var_os("DISPLAY").is_some() {
        unsafe {
            std::env::remove_var("WAYLAND_DISPLAY");
        }
    }

    let saved_pos = load_window_pos();
    let mut viewport = egui::ViewportBuilder::default()
        .with_app_id("clipbox")
        .with_title("Bảng nhớ tạm")
        .with_inner_size([430.0, 540.0])
        .with_min_inner_size([360.0, 300.0])
        .with_resizable(true)
        .with_always_on_top()
        .with_decorations(false);
    if let Some(pos) = saved_pos {
        viewport = viewport.with_position(pos);
    }

    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };

    let res = eframe::run_native(
        "Bảng nhớ tạm",
        options,
        Box::new(move |cc| {
            configure_fonts(&cc.egui_ctx);
            configure_style(&cc.egui_ctx);
            Ok(Box::new(PopupApp {
                items,
                selected: 0,
                last_pos: saved_pos,
                started_at: Instant::now(),
                ever_focused: false,
            }))
        }),
    )
    .map_err(|e| format!("Lỗi mở cửa sổ popup: {e}"));

    let _ = std::fs::remove_file(&pid_path);
    res
}

struct PopupApp {
    items: Vec<ClipItem>,
    selected: usize,
    last_pos: Option<[f32; 2]>,
    started_at: Instant,
    ever_focused: bool,
}

impl PopupApp {
    fn close_immediately(&self) -> ! {
        if let Some(pos) = self.last_pos {
            save_window_pos(pos);
        }
        let _ = std::fs::remove_file(ipc::ui_pid_path());
        std::process::exit(0);
    }

    fn select_item(&mut self, idx: usize) {
        if let Some(item) = self.items.get(idx) {
            let _ = ipc::send_request(&Request::Select {
                id: item.id,
                auto_paste: true,
            });
            self.close_immediately();
        }
    }

    fn delete_item(&mut self, id: u64) {
        if ipc::send_request(&Request::Delete { id }).is_ok() {
            self.items.retain(|i| i.id != id);
            if !self.items.is_empty() && self.selected >= self.items.len() {
                self.selected = self.items.len() - 1;
            }
        }
    }

    fn clear_all(&mut self) {
        if ipc::send_request(&Request::Clear).is_ok() {
            self.items.clear();
            self.selected = 0;
        }
    }
}

impl eframe::App for PopupApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // Track and persist last dragged window position
        if let Some(rect) = ctx.input(|i| i.viewport().outer_rect.or(i.viewport().inner_rect)) {
            let pos = [rect.min.x, rect.min.y];
            let changed = match self.last_pos {
                Some(prev) => (prev[0] - pos[0]).abs() > 1.0 || (prev[1] - pos[1]).abs() > 1.0,
                None => true,
            };
            if changed {
                self.last_pos = Some(pos);
                save_window_pos(pos);
            }
        }

        // Close automatically when clicking outside (after window gained focus once)
        let focused = ctx.input(|i| i.viewport().focused).unwrap_or(true);
        if focused {
            self.ever_focused = true;
        } else if self.ever_focused && self.started_at.elapsed() > Duration::from_millis(250) {
            self.close_immediately();
        }

        // Keyboard shortcuts
        let mut pick_idx: Option<usize> = None;
        let mut close_requested = false;
        ctx.input(|i| {
            if i.key_pressed(Key::Escape) {
                close_requested = true;
            }
            if !self.items.is_empty() {
                if i.key_pressed(Key::ArrowDown) {
                    self.selected = (self.selected + 1) % self.items.len();
                } else if i.key_pressed(Key::ArrowUp) {
                    self.selected = if self.selected == 0 {
                        self.items.len() - 1
                    } else {
                        self.selected - 1
                    };
                } else if i.key_pressed(Key::Enter) {
                    pick_idx = Some(self.selected);
                }

                let num_keys = [
                    Key::Num1,
                    Key::Num2,
                    Key::Num3,
                    Key::Num4,
                    Key::Num5,
                    Key::Num6,
                    Key::Num7,
                    Key::Num8,
                    Key::Num9,
                    Key::Num0,
                ];
                for (idx, k) in num_keys.into_iter().enumerate() {
                    if i.key_pressed(k) && idx < self.items.len() {
                        pick_idx = Some(idx);
                    }
                }
            }
        });

        if close_requested {
            self.close_immediately();
        }

        if let Some(idx) = pick_idx {
            self.select_item(idx);
            return;
        }

        let panel_frame = egui::Frame::new()
            .fill(Color32::from_rgb(28, 28, 34))
            .stroke(Stroke::new(1.0_f32, Color32::from_rgb(62, 62, 76)))
            .inner_margin(egui::Margin::same(12));

        egui::CentralPanel::default().frame(panel_frame).show(ctx, |ui| {
            // Header bar: drag anywhere on title/empty space; Clear & Close on the right
            ui.horizontal(|ui| {
                let title_resp = ui.add(
                    egui::Label::new(
                        egui::RichText::new("Bảng nhớ tạm")
                            .size(16.0)
                            .strong()
                            .color(Color32::from_rgb(240, 240, 248)),
                    )
                    .sense(egui::Sense::drag()),
                );
                if title_resp.hovered() {
                    ctx.set_cursor_icon(egui::CursorIcon::Grab);
                }
                if title_resp.drag_started() {
                    ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
                }

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .add(
                            egui::Button::new(
                                egui::RichText::new("×").size(16.0).color(Color32::from_rgb(190, 190, 205)),
                            )
                            .fill(Color32::TRANSPARENT),
                        )
                        .on_hover_text("Đóng (Esc)")
                        .clicked()
                    {
                        self.close_immediately();
                    }

                    if !self.items.is_empty()
                        && ui
                            .add(
                                egui::Button::new(
                                    egui::RichText::new("Xóa hết")
                                        .size(12.0)
                                        .color(Color32::from_rgb(235, 130, 130)),
                                )
                                .fill(Color32::from_rgb(48, 36, 40))
                                .corner_radius(CornerRadius::same(6)),
                            )
                            .clicked()
                    {
                        self.clear_all();
                    }

                    // Fill remaining space in header as a draggable grab bar
                    let avail = ui.available_size();
                    if avail.x > 4.0 {
                        let (_, drag_rect) = ui.allocate_space(Vec2::new(avail.x, 24.0));
                        let drag_resp = ui.interact(
                            drag_rect,
                            egui::Id::new("header_drag_area"),
                            egui::Sense::drag(),
                        );
                        if drag_resp.hovered() {
                            ctx.set_cursor_icon(egui::CursorIcon::Grab);
                        }
                        if drag_resp.drag_started() {
                            ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
                        }
                    }
                });
            });

            ui.add_space(6.0);
            ui.separator();
            ui.add_space(8.0);

            let avail_h = ui.available_height().max(80.0);

            if self.items.is_empty() {
                ui.allocate_ui(Vec2::new(ui.available_width(), avail_h), |ui| {
                    ui.centered_and_justified(|ui| {
                        ui.label(
                            egui::RichText::new("Bộ nhớ tạm đang trống.")
                                .size(13.5)
                                .color(Color32::from_rgb(150, 150, 168)),
                        );
                    });
                });
            } else {
                let mut clicked_idx: Option<usize> = None;
                let mut delete_id: Option<u64> = None;

                egui::ScrollArea::vertical()
                    .max_height(avail_h)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        let now = now_secs();
                        for (idx, item) in self.items.iter().enumerate() {
                            let is_selected = idx == self.selected;
                            let bg = if is_selected {
                                Color32::from_rgb(48, 52, 68)
                            } else {
                                Color32::from_rgb(38, 38, 47)
                            };
                            let border = if is_selected {
                                Stroke::new(1.5_f32, Color32::from_rgb(92, 148, 250))
                            } else {
                                Stroke::new(1.0_f32, Color32::from_rgb(54, 54, 66))
                            };

                            let card = egui::Frame::new()
                                .fill(bg)
                                .stroke(border)
                                .corner_radius(CornerRadius::same(8))
                                .inner_margin(egui::Margin::symmetric(10, 8));

                            let mut delete_btn_rect = egui::Rect::NOTHING;
                            let card_resp = card.show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.horizontal(|ui| {
                                    // Relative time
                                    ui.label(
                                        egui::RichText::new(format_relative_time(
                                            now.saturating_sub(item.timestamp_secs),
                                        ))
                                        .size(11.0)
                                        .color(Color32::from_rgb(142, 145, 162)),
                                    );

                                    // Rich-text format badges
                                    for badge in item.format_badges() {
                                        egui::Frame::new()
                                            .fill(Color32::from_rgb(38, 74, 72))
                                            .corner_radius(CornerRadius::same(4))
                                            .inner_margin(egui::Margin::symmetric(5, 1))
                                            .show(ui, |ui| {
                                                ui.label(
                                                    egui::RichText::new(badge)
                                                        .size(10.0)
                                                        .strong()
                                                        .color(Color32::from_rgb(120, 232, 212)),
                                                );
                                            });
                                    }

                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            let del_resp = ui
                                                .add(
                                                    egui::Button::new(
                                                        egui::RichText::new("×")
                                                            .size(14.0)
                                                            .color(Color32::from_rgb(175, 175, 190)),
                                                    )
                                                    .fill(Color32::TRANSPARENT),
                                                )
                                                .on_hover_text("Xóa mục này");
                                            delete_btn_rect = del_resp.rect;
                                            if del_resp.clicked() {
                                                delete_id = Some(item.id);
                                            }
                                        },
                                    );
                                });

                                ui.add_space(4.0);
                                let preview = format_preview(&item.plain_text, 3, 180);
                                ui.label(
                                    egui::RichText::new(preview)
                                        .size(13.0)
                                        .color(Color32::from_rgb(232, 234, 242)),
                                );
                            });

                            let pointer_over_delete = ctx
                                .pointer_latest_pos()
                                .is_some_and(|pos| delete_btn_rect.contains(pos));

                            if !pointer_over_delete {
                                let interact = ui.interact(
                                    card_resp.response.rect,
                                    egui::Id::new(("clip_card", item.id)),
                                    egui::Sense::click(),
                                );
                                if interact.hovered() {
                                    self.selected = idx;
                                    ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
                                }
                                if interact.clicked() && delete_id != Some(item.id) {
                                    clicked_idx = Some(idx);
                                }
                            }

                            ui.add_space(6.0);
                        }
                    });

                if let Some(id) = delete_id {
                    self.delete_item(id);
                } else if let Some(idx) = clicked_idx {
                    self.select_item(idx);
                    return;
                }
            }
        });
    }
}

fn configure_fonts(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    let mut candidates: Vec<String> = Vec::new();

    // Prefer system fontconfig match for Vietnamese sans-serif
    if let Ok(out) = std::process::Command::new("fc-match")
        .args(["-f", "%{file}", "sans-serif:lang=vi"])
        .output()
        && out.status.success()
    {
        let path = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if !path.is_empty() {
            candidates.push(path);
        }
    }
    for path in FONT_CANDIDATES {
        if !candidates.iter().any(|p| p == path) {
            candidates.push((*path).to_string());
        }
    }

    let mut loaded = 0usize;
    for path in candidates {
        if Path::new(&path).exists()
            && let Ok(bytes) = std::fs::read(&path)
        {
            let key = format!("system_vi_{loaded}");
            fonts
                .font_data
                .insert(key.clone(), Arc::new(FontData::from_owned(bytes)));
            fonts
                .families
                .entry(FontFamily::Proportional)
                .or_default()
                .insert(loaded, key.clone());
            fonts
                .families
                .entry(FontFamily::Monospace)
                .or_default()
                .push(key);
            loaded += 1;
            // Load primary Vietnamese font + 1 fallback for symbols
            if loaded >= 2 {
                break;
            }
        }
    }
    ctx.set_fonts(fonts);
}

fn configure_style(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::dark();
    visuals.window_corner_radius = CornerRadius::same(10);
    visuals.panel_fill = Color32::from_rgb(28, 28, 34);
    ctx.set_visuals(visuals);
}

fn format_preview(text: &str, max_lines: usize, max_chars: usize) -> String {
    let mut out = String::new();
    let mut char_count = 0usize;
    let mut truncated = false;

    for (line_idx, raw_line) in text.lines().enumerate() {
        if line_idx >= max_lines {
            truncated = true;
            break;
        }
        if line_idx > 0 {
            out.push('\n');
            char_count += 1;
        }
        let trimmed = raw_line.trim_end();
        for ch in trimmed.chars() {
            if char_count >= max_chars {
                truncated = true;
                break;
            }
            out.push(ch);
            char_count += 1;
        }
        if truncated {
            break;
        }
    }

    if truncated {
        out.push('…');
    }
    out
}

fn format_relative_time(diff_secs: u64) -> String {
    if diff_secs < 10 {
        "vừa xong".to_string()
    } else if diff_secs < 60 {
        format!("{diff_secs} giây trước")
    } else if diff_secs < 3600 {
        format!("{} phút trước", diff_secs / 60)
    } else if diff_secs < 86400 {
        format!("{} giờ trước", diff_secs / 3600)
    } else {
        format!("{} ngày trước", diff_secs / 86400)
    }
}
