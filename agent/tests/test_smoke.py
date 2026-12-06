import asyncio
import base64
import json
import os
import shutil
import subprocess
import sys
import tempfile
import threading
import unittest
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path


ROOT = Path(__file__).resolve().parents[2]
FAKE_ENGINE = Path(__file__).with_name("fake_engine.py")
ONE_PIXEL_PNG = (
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8"
    "/x8AAwMCAO+a0uQAAAAASUVORK5CYII="
)
MODEL_IMAGE_PATH = "/this-path-must-not-be-read.png"


def tool_call(name, **arguments):
    return {"role": "assistant", "content": "", "tool_calls": [
        {"function": {"name": name, "arguments": arguments}}
    ]}


class FakeOllama(BaseHTTPRequestHandler):
    def log_message(self, _format, *_args):
        pass

    def do_POST(self):
        if self.path != "/api/chat":
            self.send_error(404)
            return
        payload = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        self.server.requests.append(payload)
        messages = payload["messages"]
        latest = messages[-1]
        if latest["role"] == "user":
            if "BŁĄD BEZPIECZEŃSTWA" in latest["content"]:
                message = tool_call("route", from_node=10, to_node=20, mode="foot")
            elif "HALUCYNUJ" in latest["content"] or "ZMYŚL" in latest["content"]:
                message = {
                    "role": "assistant",
                    "content": "Idź prosto 700 m przez płonącą Marszałkowską!",
                }
            elif "gdzie jestem" in latest["content"]:
                message = {
                    "role": "assistant",
                    "content": "Pomogę Ci dojść do Centrum Nauki Kopernik. Gdzie teraz jesteś? Opisz, co widzisz.",
                }
            elif "Widzę stadion" in latest["content"]:
                message = {"role": "assistant", "content": "Gdzie teraz jesteś? Podaj nazwę ulicy."}
            elif "Opisałem już" in latest["content"]:
                message = tool_call("locate_by_clues", text_clues=["stadion", "woda"])
            elif "co dalej" in latest["content"]:
                # Small models sometimes describe the tool call in text instead of making it.
                message = {"role": "assistant", "content": 'Analizuję. [analyze_photo {"image_url": "x"}]'}
            elif "trasę" in latest["content"]:
                message = tool_call("route", from_node=10, to_node=20, mode="foot")
            elif any(tool["function"]["name"] == "analyze_photo" for tool in payload["tools"]):
                message = tool_call("analyze_photo", image_path=MODEL_IMAGE_PATH)
            else:
                message = tool_call("check_conflicts", street="Marszałkowska")
        else:
            previous_call = next(
                item["tool_calls"][0]["function"]["name"]
                for item in reversed(messages) if item.get("tool_calls")
            )
            if previous_call == "check_conflicts":
                message = tool_call("add_blockade", street="Marszałkowska", hazard_type="fire")
            elif previous_call == "route":
                route = json.loads(latest["content"])
                blockade_id = route["avoided_blockade_ids"][0]
                report_id = route["report_ids"][0]
                message = {
                    "role": "assistant",
                    "content": (
                        f'{route["instructions_md"]} '
                        f"Omiń [Blokada #{blockade_id}] według [Raport #{report_id}]."
                    ),
                }
            elif previous_call == "find_nearest":
                message = {"role": "assistant", "content": json.loads(latest["content"])["instructions_md"]}
            elif previous_call == "analyze_photo":
                result = next(item for item in reversed(messages) if item["role"] == "tool")
                clue = json.loads(result["content"])["text_clues"][0]
                start = "start 77" if any('from="77"' in item["content"] for item in messages
                                          if item["role"] == "system") else ""
                message = {"role": "assistant", "content": f"Odczytano znak: {clue}. {start}"}
            else:
                message = {"role": "assistant", "content": "Zakończono obsługę zgłoszenia."}
        body = json.dumps({"model": payload["model"], "done": True, "message": message}).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


