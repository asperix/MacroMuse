#!/usr/bin/env bash
# MacroMuse uninstaller for Fedora Linux
# Only removes things install.sh (or the app) created. Nothing here touches
# system files except the optional udev rule, which needs sudo.
set -e

# Guard the destructive branches: an unset/empty HOME would make the rm
# lines below target " /.MacroMuse" and " /.local/bin/macromuse".
: "${HOME:?HOME is not set — refusing to run the uninstaller}"

echo "==> Stopping MacroMuse if it is running..."
pkill -x macromuse 2>/dev/null && sleep 1 || true

echo "==> Removing the binary..."
rm -f "$HOME/.local/bin/macromuse"

echo "==> Removing the autostart entry (if any)..."
rm -f "$HOME/.config/autostart/macromuse.desktop"

echo "==> Removing the menu entry, desktop shortcut and icons..."
rm -f "$HOME/.local/share/applications/macromuse.desktop"
rm -f "$HOME/Desktop/macromuse.desktop"
rm -f "$HOME/.local/share/icons/hicolor/256x256/apps/macromuse.png"
rm -f "$HOME/.local/share/icons/hicolor/64x64/apps/macromuse.png"
# Pick up the removals in the application menu (best effort).
command -v kbuildsycoca6 >/dev/null 2>&1 && kbuildsycoca6 >/dev/null 2>&1 || true

if [ "${1:-}" = "--full" ]; then
    echo ""
    echo "You used --full: also deleting your data and settings."
    echo "==> Removing ~/.MacroMuse (macros, hotkeys, logs, settings)..."
    rm -rf "$HOME/.MacroMuse"
else
    if [ -d "$HOME/.MacroMuse" ]; then
        echo ""
        echo "Kept your data in ~/.MacroMuse (macros, hotkeys, logs, settings)."
        echo "Delete it too with:   $0 --full"
    fi
fi

echo ""
cat <<'DONE'
Optional manual steps (done via sudo during setup, so not touched above):

  # Remove the udev rule (only if no other program needs uinput access):
  sudo rm -f /etc/udev/rules.d/85-macromuse.rules
  sudo udevadm control --reload-rules && sudo udevadm trigger

  # Leave the 'input' group (only if nothing else needs it):
  sudo gpasswd -d $USER input     # then log out and back in

  # Remove build artifacts and the source folder:
  cd MacroMuse && rm -rf target   # (or delete the whole folder)

MacroMuse uninstalled.
DONE
