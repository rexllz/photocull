#!/bin/sh
# Run photocull from anywhere:
#   photocull [run] [folder] [--port N] [--no-open]
#   photocull stop
set -e
SELF="$0"
while [ -L "$SELF" ]; do
    DIR="$(cd -P "$(dirname "$SELF")" && pwd)"
    TARGET="$(readlink "$SELF")"
    case "$TARGET" in
        /*) SELF="$TARGET" ;;
        *)  SELF="$DIR/$TARGET" ;;
    esac
done
ROOT="$(cd -P "$(dirname "$SELF")" && pwd)"
RUST_BIN="$ROOT/rust/target/release/photocull"

case "${1:-}" in
    run)
        shift
        ;;
    stop)
        if pkill -f "$RUST_BIN" 2>/dev/null; then
            echo "photocull stopped."
        else
            echo "photocull is not running."
        fi
        exit 0
        ;;
esac

if [ ! -x "$RUST_BIN" ]; then
    echo "Building photocull (Rust)..."
    cargo build --release --manifest-path "$ROOT/rust/Cargo.toml"
fi
PHOTOCULL_ROOT="$ROOT" exec "$RUST_BIN" "$@"
