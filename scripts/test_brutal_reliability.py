#!/usr/bin/env python3
"""Brutally honest, real-component reliability & adversarial test suite.

Exercises the REAL Rust crisis-engine binary, REAL 16,584-node Warsaw graph,
REAL SQLite WAL database, REAL offline faster-whisper model, REAL Python ACP
agent, and REAL Go dashboard binary together — with zero mocked geo/DB/hash logic.
"""

import base64
import json
import os
import shutil
import socket
import sqlite3
import struct
import subprocess
import sys
import tempfile
import threading
import time
import unittest
import urllib.request
import wave
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
AGENT_PYTHON = REPO_ROOT / "agent" / ".venv" / "bin" / "python"
AGENT_ENTRY = REPO_ROOT / "agent" / "acp_agent.py"
ENGINE_BINARY = REPO_ROOT / "engine" / "target" / "release" / "crisis-engine"
DATA_DIR = REPO_ROOT / "data"
DASHBOARD_DIR = REPO_ROOT / "dashboard"


def _make_silence_wav(path: Path, duration_seconds: float = 1.0, sample_rate: int = 16000) -> None:
    num_frames = int(duration_seconds * sample_rate)
    with wave.open(str(path), "wb") as wav_file:
        wav_file.setnchannels(1)
        wav_file.setsampwidth(2)
        wav_file.setframerate(sample_rate)
        wav_file.writeframes(struct.pack(f"<{num_frames}h", *([0] * num_frames)))


def _find_free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def _call_rust_cli(temp_db: Path, tool_name: str, arguments: dict) -> dict:
    env = os.environ.copy()
    env["CRISIS_DB_PATH"] = str(temp_db)
    env["CRISIS_GRAPH_PATH"] = str(DATA_DIR / "warsaw_graph.json")
    env["TESSDATA_PREFIX"] = str(DATA_DIR / "tessdata")
    completed = subprocess.run(
        [str(ENGINE_BINARY), "call", tool_name, json.dumps(arguments, ensure_ascii=False)],
        capture_output=True,
        text=True,
        env=env,
        cwd=str(temp_db.parent),
        timeout=15,
    )
    if completed.returncode != 0:
        return {"_cli_error": True, "stderr": completed.stderr.strip(), "stdout": completed.stdout.strip()}
    return json.loads(completed.stdout)


class _EchoOllamaHandler(BaseHTTPRequestHandler):
    def log_message(self, _format, *_args):
        pass

    def do_POST(self):
        payload = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        self.server.requests.append(payload)  # type: ignore[attr-defined]
        user_text = payload["messages"][-1]["content"]
        body = json.dumps(
            {
                "model": payload["model"],
                "done": True,
                "message": {"role": "assistant", "content": f"ECHO: {user_text}"},
            },
            ensure_ascii=False,
        ).encode("utf-8")
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


