#!/usr/bin/env bash
# MacroMuse release script — finishes a build the reliable way:
#
#   1. bump the version in Cargo.toml (patch by default, or minor/major/X.Y.Z)
#   2. verify the bump actually landed (a bump that fails silently is the
#      classic source of "why does it still say the old version?")
#   3. build release
#   4. run the test suite
#   5. ask the binary itself for its version — the BUILD must match Cargo.toml
#   6. print the sha256 so you can verify what is installed
#
# Usage:
#   ./release.sh              # bump patch (1.3.0 -> 1.3.1), build, test, verify
#   ./release.sh minor        # bump minor (1.3.1 -> 1.4.0)
#   ./release.sh major        # bump major (1.4.0 -> 2.0.0)
#   ./release.sh 2.5.0        # set an explicit version
#   ./release.sh --no-bump    # rebuild + test + verify the current version
#   ./release.sh --install    # additionally copy to ~/.local/bin/macromuse
set -euo pipefail
cd "$(dirname "$0")"

MODE="patch"
INSTALL=0
for a in "$@"; do
    case "$a" in
        --install) INSTALL=1 ;;
        *) MODE="$a" ;;
    esac
done

# --- 1. version bump ---------------------------------------------------------
CUR=$(grep -m1 '^version' Cargo.toml | sed 's/version *= *"\(.*\)"/\1/')
if [ -z "$CUR" ]; then
    echo "ERROR: could not read the current version from Cargo.toml" >&2
    exit 1
fi

NEW="$CUR"
case "$MODE" in
    --no-bump) ;;
    patch|minor|major)
        IFS='.' read -r MA MI PA <<< "$CUR"
        case "$MODE" in
            patch) PA=$((PA + 1)) ;;
            minor) MI=$((MI + 1)); PA=0 ;;
            major) MA=$((MA + 1)); MI=0; PA=0 ;;
        esac
        NEW="$MA.$MI.$PA"
        ;;
    *.*) NEW="$MODE" ;;
    *)
        echo "ERROR: unknown mode '$MODE' (patch | minor | major | X.Y.Z | --no-bump)" >&2
        exit 1
        ;;
esac

if [ "$NEW" != "$CUR" ]; then
    sed -i "0,/^version = \".*\"/s//version = \"$NEW\"/" Cargo.toml
    # --- 2. verify the bump --------------------------------------------------
    CHECK=$(grep -m1 '^version' Cargo.toml | sed 's/version *= *"\(.*\)"/\1/')
    if [ "$CHECK" != "$NEW" ]; then
        echo "ERROR: version bump did not land (Cargo.toml says '$CHECK', wanted '$NEW')." >&2
        echo "       Fix Cargo.toml manually, then re-run ./release.sh --no-bump" >&2
        exit 1
    fi
    echo "==> Version bumped: $CUR -> $NEW (verified in Cargo.toml)"
else
    echo "==> Keeping version $CUR"
fi

# --- 3. build (RAM-aware parallelism) ----------------------------------------
MEM_KB=$(grep MemTotal /proc/meminfo 2>/dev/null | awk '{print $2}')
MEM_KB=${MEM_KB:-4000000}
CORES=$(nproc 2>/dev/null || echo 4)
RAM_JOBS=$(( MEM_KB / 1024 / 1024 ))
[ "$RAM_JOBS" -lt 1 ] && RAM_JOBS=1
JOBS=$RAM_JOBS
[ "$JOBS" -gt "$CORES" ] && JOBS=$CORES
[ "$JOBS" -gt 8 ] && JOBS=8
echo "==> Building release with $JOBS parallel job(s)..."
cargo build --release -j "$JOBS"

# --- 4. tests ----------------------------------------------------------------
echo "==> Running tests (single-threaded: the harness uses shared state)..."
RUST_TEST_THREADS=1 cargo test --release -j "$JOBS" 2>&1 | tail -n 15

# --- 5. verify the binary's own version --------------------------------------
BIN="${CARGO_TARGET_DIR:-target}/release/macromuse"
if [ ! -x "$BIN" ]; then
    echo "ERROR: $BIN was not produced" >&2
    exit 1
fi
GOT=$("$BIN" --version || true)
case "$GOT" in
    "MacroMuse $NEW ("*)
        echo "==> Binary self-reports: $GOT"
        ;;
    *)
        echo "ERROR: binary version mismatch!" >&2
        echo "       Cargo.toml says: $NEW" >&2
        echo "       binary says:     ${GOT:-<nothing>}" >&2
        echo "       The build stamp means this binary predates the bump —" >&2
        echo "       check for a stale macromuse process: pkill macromuse" >&2
        exit 1
        ;;
esac

# --- 6. checksum ---------------------------------------------------------------
echo "==> sha256: $(sha256sum "$BIN" | cut -d' ' -f1)"

if [ "$INSTALL" = "1" ]; then
    mkdir -p "$HOME/.local/bin"
    cp "$BIN" "$HOME/.local/bin/macromuse"
    echo "==> Installed to ~/.local/bin/macromuse"
    echo "==> Installed binary reports: $("$HOME/.local/bin/macromuse" --version)"
fi

echo ""
echo "Release $NEW ready:"
echo "    $BIN"
echo "Run it (replaces any older running instance automatically):"
echo "    $BIN"