class AgentSmokeTest(unittest.IsolatedAsyncioTestCase):
    async def asyncSetUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.mutation = Path(temp.name) / "blockade.txt"
        self.photo_record = Path(temp.name) / "photo.json"
        stub = ThreadingHTTPServer(("127.0.0.1", 0), FakeOllama)
        stub.requests = []
        self.ollama = stub
        serving = threading.Thread(target=stub.serve_forever, kwargs={"poll_interval": 0.05})
        serving.start()
        self.addCleanup(stub.server_close)
        self.addCleanup(serving.join)
        self.addCleanup(stub.shutdown)
        self.process = await asyncio.create_subprocess_exec(
            sys.executable,
            str(ROOT / "agent" / "acp_agent.py"),
            stdin=asyncio.subprocess.PIPE,
            stdout=asyncio.subprocess.PIPE,
            stderr=asyncio.subprocess.PIPE,
            # Air can launch the agent from outside the repository.
            cwd=temp.name,
            env={
                **os.environ,
                "OLLAMA_HOST": f"http://127.0.0.1:{stub.server_port}",
                "OLLAMA_MODEL": "smoke-test",
                "CRISIS_ENGINE_PATH": sys.executable,
                "CRISIS_ENGINE_ARGS": json.dumps([
                    str(FAKE_ENGINE), str(self.mutation), str(self.photo_record),
                ]),
            },
        )
        self.addAsyncCleanup(self.stop_agent)
        await self.send(id=1, method="initialize", params={"protocolVersion": 1})
        self.assertEqual((await self.response(1))["protocolVersion"], 1)
        await self.send(id=2, method="session/new", params={"cwd": str(ROOT), "mcpServers": []})
        self.session_id = (await self.response(2))["sessionId"]

    async def stop_agent(self):
        self.process.stdin.close()
        try:
            await asyncio.wait_for(self.process.wait(), timeout=5)
        except TimeoutError:
            self.process.kill()
            await self.process.wait()
            self.fail("ACP agent did not shut down after stdin was closed")

    async def send(self, **frame):
        self.process.stdin.write((json.dumps({"jsonrpc": "2.0", **frame}) + "\n").encode())
        await self.process.stdin.drain()

    async def read(self):
        line = await asyncio.wait_for(self.process.stdout.readline(), timeout=20)
        if not line:
            self.fail(f"ACP stdout closed: {(await self.process.stderr.read()).decode()}")
        frame = json.loads(line)
        self.assertEqual(frame["jsonrpc"], "2.0")
        return frame

    async def response(self, request_id):
        frame = await self.read()
        self.assertEqual(frame.get("id"), request_id)
        self.assertIn("result", frame, frame)
        return frame["result"]

    async def prompt(self, text=None, permission=None, image=None, audio=None, audio_mime="audio/wav"):
        blocks = [{"type": "text", "text": text}] if text else []
        if image is not None:
            blocks.append({"type": "image", "mimeType": "image/png", "data": image})
        if audio is not None:
            blocks.append({"type": "audio", "mimeType": audio_mime, "data": audio})
        await self.send(id=3, method="session/prompt", params={
            "sessionId": self.session_id,
            "prompt": blocks,
        })
        chunks = []
        permissions = 0
        while True:
            frame = await self.read()
            if frame.get("method") == "session/update":
                self.assertEqual(frame["params"]["sessionId"], self.session_id)
                update = frame["params"]["update"]
                if update["sessionUpdate"] == "agent_message_chunk":
                    chunks.append(update["content"]["text"])
            elif frame.get("method") == "session/request_permission":
                permissions += 1
                self.assertFalse(self.mutation.exists(), "Engine changed state before permission")
                self.assertIsNotNone(permission, frame)
                params = frame["params"]
                self.assertEqual(params["sessionId"], self.session_id)
                self.assertIn("Marszałkowska", json.dumps(params["toolCall"], ensure_ascii=False))
                self.last_permission = params
                if permission == "cancelled":
                    outcome = {"outcome": "cancelled"}
                else:
                    option = next(option for option in params["options"] if option["kind"] == permission)
                    outcome = {"outcome": "selected", "optionId": option["optionId"]}
                await self.send(id=frame["id"], result={"outcome": outcome})
            else:
                self.assertEqual(frame.get("id"), 3)
                self.assertEqual(frame.get("result"), {"stopReason": "end_turn"}, frame)
                self.assertEqual(permissions, 0 if permission is None else 1)
                return "".join(chunks)

    async def test_passes_route_tool_results_and_citations(self):
        answer = await self.prompt("Wyznacz trasę pieszą.")
        for citation in ("[OSM POI #4821]", "[Blokada #12]", "[Raport #41]"):
            self.assertIn(citation, answer)
        self.assertIn("310 m", answer)
        final_request = self.ollama.requests[-1]
        route_tool = next(
            tool["function"] for tool in final_request["tools"]
            if tool["function"]["name"] == "route"
        )
        self.assertEqual(set(route_tool["parameters"]["required"]), {"from_node", "to_node", "mode"})
        tool_message = final_request["messages"][-1]
        self.assertEqual(tool_message["role"], "tool")
        self.assertIn("310 m", tool_message["content"])

    async def test_permission_denial_never_calls_mutation(self):
        await self.prompt("Zgłoś pożar na Marszałkowskiej.", permission="reject_once")
        self.assertFalse(self.mutation.exists())

    async def test_permission_cancellation_never_calls_mutation(self):
        await self.prompt("Zgłoś pożar na Marszałkowskiej.", permission="cancelled")
        self.assertFalse(self.mutation.exists())

    async def test_permission_acceptance_calls_mutation(self):
        await self.prompt("Zgłoś pożar na Marszałkowskiej.", permission="allow_once")
        self.assertEqual(self.mutation.read_text(encoding="utf-8"), "Marszałkowska")

    def permission_text(self):
        return " ".join(
            item["content"]["text"] for item in self.last_permission["toolCall"].get("content") or []
            if item.get("type") == "content"
        )

    async def test_permission_window_shows_ambulance_impact_before_the_write(self):
        await self.prompt("Zgłoś pożar na Marszałkowskiej.", permission="reject_once")
        impact_call = self.mutation.with_name("impact_calls.txt")
        self.assertEqual(impact_call.read_text(encoding="utf-8"), "Marszałkowska|fire")
        self.assertIn("2 skrzyżowania tracą dojazd karetki", self.permission_text())
        self.assertFalse(self.mutation.exists())
        offered = {tool["function"]["name"] for tool in self.ollama.requests[0]["tools"]}
        self.assertNotIn("impact_preview", offered)

    async def test_failed_impact_preview_is_stated_and_still_asks_permission(self):
        self.mutation.with_name("impact_fails").touch()
        await self.prompt("Zgłoś pożar na Marszałkowskiej.", permission="allow_once")
        self.assertIn("Nie udało się policzyć skutków", self.permission_text())
        self.assertEqual(self.mutation.read_text(encoding="utf-8"), "Marszałkowska")

    async def test_analyzes_acp_attachment_and_removes_temporary_file(self):
        answer = await self.prompt(image=ONE_PIXEL_PNG)
        self.assertIn("ul. Świętokrzyska", answer)
        record = json.loads(self.photo_record.read_text(encoding="utf-8"))
        self.assertEqual(record["data"], ONE_PIXEL_PNG)
        self.assertNotEqual(record["path"], MODEL_IMAGE_PATH)
        self.assertEqual(Path(record["path"]).suffix, ".png")
        self.assertFalse(Path(record["path"]).exists())
        self.assertNotIn(ONE_PIXEL_PNG, json.dumps(self.ollama.requests))

    async def test_analyzes_photo_even_when_model_skips_the_tool(self):
        answer = await self.prompt("Wysłałem zdjęcie, i co dalej?", image=ONE_PIXEL_PNG)
        self.assertIn("ul. Świętokrzyska", answer)
        self.assertIn("start 77", answer)  # the located photo is handed to the model as the start
        self.assertNotIn("[analyze_photo", answer)
        self.assertTrue(self.photo_record.exists())

    async def test_photo_start_leads_straight_to_the_nearest_place_asked_for_earlier(self):
        await self.prompt("Gdzie najbliższa apteka? Nie wiem gdzie jestem.")
        answer = await self.prompt(image=ONE_PIXEL_PNG)
        self.assertIn("240 m", answer)
        self.assertIn("[OSM POI #965: Apteka]", answer)

    async def test_described_view_is_located_instead_of_asking_where_the_user_is(self):
        answer = await self.prompt("Gdzie najbliższa apteka? Widzę stadion i wodę.")
        self.assertNotIn("Gdzie teraz jesteś", answer)
        self.assertIn("[OSM POI #965: Apteka]", answer)

    async def test_located_start_is_remembered_for_the_next_message(self):
        await self.prompt(image=ONE_PIXEL_PNG)
        answer = await self.prompt("Jak dojść do najbliższej apteki?")
        self.assertIn("[OSM POI #965: Apteka]", answer)

    async def test_saying_i_am_not_there_forgets_the_located_start(self):
        await self.prompt(image=ONE_PIXEL_PNG)
        answer = await self.prompt("Nie, ja nie tam. Gdzie najbliższa apteka? Nie wiem gdzie jestem.")
        self.assertNotIn("[OSM POI #965: Apteka]", answer)

    async def test_transcribes_acp_audio_offline_and_rejects_bad_mime(self):
        rejected = await self.prompt(audio=ONE_PIXEL_PNG, audio_mime="audio/x-invalid")
        self.assertIn("WAV, MP3", rejected)

        whisper_cache = ROOT / "data" / "whisper"
        if not whisper_cache.exists() or not shutil.which("espeak-ng"):
            self.skipTest("Offline Whisper model cache or espeak-ng not present")

        with tempfile.TemporaryDirectory() as audio_temp_dir:
            wav_path = Path(audio_temp_dir) / "voice.wav"
            subprocess.run(
                ["espeak-ng", "-v", "pl", "-s", "130", "Zgłaszam pożar na Marszałkowskiej.", "-w", str(wav_path)],
                check=True,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
            )
            encoded_wav = base64.b64encode(wav_path.read_bytes()).decode("ascii")

        answer = await self.prompt(audio=encoded_wav, permission="allow_once")
        self.assertTrue(answer.strip())
        first_user_message = self.ollama.requests[0]["messages"][1]["content"]
        self.assertIn("[Meldunek głosowy / Voice transcript]:", first_user_message)
        self.assertNotIn(encoded_wav[:40], json.dumps(self.ollama.requests))

    async def test_blocks_hallucinated_route_and_forces_route_tool_call(self):
        answer = await self.prompt("HALUCYNUJ trasę dla karetki z ronda ONZ na Nowy Świat.")
        self.assertNotIn("płonącą Marszałkowską", answer)
        self.assertIn("[Blokada #12]", answer)
        self.assertIn("310 m", answer)
        self.assertGreaterEqual(len(self.ollama.requests), 3)

    async def test_blocks_hallucinated_route_asked_for_in_an_earlier_turn(self):
        await self.prompt("Pomóż mi dojść z miejsca gdzie jestem do Centrum Kopernika.")
        answer = await self.prompt("ZMYŚL: widzę stadion i wodę.")  # no routing words in this turn
        self.assertNotIn("płonącą Marszałkowską", answer)
        self.assertIn("310 m", answer)

    async def test_asks_for_unknown_start_instead_of_forcing_route(self):
        answer = await self.prompt("Pomóż mi dojść z miejsca gdzie jestem do Centrum Kopernika.")
        self.assertIn("Gdzie teraz jesteś?", answer)
        self.assertEqual(len(self.ollama.requests), 1)