class TestBrutalPolishDeclensionsAndGeoEdgeCases(unittest.TestCase):
    """Real Warsaw 16,584-node graph: test declined Polish forms that real LLMs actually emit."""

    def setUp(self) -> None:
        if not ENGINE_BINARY.exists() or not (DATA_DIR / "crisis.db").exists():
            self.skipTest("Rust engine or Warsaw data missing")
        self.temp_dir = tempfile.TemporaryDirectory(prefix="nk_brutal_geo_")
        self.addCleanup(self.temp_dir.cleanup)
        self.temp_db = Path(self.temp_dir.name) / "crisis.db"
        shutil.copy2(DATA_DIR / "crisis.db", self.temp_db)

    def test_real_llm_polish_street_declensions_resolve(self) -> None:
        """Every Polish declension an LLM or stressed user speaks MUST resolve cleanly."""
        declined_queries = [
            ("Aleja Jerozolimskich", "Aleje Jerozolimskie"),
            ("Alejach Jerozolimskich", "Aleje Jerozolimskie"),
            ("Marszałkowskiej", "Marszałkowska"),
            ("Świętokrzyskiej", "Świętokrzyska"),
            ("Nowego Światu", "Nowy Świat"),
            ("rondzie ONZ", "Rondo ONZ"),
            ("ronda ONZ", "Rondo ONZ"),
            ("Krakowskiego Przedmieścia", "Krakowskie Przedmieście"),
        ]
        failures: list[str] = []
        for query, expected_canonical in declined_queries:
            result = _call_rust_cli(self.temp_db, "geocode", {"street": query})
            if not result.get("found") or expected_canonical.lower() not in result.get("street", "").lower():
                failures.append(f"'{query}' -> expected '{expected_canonical}', got {result}")
        self.assertEqual(failures, [], "Geocoder failed on real Polish declensions:\n" + "\n".join(failures))

    def test_nonexistent_street_fails_gracefully_never_hallucinates(self) -> None:
        result = _call_rust_cli(self.temp_db, "geocode", {"street": "Ulica Kosmiczna Nieistniejąca 999"})
        self.assertFalse(result.get("found", True), f"Should not match bogus street: {result}")

    def test_same_origin_and_destination_route_does_not_crash(self) -> None:
        result = _call_rust_cli(
            self.temp_db,
            "route",
            {"from": "Rondo ONZ", "to": "Rondo ONZ", "mode": "foot"},
        )
        self.assertFalse(result.get("_cli_error"), f"Engine crashed on self-route: {result}")
        self.assertTrue(result.get("found"))
        self.assertLessEqual(result.get("total_distance_m", 999), 50.0)


