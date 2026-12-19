#!/usr/bin/env bash
set -euo pipefail

BIN_PATH="$HOME/.local/bin/clipbox"
SERVICE_FILE="$HOME/.config/systemd/user/clipbox.service"
DATA_DIR="${XDG_DATA_HOME:-$HOME/.local/share}/clipbox"
UDEV_RULE="/etc/udev/rules.d/99-clipbox-uinput.rules"
KEEP_DATA=false

for arg in "$@"; do
    case "$arg" in
        --keep-data)
            KEEP_DATA=true
            ;;
        -h|--help)
            echo "Cách dùng: ./uninstall.sh [--keep-data]"
            echo "  --keep-data   Giữ lại lịch sử clipboard và cấu hình trong $DATA_DIR"
            exit 0
            ;;
        *)
            echo "Tham số không hợp lệ: $arg (dùng --help để xem hướng dẫn)" >&2
            exit 1
            ;;
    esac
done

echo "==> 1. Dừng và gỡ systemd user service..."
if command -v systemctl >/dev/null 2>&1; then
    systemctl --user disable --now clipbox.service 2>/dev/null || true
fi
if [[ -f "$SERVICE_FILE" ]]; then
    rm -f "$SERVICE_FILE"
    echo "    Đã xóa $SERVICE_FILE"
fi
if command -v systemctl >/dev/null 2>&1; then
    systemctl --user daemon-reload 2>/dev/null || true
    systemctl --user reset-failed clipbox.service 2>/dev/null || true
fi

# Dừng tiến trình clipbox chạy thủ công (nếu còn) và dọn file runtime
pkill -u "$(id -u)" -x clipbox 2>/dev/null || true
UID_NUM="$(id -u)"
if [[ -n "${XDG_RUNTIME_DIR:-}" ]]; then
    rm -f "$XDG_RUNTIME_DIR/clipbox.sock" "$XDG_RUNTIME_DIR/clipbox-ui.pid"
fi
rm -f "/tmp/clipbox-${UID_NUM}.sock" "/tmp/clipbox-ui-${UID_NUM}.pid"

echo "==> 2. Xóa binary cài đặt..."
if [[ -f "$BIN_PATH" ]]; then
    rm -f "$BIN_PATH"
    echo "    Đã xóa $BIN_PATH"
else
    echo "    Không tìm thấy $BIN_PATH (bỏ qua)."
fi

echo "==> 3. Gỡ phím tắt Super+V và khôi phục mặc định trên GNOME..."
if command -v gsettings >/dev/null 2>&1; then
    KEY_PATH="/org/gnome/settings-daemon/plugins/media-keys/custom-keybindings/clipbox/"
    SCHEMA="org.gnome.settings-daemon.plugins.media-keys.custom-keybinding:$KEY_PATH"
    EXISTING="$(gsettings get org.gnome.settings-daemon.plugins.media-keys custom-keybindings 2>/dev/null || true)"

    if [[ "$EXISTING" == *"$KEY_PATH"* ]]; then
        if command -v python3 >/dev/null 2>&1; then
            NEW_LIST="$(python3 -c "
import ast, sys
raw = sys.argv[1].strip()
target = sys.argv[2]
if raw.startswith('@as '):
    raw = raw[4:].strip()
items = [x for x in ast.literal_eval(raw) if x != target]
print('@as []' if not items else repr(items))
" "$EXISTING" "$KEY_PATH")"
        else
            NEW_LIST="$(echo "$EXISTING" | sed -E "s|, *'$KEY_PATH'||g; s|'$KEY_PATH', *||g; s|\['$KEY_PATH'\]|@as []|g")"
        fi
        gsettings set org.gnome.settings-daemon.plugins.media-keys custom-keybindings "$NEW_LIST" || true
    fi

    gsettings reset "$SCHEMA" name 2>/dev/null || true
    gsettings reset "$SCHEMA" command 2>/dev/null || true
    gsettings reset "$SCHEMA" binding 2>/dev/null || true
    if command -v dconf >/dev/null 2>&1; then
        dconf reset -f "$KEY_PATH" 2>/dev/null || true
    fi

    # Khôi phục phím tắt thông báo mặc định của GNOME nếu đang ở giá trị do install.sh đặt
    CURRENT_TRAY="$(gsettings get org.gnome.shell.keybindings toggle-message-tray 2>/dev/null || true)"
    if [[ "$CURRENT_TRAY" == "['<Super>m']" ]]; then
        gsettings reset org.gnome.shell.keybindings toggle-message-tray || true
    fi
    echo "    Đã gỡ phím tắt ClipBox và khôi phục phím tắt mặc định GNOME."
else
    echo "    Không tìm thấy gsettings (bỏ qua)."
fi

echo "==> 4. Xóa dữ liệu người dùng..."
if [[ "$KEEP_DATA" == true ]]; then
    echo "    Giữ lại dữ liệu tại $DATA_DIR (--keep-data)."
elif [[ -d "$DATA_DIR" ]]; then
    rm -rf "$DATA_DIR"
    echo "    Đã xóa $DATA_DIR"
else
    echo "    Không có thư mục dữ liệu $DATA_DIR (bỏ qua)."
fi

echo ""
echo "==> Đã gỡ cài đặt ClipBox hoàn tất!"
if [[ -f "$UDEV_RULE" ]]; then
    echo ""
    echo "Lưu ý: Phát hiện rule uinput tùy chọn tại $UDEV_RULE."
    echo "Nếu muốn xóa luôn rule này, chạy lệnh:"
    echo "  sudo rm -f $UDEV_RULE && sudo udevadm control --reload-rules"
fi
