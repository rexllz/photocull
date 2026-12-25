#!/bin/sh
# Run photocull from anywhere:  ./photocull.sh /path/to/photos
ROOT="$(cd "$(dirname "$0")" && pwd)"
RUST_BIN="$ROOT/rust/target/release/photocull"
if [ -x "$RUST_BIN" ]; then
    PHOTOCULL_ROOT="$ROOT" exec "$RUST_BIN" "$@"
fi
PYTHONPATH="$ROOT" exec python3 -m photocull "$@"