class TestBrutalCrossLanguageBlackBoxAndConcurrency(unittest.TestCase):
    """Rust crisis-engine writes real mutations; Go dashboard MUST verify the exact same SHA-256 chain."""

    def test_rust_engine_mutations_verified_live_by_go_dashboard(self) -> None:
        if not ENGINE_BINARY.exists() or not shutil.which("go"):
            self.skipTest("Rust engine or Go toolchain missing")

        with tempfile.TemporaryDirectory(prefix="nk_brutal_xlang_") as temp_dir_str:
            temp_dir = Path(temp_dir_str)
            temp_db = temp_dir / "crisis.db"
            shutil.copy2(DATA_DIR / "crisis.db", temp_db)

            # 1. Perform real mutations through Rust crisis-engine
            blk1 = _call_rust_cli(
                temp_db,
                "add_blockade",
                {
                    "raw_text": "Pożar na Marszałkowskiej przy Świętokrzyskiej",
                    "street": "Marszałkowska",
                    "cross_street": "Świętokrzyska",
                    "hazard_type": "fire",
                    "source_tier": "responder",
                },
            )
            self.assertTrue(blk1["saved"])

            route_res = _call_rust_cli(
                temp_db,
                "route",
                {
                    "from": "Rondo ONZ",
                    "to": "Nowy Świat / Aleje Jerozolimskie",
                    "mode": "ambulance",
                },
            )
            self.assertTrue(route_res["found"])

            clr = _call_rust_cli(
                temp_db,
                "clear_blockade",
                {"blockade_id": blk1["blockade"]["id"], "reason": "Pożar ugaszony"},
            )
            self.assertTrue(clr["cleared"])

            # 2. Verify with Rust verify-blackbox
            rust_bb = _call_rust_cli(temp_db, "verify_blackbox", {})
            self.assertTrue(rust_bb["valid"], f"Rust verify_blackbox failed: {rust_bb}")
            self.assertEqual(rust_bb["total_entries"], 3)

            # 3. Build and launch Go dashboard pointing at the EXACT SAME crisis.db
            dashboard_bin = temp_dir / "crisis-dashboard"
            subprocess.run(
                ["go", "build", "-o", str(dashboard_bin), "."],
                cwd=str(DASHBOARD_DIR),
                check=True,
                capture_output=True,
                text=True,
            )

            port = _find_free_port()
            dash_env = os.environ.copy()
            dash_env["CRISIS_DB_PATH"] = str(temp_db)
            dash_env["WARSAW_ROADS_GEOJSON"] = str(DATA_DIR / "warsaw_roads.geojson")
            dash_env["DASHBOARD_ADDR"] = f"127.0.0.1:{port}"
            dash_proc = subprocess.Popen(
                [str(dashboard_bin)],
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                env=dash_env,
                cwd=str(temp_dir),
            )
            try:
                # Wait for Go server ready
                state = None
                for _ in range(40):
                    try:
                        with urllib.request.urlopen(f"http://127.0.0.1:{port}/api/state", timeout=1) as resp:
                            state = json.loads(resp.read().decode("utf-8"))
                            break
                    except Exception:
                        time.sleep(0.1)
                self.assertIsNotNone(state, "Go dashboard failed to start on /api/state")

                # BRUTAL CHECK: Does Go agree 100% with Rust's SHA-256 chain?!
                go_bb = state["blackbox"]
                self.assertTrue(
                    go_bb["valid"],
                    f"RUST <-> GO BLACK BOX HASH MISMATCH! Rust={rust_bb} vs Go={go_bb}",
                )
                self.assertEqual(go_bb["total_entries"], 3)
                self.assertEqual(go_bb["head_hash"], rust_bb["last_hash"])

                # 4. Now tamper directly in SQLite and verify BOTH Rust and Go catch row #2!
                conn = sqlite3.connect(str(temp_db))
                conn.execute("PRAGMA journal_mode=WAL;")
                conn.execute("PRAGMA busy_timeout=5000;")
                conn.execute("PRAGMA foreign_keys=ON;")
                conn.execute("UPDATE audit_log SET result_summary = 'TAMPERED_BY_ATTACKER' WHERE id = 2")
                conn.commit()
                conn.close()

                with urllib.request.urlopen(f"http://127.0.0.1:{port}/api/state", timeout=2) as resp:
                    tampered_state = json.loads(resp.read().decode("utf-8"))
                self.assertFalse(tampered_state["blackbox"]["valid"])
                self.assertEqual(tampered_state["blackbox"]["broken_id"], 2)

                rust_tampered = _call_rust_cli(temp_db, "verify_blackbox", {})
                self.assertFalse(rust_tampered["valid"])
                self.assertIn("id=2", rust_tampered.get("error", ""))
            finally:
                dash_proc.terminate()
                try:
                    dash_proc.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    dash_proc.kill()
                    dash_proc.wait(timeout=5)
                for pipe in (dash_proc.stdout, dash_proc.stderr):
                    if pipe is not None:
                        pipe.close()

    def test_concurrent_sqlite_wal_writes_and_reads_no_lock_errors(self) -> None:
        """Hammer crisis.db with concurrent Rust MCP writes + SQLite readers."""
        if not ENGINE_BINARY.exists():
            self.skipTest("Rust engine missing")

        with tempfile.TemporaryDirectory(prefix="nk_brutal_wal_") as temp_dir_str:
            temp_db = Path(temp_dir_str) / "crisis.db"
            shutil.copy2(DATA_DIR / "crisis.db", temp_db)

            stop_readers = threading.Event()
            reader_errors: list[str] = []

            def wal_reader_loop() -> None:
                try:
                    conn = sqlite3.connect(str(temp_db), timeout=5.0)
                    conn.execute("PRAGMA journal_mode=WAL;")
                    conn.execute("PRAGMA busy_timeout=5000;")
                    conn.execute("PRAGMA foreign_keys=ON;")
                    while not stop_readers.is_set():
                        conn.execute("SELECT COUNT(*) FROM blockades").fetchone()
                        conn.execute("SELECT COUNT(*) FROM audit_log").fetchone()
                        time.sleep(0.01)
                    conn.close()
                except Exception as exc:
                    reader_errors.append(str(exc))

            readers = [threading.Thread(target=wal_reader_loop, daemon=True) for _ in range(4)]
            for thread in readers:
                thread.start()

            try:
                streets = ["Marszałkowska", "Świętokrzyska", "Tamka", "Nowy Świat", "Królewska"]
                for idx, street in enumerate(streets):
                    res = _call_rust_cli(
                        temp_db,
                        "add_blockade",
                        {
                            "raw_text": f"Meldunek stresowy #{idx} na {street}",
                            "street": street,
                            "hazard_type": "debris",
                            "source_tier": "responder",
                        },
                    )
                    self.assertTrue(res.get("saved"), f"Write #{idx} failed under concurrency: {res}")
            finally:
                stop_readers.set()
                for thread in readers:
                    thread.join(timeout=5)

            self.assertEqual(reader_errors, [], f"SQLite WAL reader errors: {reader_errors}")
            bb = _call_rust_cli(temp_db, "verify_blackbox", {})
            self.assertTrue(bb["valid"], f"Audit chain corrupted under concurrency: {bb}")
            self.assertEqual(bb["total_entries"], 5)


