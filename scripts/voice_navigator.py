#!/usr/bin/env python3
"""Offline Push-to-Talk voice client for Nawigator Kryzysowy (ACP + faster-whisper)."""

import argparse
import base64
import json
import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
AGENT_PYTHON = REPO_ROOT / "agent" / ".venv" / "bin" / "python"
AGENT_ENTRY = REPO_ROOT / "agent" / "acp_agent.py"
DEFAULT_ENGINE_BINARY = REPO_ROOT / "engine" / "target" / "release" / "crisis-engine"

EXTENSION_TO_MIME = {
    ".wav": "audio/wav",
    ".mp3": "audio/mpeg",
    ".ogg": "audio/ogg",
    ".webm": "audio/webm",
    ".m4a": "audio/mp4",
    ".flac": "audio/flac",
}


def record_microphone_wav(output_wav_path: Path) -> None:
    """Record 16 kHz mono WAV from the system microphone until the user presses Enter."""
    if shutil.which("pw-record"):
        recorder_command = [
            "pw-record",
            "--rate", "16000",
            "--channels", "1",
            "--format", "s16",
            str(output_wav_path),
        ]
    elif shutil.which("arecord"):
        recorder_command = [
            "arecord",
            "-f", "S16_LE",
            "-r", "16000",
            "-c", "1",
            str(output_wav_path),
        ]
    else:
        raise RuntimeError("Neither pw-record nor arecord is installed for microphone capture.")

    print("🎙️  Nagrywanie... Naciśnij ENTER, aby zakończyć i wysłać meldunek.", flush=True)
    recorder_process = subprocess.Popen(
        recorder_command,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    try:
        input()
    finally:
        recorder_process.terminate()
        try:
            recorder_process.wait(timeout=3)
        except subprocess.TimeoutExpired:
            recorder_process.kill()
            recorder_process.wait(timeout=3)


def send_acp_frame(acp_process: subprocess.Popen, frame: dict) -> None:
    assert acp_process.stdin is not None
    acp_process.stdin.write(json.dumps({"jsonrpc": "2.0", **frame}, ensure_ascii=False) + "\n")
    acp_process.stdin.flush()


def read_acp_frame(acp_process: subprocess.Popen) -> dict:
    assert acp_process.stdout is not None and acp_process.stderr is not None
    line = acp_process.stdout.readline()
    if not line:
        stderr_text = acp_process.stderr.read()
        raise RuntimeError(f"ACP agent closed unexpectedly.\n{stderr_text}")
    return json.loads(line)


def run_audio_turn(
    acp_process: subprocess.Popen,
    request_id: int,
    session_id: str,
    audio_path: Path,
    auto_approve: bool,
) -> None:
    mime_type = EXTENSION_TO_MIME.get(audio_path.suffix.lower())
    if not mime_type:
        raise ValueError(f"Unsupported audio file extension: {audio_path.suffix}")

    encoded_audio = base64.b64encode(audio_path.read_bytes()).decode("ascii")
    send_acp_frame(
        acp_process,
        {
            "id": request_id,
            "method": "session/prompt",
            "params": {
                "sessionId": session_id,
                "prompt": [{"type": "audio", "mimeType": mime_type, "data": encoded_audio}],
            },
        },
    )

    response_chunks: list[str] = []
    while True:
        frame = read_acp_frame(acp_process)
        method = frame.get("method")
        if method == "session/update":
            update = frame["params"]["update"]
            update_kind = update.get("sessionUpdate")
            if update_kind == "agent_message_chunk":
                response_chunks.append(update["content"]["text"])
            elif update_kind == "tool_call":
                print(f"  [TOOL] {update.get('title')} {update.get('rawInput')}", flush=True)
        elif method == "session/request_permission":
            tool_call = frame["params"]["toolCall"]
            title = tool_call.get("title", "mutation")
            raw_input = tool_call.get("rawInput", {})
            if auto_approve:
                approved = True
            else:
                answer = input(f"\n⚠️  Zatwierdzić operację '{title}' ({raw_input})? [t/N]: ").strip().lower()
                approved = answer in ("t", "tak", "y", "yes")
            target_kind = "allow_once" if approved else "reject_once"
            chosen = next(opt for opt in frame["params"]["options"] if opt["kind"] == target_kind)
            send_acp_frame(
                acp_process,
                {
                    "id": frame["id"],
                    "result": {"outcome": {"outcome": "selected", "optionId": chosen["optionId"]}},
                },
            )
        elif frame.get("id") == request_id:
            print("\n🧭 NAWIGATOR KRYZYSOWY:")
            print("".join(response_chunks), flush=True)
            return


def main() -> None:
    parser = argparse.ArgumentParser(description="Offline Push-to-Talk voice client for Nawigator Kryzysowy")
    parser.add_argument("--audio", type=Path, help="Send an existing audio file instead of recording microphone")
    parser.add_argument("--auto-approve", action="store_true", help="Auto-approve ACP permission prompts")
    args = parser.parse_args()

    env = os.environ.copy()
    env.setdefault("CRISIS_ENGINE_PATH", str(DEFAULT_ENGINE_BINARY))
    env.setdefault("CRISIS_DB_PATH", str(REPO_ROOT / "data" / "crisis.db"))
    env.setdefault("CRISIS_GRAPH_PATH", str(REPO_ROOT / "data" / "warsaw_graph.json"))
    env.setdefault("WHISPER_CACHE_DIR", str(REPO_ROOT / "data" / "whisper"))

    acp_process = subprocess.Popen(
        [str(AGENT_PYTHON), str(AGENT_ENTRY)],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        cwd=str(REPO_ROOT),
        env=env,
    )
    try:
        send_acp_frame(acp_process, {"id": 1, "method": "initialize", "params": {"protocolVersion": 1}})
        read_acp_frame(acp_process)
        send_acp_frame(
            acp_process,
            {"id": 2, "method": "session/new", "params": {"cwd": str(REPO_ROOT), "mcpServers": []}},
        )
        session_id = read_acp_frame(acp_process)["result"]["sessionId"]

        if args.audio is not None:
            run_audio_turn(acp_process, 3, session_id, args.audio, args.auto_approve)
            return

        request_id = 3
        with tempfile.TemporaryDirectory(prefix="nk_voice_") as temp_dir_str:
            temp_dir = Path(temp_dir_str)
            print("Nawigator Kryzysowy (Offline Voice Mode). Naciśnij ENTER aby mówić, lub Ctrl+C aby wyjść.")
            while True:
                try:
                    input("\n[ENTER = start nagrywania] ")
                except (EOFError, KeyboardInterrupt):
                    print("\nZakończono.")
                    break
                wav_path = temp_dir / f"clip_{request_id}.wav"
                record_microphone_wav(wav_path)
                if not wav_path.exists() or wav_path.stat().st_size <= 44:
                    print("Puste nagranie — spróbuj ponownie.")
                    continue
                run_audio_turn(acp_process, request_id, session_id, wav_path, args.auto_approve)
                request_id += 1
    finally:
        if acp_process.stdin and not acp_process.stdin.closed:
            acp_process.stdin.close()
        if acp_process.poll() is None:
            try:
                acp_process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                acp_process.kill()
                acp_process.wait(timeout=5)


if __name__ == "__main__":
    main()
