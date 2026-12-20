#!/usr/bin/env bash
# MacroMuse installer for Fedora Linux
set -e
cd "$(dirname "$0")"

echo "==> Checking build dependencies..."
missing=()
# Command-based checks work both for dnf-installed and rustup toolchains.
# (dbus-devel is deliberately not checked: the app talks to D-Bus through
# the busctl binary, not through C headers — the dnf hint below keeps it
# for good measure.)
command -v cargo >/dev/null 2>&1           || missing+=("cargo")
command -v gcc >/dev/null 2>&1 \
    || command -v cc >/dev/null 2>&1       || missing+=("gcc")
command -v pkg-config >/dev/null 2>&1 \
    || command -v pkgconf >/dev/null 2>&1  || missing+=("pkgconf-pkg-config")
if [ ${#missing[@]} -ne 0 ]; then
    echo "Missing: ${missing[*]}"
    echo "Install them with (Fedora):"
    echo "    sudo dnf install rust cargo dbus-devel pkgconf-pkg-config gcc"
    exit 1
fi

# Limit build parallelism by available RAM: compiling all dependencies with
# one job per CPU core can exhaust memory on smaller machines and make the
# desktop unresponsive. ~1 GB per parallel job is a safe rule of thumb.
MEM_KB=$(grep MemTotal /proc/meminfo 2>/dev/null | awk '{print $2}')
MEM_KB=${MEM_KB:-4000000}
CORES=$(nproc 2>/dev/null || echo 4)
RAM_JOBS=$(( MEM_KB / 1024 / 1024 ))
[ "$RAM_JOBS" -lt 1 ] && RAM_JOBS=1
JOBS=$RAM_JOBS
[ "$JOBS" -gt "$CORES" ] && JOBS=$CORES
echo "==> Building (release) with $JOBS parallel job(s) (RAM/CPU aware)..."
echo "    If your machine still struggles, build manually with a lower"
echo "    number, e.g.:  cargo build --release -j 1"
cargo build --release -j "$JOBS"

# Stop a running instance first: copying over an executing binary fails
# with "Text file busy". The app exits cleanly on SIGTERM. Without this,
# an upgrade would silently fail — and because launching the new binary
# only SIGNALS an already-running instance (single-instance takeover),
# the old version would otherwise keep running until manually quit.
if pgrep -x macromuse >/dev/null 2>&1; then
    echo "==> Stopping the running MacroMuse instance..."
    pkill -x macromuse 2>/dev/null || true
    sleep 1
fi

echo "==> Installing to ~/.local/bin ..."
mkdir -p "$HOME/.local/bin"
# rm first: unlinking a running binary is allowed (the old process keeps
# its inode); cp over it is not. This also makes reinstalls idempotent.
rm -f "$HOME/.local/bin/macromuse"
cp target/release/macromuse "$HOME/.local/bin/macromuse"

echo "==> Installing icons and the application menu entry..."
ICON_DIR="$HOME/.local/share/icons/hicolor"
mkdir -p "$ICON_DIR/256x256/apps" "$ICON_DIR/64x64/apps" "$HOME/.local/share/applications"
cp icons/macromuse-app-icon.png  "$ICON_DIR/256x256/apps/macromuse.png"
cp icons/macromuse-tray-icon.png "$ICON_DIR/64x64/apps/macromuse.png"
# Application menu entry — what the taskbar app-menu search finds. Deliberately
# NO ~/Desktop shortcut: create one yourself from the menu if you want it
# (right-click the entry → "Add to Desktop"), or drag it from the menu.
cat > "$HOME/.local/share/applications/macromuse.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=MacroMuse
GenericName=Macro program
Comment=Keyboard & mouse macros
Exec=$HOME/.local/bin/macromuse
TryExec=$HOME/.local/bin/macromuse
Icon=macromuse
Terminal=false
Categories=Utility;Accessibility;
StartupWMClass=macromuse
EOF
# Refresh KDE's menu/icon cache so the entry shows up immediately (best effort).
command -v kbuildsycoca6 >/dev/null 2>&1 && kbuildsycoca6 >/dev/null 2>&1 || true

echo "==> Installed binary self-reports:"
"$HOME/.local/bin/macromuse" --version

# If an older MacroMuse is still running, the next launch of the new binary
# replaces it automatically — no need to hunt it down.

# .local/bin works either because it is in PATH now or because ~/.bashrc
# adds it for login shells; only advise when neither is true.
if ! echo "$PATH" | tr ':' '\n' | grep -qxF "$HOME/.local/bin" \
   && ! grep -qs "\.local/bin" "$HOME/.bashrc"; then
    echo "NOTE: add ~/.local/bin to your PATH, e.g.:"
    echo "    echo 'export PATH=\"\$HOME/.local/bin:\$PATH\"' >> ~/.bashrc"
fi

ME=${USER:-$(id -un)}
echo "==> Permission check (input group):"
if id -nG "$ME" | grep -qw input; then
    echo "    OK - you are in the 'input' group."
else
    echo "    NOT in the 'input' group. MacroMuse needs it to read your"
    echo "    devices and inject input. Run, then log out and back in:"
    echo "        sudo usermod -aG input \$USER"
fi

cat <<'DONE'

Optional (only if /dev/uinput is ever denied — currently covered by a
logind ACL): install the packaged udev rule:

    sudo cp packaging/85-macromuse.rules /etc/udev/rules.d/
    sudo udevadm control --reload-rules && sudo udevadm trigger

MacroMuse installed. Run it with:

    macromuse

(or ~/.local/bin/macromuse)
DONE
