#!/bin/bash
# What CI runs: format, clippy with warnings as errors, tests (including the fake-ssh end-to-end refresh).
set -euo pipefail
cd "$(dirname "$0")"
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
echo "check: ok"
