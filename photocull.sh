#!/bin/sh
# Run photocull from anywhere:  ./photocull.sh /path/to/photos
set -e
ROOT="$(cd "$(dirname "$0")" && pwd)"
RUST_BIN="$ROOT/rust/target/release/photocull"
if [ ! -x "$RUST_BIN" ]; then
    echo "Building photocull (Rust)..."
    cargo build --release --manifest-path "$ROOT/rust/Cargo.toml"
fi
PHOTOCULL_ROOT="$ROOT" exec "$RUST_BIN" "$@"
