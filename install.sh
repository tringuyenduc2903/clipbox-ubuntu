#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
BIN_DIR="$HOME/.local/bin"
SERVICE_DIR="$HOME/.config/systemd/user"
BIN_PATH="$BIN_DIR/clipbox"

echo "==> 1. Kiểm tra và cài đặt libxkbcommon-x11-0..."
if ! dpkg-query -W -f='${Status}' libxkbcommon-x11-0 2>/dev/null | grep -q "install ok installed"; then
    if [[ "${EUID:-$(id -u)}" -eq 0 ]]; then
        apt-get update
        apt-get install -y libxkbcommon-x11-0
    else
        sudo apt-get update
        sudo apt-get install -y libxkbcommon-x11-0
    fi
else
    echo "    Đã cài đặt sẵn libxkbcommon-x11-0."
fi

echo "==> 2. Build bản release của clipbox..."
cd "$SCRIPT_DIR"
cargo build --release

echo "==> 3. Cài đặt binary vào $BIN_PATH..."
mkdir -p "$BIN_DIR"
install -m 755 "$SCRIPT_DIR/target/release/clipbox" "$BIN_PATH"

echo "==> 4. Tạo systemd user service (tự chạy nền khi đăng nhập)..."
mkdir -p "$SERVICE_DIR"
cat > "$SERVICE_DIR/clipbox.service" <<EOF
[Unit]
Description=ClipBox Clipboard History Daemon
After=graphical-session.target
PartOf=graphical-session.target

[Service]
Type=simple
ExecStart=$BIN_PATH daemon
Restart=on-failure
RestartSec=2

[Install]
WantedBy=graphical-session.target
EOF

systemctl --user daemon-reload
systemctl --user enable --now clipbox.service

echo "==> 5. Gán phím tắt Super+V (Window+V) trên GNOME..."
if command -v gsettings >/dev/null 2>&1; then
    # Gỡ <Super>v khỏi toggle-message-tray (vẫn giữ <Super>m cho bảng thông báo)
    gsettings set org.gnome.shell.keybindings toggle-message-tray "['<Super>m']" || true

    # Thêm custom keybinding mới mà không ghi đè các phím tắt có sẵn
    KEY_PATH="/org/gnome/settings-daemon/plugins/media-keys/custom-keybindings/clipbox/"
    EXISTING="$(gsettings get org.gnome.settings-daemon.plugins.media-keys custom-keybindings)"

    if [[ "$EXISTING" != *"$KEY_PATH"* ]]; then
        if [[ "$EXISTING" == "@as []" || "$EXISTING" == "[]" ]]; then
            NEW_LIST="['$KEY_PATH']"
        else
            NEW_LIST="${EXISTING%]}"
            NEW_LIST="${NEW_LIST}, '$KEY_PATH']"
        fi
        gsettings set org.gnome.settings-daemon.plugins.media-keys custom-keybindings "$NEW_LIST"
    fi

    SCHEMA="org.gnome.settings-daemon.plugins.media-keys.custom-keybinding:$KEY_PATH"
    gsettings set "$SCHEMA" name "ClipBox Clipboard"
    gsettings set "$SCHEMA" command "$BIN_PATH show"
    gsettings set "$SCHEMA" binding "<Super>v"
    echo "    Đã gán Super+V -> $BIN_PATH show"
else
    echo "    Không tìm thấy gsettings. Hãy tự gán phím tắt Super+V -> $BIN_PATH show trong Settings."
fi

echo ""
echo "==> Hoàn tất cài đặt!"
if [[ ! -w /dev/uinput ]]; then
    echo ""
    echo "Lưu ý để tự động dán (Ctrl+V) ngay khi click vào mục trên Ubuntu Wayland:"
    echo "Chạy 1 lần lệnh sau để cấp quyền /dev/uinput cho user hiện tại:"
    echo "  echo 'KERNEL==\"uinput\", MODE=\"0660\", GROUP=\"input\", OPTIONS+=\"static_node=uinput\"' | sudo tee /etc/udev/rules.d/99-clipbox-uinput.rules"
    echo "  sudo usermod -aG input \"\$USER\" && sudo udevadm control --reload-rules && sudo udevadm trigger /dev/uinput"
    echo "(Sau đó đăng xuất/đăng nhập lại hoặc chạy: sudo setfacl -m u:\$USER:rw /dev/uinput để dùng ngay không cần logout)"
fi
