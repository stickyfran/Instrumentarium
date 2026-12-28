#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
cd "$SCRIPT_DIR"

TARGET="x86_64-pc-windows-gnu"
echo "Compilando Instrumentarium (GUI + MCP) para Windows ($TARGET)..."
cargo build --release --bins --target "$TARGET"

for name in instrumentarium-rs.exe instrumentarium-mcp.exe; do
    BIN="$SCRIPT_DIR/target/$TARGET/release/$name"
    if [ -f "$BIN" ]; then
        echo "✓ Binario Windows generado: $BIN"
        ls -lh "$BIN"
    else
        echo "Error: no se encontró $BIN" >&2
        exit 1
    fi
done
