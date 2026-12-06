#!/usr/bin/env python3
"""Cross-platform setup script (Linux, macOS, Windows) for Nawigator Kryzysowy + JetBrains Air."""

from __future__ import annotations

import argparse
import json
import os
import platform
import shutil
import subprocess
import sys
import urllib.request
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[1]
IS_WINDOWS = platform.system() == "Windows"


def venv_python() -> Path:
    return REPO_ROOT / "agent" / ".venv" / ("Scripts/python.exe" if IS_WINDOWS else "bin/python")


def engine_binary() -> Path:
    name = "crisis-engine.exe" if IS_WINDOWS else "crisis-engine"
    return REPO_ROOT / "engine" / "target" / "release" / name


def ensure_venv(py_exe: Path) -> None:
    if py_exe.exists():
        print(f"[ok] Python venv exists: {py_exe}")
        return
    print("[..] Creating agent/.venv and installing requirements...")
    subprocess.run([sys.executable, "-m", "venv", str(REPO_ROOT / "agent" / ".venv")], check=True)
    subprocess.run(
        [str(py_exe), "-m", "pip", "install", "-r", str(REPO_ROOT / "agent" / "requirements.txt")],
        check=True,
    )


def ensure_engine(bin_path: Path) -> None:
    if bin_path.exists():
        print(f"[ok] Rust engine binary exists: {bin_path}")
        return
    if not shutil.which("cargo"):
        print("[warn] 'cargo' not found on PATH — install Rust or copy a prebuilt crisis-engine binary.")
        return
    print("[..] Building crisis-engine (release)...")
    subprocess.run(
        ["cargo", "build", "--release", "--manifest-path", str(REPO_ROOT / "engine" / "Cargo.toml")],
        check=True,
    )


def check_ollama(host: str, model: str, vlm_model: str) -> None:
    try:
        with urllib.request.urlopen(f"{host.rstrip('/')}/api/tags", timeout=3) as resp:
            names = {m.get("name", "") for m in json.loads(resp.read().decode()).get("models", [])}
        print(f"[ok] Ollama reachable at {host} (models: {', '.join(sorted(names)) or 'none'})")
        for needed in (model, vlm_model):
            if needed not in names:
                print(f"[warn] Model '{needed}' not found on {host}. Run: ollama pull {needed}")
    except Exception as exc:
        print(f"[warn] Could not reach Ollama at {host} ({exc}). Start Ollama before chatting.")


def write_acp_json(py_exe: Path, bin_path: Path, host: str, model: str, vlm_model: str) -> Path:
    acp_dir = Path.home() / ".jetbrains"
    acp_dir.mkdir(parents=True, exist_ok=True)
    acp_path = acp_dir / "acp.json"

    existing: dict = {}
    if acp_path.exists():
        try:
            existing = json.loads(acp_path.read_text(encoding="utf-8"))
        except ValueError:
            existing = {}

    servers = existing.setdefault("agent_servers", {})
    servers["Nawigator Kryzysowy"] = {
        "command": str(py_exe),
        "args": [str(REPO_ROOT / "agent" / "acp_agent.py")],
        "env": {
            "OLLAMA_HOST": host,
            "OLLAMA_MODEL": model,
            "OLLAMA_VLM_MODEL": vlm_model,
            "CRISIS_ENGINE_PATH": str(bin_path),
            "CRISIS_DB_PATH": str(REPO_ROOT / "data" / "crisis.db"),
        },
        "use_idea_mcp": False,
        "use_custom_mcp": False,
    }
    acp_path.write_text(json.dumps(existing, indent=2) + "\n", encoding="utf-8")
    print(f"[ok] Wrote JetBrains ACP config: {acp_path}")
    return acp_path


def main() -> int:
    parser = argparse.ArgumentParser(description="Setup Nawigator Kryzysowy for JetBrains Air.")
    parser.add_argument("--ollama-host", default=os.environ.get("OLLAMA_HOST", "http://127.0.0.1:11434"))
    parser.add_argument("--ollama-model", default=os.environ.get("OLLAMA_MODEL", "qwen3:8b"))
    parser.add_argument("--vlm-model", default=os.environ.get("OLLAMA_VLM_MODEL", "qwen2.5vl:3b"))
    args = parser.parse_args()

    py_exe = venv_python()
    bin_path = engine_binary()

    ensure_venv(py_exe)
    ensure_engine(bin_path)

    if not (REPO_ROOT / "data" / "crisis.db").exists():
        print("[warn] data/crisis.db missing — run: python3 scripts/build_warsaw_data.py")
    if not shutil.which("tesseract"):
        print("[warn] 'tesseract' not found on PATH — photo OCR will fall back to VLM.")

    check_ollama(args.ollama_host, args.ollama_model, args.vlm_model)
    write_acp_json(py_exe, bin_path, args.ollama_host, args.ollama_model, args.vlm_model)
    print("\nDone! Open this repo in JetBrains IDE -> Agent Sessions (Alt+2) -> Nawigator Kryzysowy.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
