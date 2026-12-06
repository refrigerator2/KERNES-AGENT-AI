#!/usr/bin/env bash
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$REPO_ROOT"

echo "=== Nawigator Kryzysowy — Full-Stack Reliability Verification ==="

echo "[1/5] Rust engine unit & routing safety tests (13 tests)..."
cargo test --manifest-path engine/Cargo.toml --quiet

echo "[2/5] Go offline dashboard & Black Box tests (4 tests)..."
(cd dashboard && go test ./...)

echo "[3/5] Warsaw OSM graph, MCP & joint ACP integration tests (11 tests)..."
python3 -m unittest scripts/test_warsaw_engine.py

echo "[4/5] Python ACP permission gate & offline Whisper smoke tests (7 tests)..."
agent/.venv/bin/python -m unittest discover -s agent/tests

echo "[5/5] Brutal cross-language Black Box, WAL concurrency & adversarial voice tests (7 tests)..."
agent/.venv/bin/python -m unittest scripts/test_brutal_reliability.py

echo "=== ALL 42/42 RELIABILITY CHECKS PASSED ==="
