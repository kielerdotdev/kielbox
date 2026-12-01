#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
cargo test --locked -p telemetry
cargo test --locked -p cloud --test tracing
