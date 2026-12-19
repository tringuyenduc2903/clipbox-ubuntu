# ClipBox — Bảng nhớ tạm (Rust) cho Ubuntu 26

Công cụ quản lý lịch sử clipboard nhẹ viết bằng Rust, tối ưu cho **Ubuntu 26.04 (GNOME Wayland + XWayland)**.

## Tính năng

- **Chỉ lưu văn bản (Text-only)**: Tự động bỏ qua ảnh và file copy từ trình quản lý tệp.
- **Giữ nguyên định dạng văn bản**: Lưu song song plain text và các định dạng rich text (`text/html`, `text/rtf`, `application/rtf`, `text/richtext`) để khi dán vào Google Docs, LibreOffice, trình duyệt, email… vẫn giữ nguyên in đậm, màu chữ, link, bảng biểu.
- **Tối đa 10 mục**: Khi vượt quá 10 mục sẽ tự động xóa mục cũ nhất; nếu copy trùng lặp sẽ đẩy mục đó lên đầu danh sách.
- **Phím tắt `Super + V` (Window + V)**: Mở/đóng bảng nhớ tạm nhanh. Click chuột hoặc dùng phím mũi tên + `Enter` để tự động dán thẳng vào vị trí con trỏ chuột.
- **Kéo & nhớ vị trí cửa sổ**: Cửa sổ luôn nổi khi mở, kéo tự do trên thanh tiêu đề, tự nhớ vị trí kéo lần cuối và tự đóng khi click ra ngoài hoặc ấn `Esc`.
- **Tự động dán trên Wayland (không cần `sudo`)**: Hỗ trợ trực tiếp GNOME `xdg-desktop-portal` RemoteDesktop (chỉ cần bấm cho phép 1 lần, tự lưu token dùng mãi), ngoài ra vẫn hỗ trợ `/dev/uinput`, `ydotool`, `wtype`, `xdotool`.

## Cài đặt nhanh trên Ubuntu 26

```bash
chmod +x install.sh
./install.sh
```

Script `install.sh` sẽ tự động:
1. Kiểm tra và cài đặt thư viện `libxkbcommon-x11-0` trước khi biên dịch (nếu chưa có).
2. Build bản release (`cargo build --release`) và cài vào `~/.local/bin/clipbox`.
3. Tạo và kích hoạt `systemd --user` service (`clipbox.service`) để tự chạy nền khi đăng nhập.
4. Gán phím tắt `Super+V` mở popup `clipbox show` (chuyển bảng thông báo GNOME sang `Super+M`).

## Các lệnh CLI

- `clipbox daemon` — Chạy nền theo dõi clipboard
- `clipbox show` — Mở/đóng bảng nhớ tạm
- `clipbox list` — Xem danh sách mục đang lưu trong terminal
- `clipbox clear` — Xóa toàn bộ lịch sử

## Gỡ cài đặt

```bash
chmod +x uninstall.sh
./uninstall.sh
```

(Dùng `./uninstall.sh --keep-data` nếu muốn giữ lại lịch sử clipboard trong `~/.local/share/clipbox`.)

## Tự động dán qua `/dev/uinput` (tùy chọn)

Mặc định ClipBox tự dán qua GNOME RemoteDesktop Portal mà không cần `sudo`. Nếu bạn muốn dùng trực tiếp `/dev/uinput` thay vì Portal, chạy 1 lần:

```bash
echo 'KERNEL=="uinput", MODE="0660", GROUP="input", OPTIONS+="static_node=uinput"' | sudo tee /etc/udev/rules.d/99-clipbox-uinput.rules
sudo usermod -aG input "$USER"
sudo udevadm control --reload-rules && sudo udevadm trigger /dev/uinput
sudo setfacl -m u:$USER:rw /dev/uinput
```
