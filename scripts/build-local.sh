#!/bin/bash
# Build from the checked-out revision and print the path of the local command.
set -euo pipefail
cd "$(dirname "$0")/.."
case $(uname -s) in
  Darwin|Linux) ;;
  *) echo 'This command requires macOS or Linux.' >&2; exit 2 ;;
esac
node -e 'if (Number(process.versions.node.split(".")[0]) < 24) throw Error("Node.js 24+ required")'
cargo build --manifest-path engine/Cargo.toml --target-dir engine/target --locked --release --bin zodchi
cargo build --manifest-path gateway/Cargo.toml --target-dir gateway/target --locked --release --bin zodchi-gateway
exec bash scripts/package-unix.sh --local