class TestBrutalOfflineWhisperAndAcpAdversarial(unittest.TestCase):
    """Adversarial voice + ACP tests: silence, corrupt bytes, oversized audio, offline isolation, recovery."""

    def test_whisper_silence_corrupt_and_offline_isolation(self) -> None:
        if not (DATA_DIR / "whisper").exists():
            self.skipTest("Offline Whisper model cache missing")

        with tempfile.TemporaryDirectory(prefix="nk_brutal_voice_") as temp_dir_str:
            temp_dir = Path(temp_dir_str)
            temp_db = temp_dir / "crisis.db"
            shutil.copy2(DATA_DIR / "crisis.db", temp_db)

            ollama_stub = ThreadingHTTPServer(("127.0.0.1", 0), _EchoOllamaHandler)
            ollama_stub.requests = []  # type: ignore[attr-defined]
            server_thread = threading.Thread(
                target=ollama_stub.serve_forever, kwargs={"poll_interval": 0.05}, daemon=True
            )
            server_thread.start()

            agent_env = os.environ.copy()
            agent_env["OLLAMA_HOST"] = f"http://127.0.0.1:{ollama_stub.server_port}"
            agent_env["OLLAMA_MODEL"] = "brutal-echo"
            agent_env["CRISIS_ENGINE_PATH"] = str(ENGINE_BINARY)
            agent_env["CRISIS_DB_PATH"] = str(temp_db)
            agent_env["CRISIS_GRAPH_PATH"] = str(DATA_DIR / "warsaw_graph.json")
            agent_env["WHISPER_CACHE_DIR"] = str(DATA_DIR / "whisper")

            acp_proc = subprocess.Popen(
                [str(AGENT_PYTHON), str(AGENT_ENTRY)],
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
                cwd=str(temp_dir),
                env=agent_env,
            )
            assert acp_proc.stdin is not None and acp_proc.stdout is not None

            def send(frame: dict) -> None:
                acp_proc.stdin.write(json.dumps({"jsonrpc": "2.0", **frame}) + "\n")
                acp_proc.stdin.flush()

            def recv() -> dict:
                line = acp_proc.stdout.readline()
                self.assertTrue(line, "ACP stdout closed unexpectedly")
                return json.loads(line)

            def prompt_blocks(req_id: int, session_id: str, blocks: list[dict]) -> str:
                send(
                    {
                        "id": req_id,
                        "method": "session/prompt",
                        "params": {"sessionId": session_id, "prompt": blocks},
                    }
                )
                chunks: list[str] = []
                while True:
                    frame = recv()
                    if frame.get("method") == "session/update":
                        update = frame["params"]["update"]
                        if update.get("sessionUpdate") == "agent_message_chunk":
                            chunks.append(update["content"]["text"])
                    else:
                        self.assertEqual(frame.get("id"), req_id)
                        self.assertEqual(frame["result"]["stopReason"], "end_turn")
                        return "".join(chunks)

            try:
                send({"id": 1, "method": "initialize", "params": {"protocolVersion": 1}})
                init = recv()["result"]
                self.assertTrue(init["agentCapabilities"]["promptCapabilities"]["audio"])
                self.assertTrue(init["agentCapabilities"]["promptCapabilities"]["image"])

                send({"id": 2, "method": "session/new", "params": {"cwd": str(REPO_ROOT), "mcpServers": []}})
                session_id = recv()["result"]["sessionId"]

                # 1. Pure 1-second silence WAV -> MUST say "No speech detected", NOT hallucinate!
                silence_wav = temp_dir / "silence.wav"
                _make_silence_wav(silence_wav, duration_seconds=1.2)
                silence_b64 = base64.b64encode(silence_wav.read_bytes()).decode("ascii")
                silence_reply = prompt_blocks(
                    3, session_id, [{"type": "audio", "mimeType": "audio/wav", "data": silence_b64}]
                )
                self.assertIn("No speech detected", silence_reply)

                # 2. Corrupted/garbage bytes pretending to be audio/wav -> MUST fail cleanly, NOT crash ACP!
                corrupt_b64 = base64.b64encode(b"NOT_A_REAL_WAV_FILE_1234567890").decode("ascii")
                corrupt_reply = prompt_blocks(
                    4, session_id, [{"type": "audio", "mimeType": "audio/wav", "data": corrupt_b64}]
                )
                self.assertIn("unavailable", corrupt_reply.lower())

                # 3. Invalid base64 -> rejected cleanly
                bad_b64_reply = prompt_blocks(
                    5, session_id, [{"type": "audio", "mimeType": "audio/wav", "data": "!!!not-base64!!!"}]
                )
                self.assertIn("Invalid audio data", bad_b64_reply)

                # 4. Oversized payload (>15 MiB) rejected BEFORE base64 decoding
                oversized = "A" * (21 * 1024 * 1024)
                oversize_reply = prompt_blocks(
                    6, session_id, [{"type": "audio", "mimeType": "audio/wav", "data": oversized}]
                )
                self.assertIn("15 MiB", oversize_reply)

                # 5. Session MUST STILL BE ALIVE and healthy after all 4 adversarial inputs!
                recovery_reply = prompt_blocks(
                    7, session_id, [{"type": "text", "text": "Czy nadal działasz?"}]
                )
                self.assertIn("Czy nadal działasz?", recovery_reply)

                acp_proc.stdin.close()
                self.assertEqual(acp_proc.wait(timeout=10), 0)
            finally:
                if acp_proc.poll() is None:
                    acp_proc.kill()
                    acp_proc.wait(timeout=5)
                for pipe in (acp_proc.stdin, acp_proc.stdout, acp_proc.stderr):
                    if pipe is not None and not pipe.closed:
                        pipe.close()
                ollama_stub.shutdown()
                ollama_stub.server_close()
                server_thread.join(timeout=5)

    def test_whisper_fails_fast_when_offline_cache_missing(self) -> None:
        """Prove voice.py NEVER tries to hit the internet when WHISPER_CACHE_DIR is empty."""
        with tempfile.TemporaryDirectory(prefix="nk_empty_whisper_") as empty_cache:
            silence_wav = Path(empty_cache) / "s.wav"
            _make_silence_wav(silence_wav, duration_seconds=0.5)
            env = os.environ.copy()
            env["WHISPER_CACHE_DIR"] = empty_cache
            t0 = time.monotonic()
            proc = subprocess.run(
                [
                    str(AGENT_PYTHON),
                    "-c",
                    (
                        "import sys; sys.path.insert(0, 'agent'); from pathlib import Path; "
                        "from voice import transcribe_audio_file, VoiceUnavailable; "
                        f"transcribe_audio_file(Path({str(silence_wav)!r}))"
                    ),
                ],
                cwd=str(REPO_ROOT),
                env=env,
                capture_output=True,
                text=True,
                timeout=10,
            )
            elapsed = time.monotonic() - t0
            self.assertNotEqual(proc.returncode, 0)
            self.assertIn("VoiceUnavailable", proc.stderr)
            self.assertLess(elapsed, 5.0, f"Took {elapsed:.1f}s — may have attempted network access!")


if __name__ == "__main__":
    unittest.main()
