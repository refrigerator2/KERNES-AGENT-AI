"""JetBrains Air entry point for the offline Warsaw Crisis Navigator."""

import asyncio
import base64
import binascii
import json
import logging
import os
import sys
from dataclasses import dataclass, field
from pathlib import Path
from tempfile import TemporaryDirectory
from uuid import uuid4

import httpx
from acp import PROTOCOL_VERSION, Client, RequestError, run_agent
from acp import start_tool_call, update_agent_message, update_tool_call
from acp.schema import (
    AgentCapabilities,
    AllowedOutcome,
    AudioContentBlock,
    ImageContentBlock,
    Implementation,
    InitializeResponse,
    NewSessionResponse,
    PermissionOption,
    PromptCapabilities,
    PromptResponse,
    TextContentBlock,
    ToolCallUpdate,
)

from engine import EngineClient, EngineUnavailable
from prompts import SYSTEM_PROMPT
from voice import VoiceUnavailable, transcribe_audio_file

LOG = logging.getLogger(__name__)
WRITE_TOOLS = {"add_blockade", "clear_blockade", "resolve_conflict"}
ALLOWED_TOOLS = WRITE_TOOLS | {
    "geocode", "locate_by_clues", "analyze_photo", "check_conflicts",
    "route", "find_nearest", "enrich_route_with_landmarks",
    "list_blockades", "verify_blackbox",
}
MAX_TOOL_ROUNDS = 8
MAX_CALLS_PER_ROUND = 4
MAX_RESULT_BYTES = 3000
ROUTING_INTENT_KEYWORDS = (
    "tras", "objazd", "dojść", "dojsc", "dojechać", "dojechac",
    "najbliższ", "najblizsz", "droga do", "route", "detour", "nearest", "directions",
)


def requires_routing_tool(prompt_text: str) -> bool:
    lowered = prompt_text.lower()
    return any(keyword in lowered for keyword in ROUTING_INTENT_KEYWORDS)
MAX_IMAGE_BYTES = 10 * 1024 * 1024
IMAGE_EXTENSIONS = {"image/png": ".png", "image/jpeg": ".jpg", "image/webp": ".webp"}
MAX_AUDIO_BYTES = 15 * 1024 * 1024
AUDIO_EXTENSIONS = {
    "audio/wav": ".wav",
    "audio/x-wav": ".wav",
    "audio/mpeg": ".mp3",
    "audio/mp3": ".mp3",
    "audio/ogg": ".ogg",
    "audio/webm": ".webm",
    "audio/mp4": ".m4a",
    "audio/x-m4a": ".m4a",
    "audio/flac": ".flac",
}


def compact_json(value, *, sort_keys=False):
    return json.dumps(
        value, ensure_ascii=False, separators=(",", ":"), sort_keys=sort_keys, allow_nan=False,
    )


def tool_result(result):
    data = result.structuredContent
    if data is None:
        blocks = [block.text for block in result.content if block.type == "text"]
        if len(blocks) == 1:
            try:
                data = json.loads(blocks[0])
            except json.JSONDecodeError:
                data = {"text": blocks[0]}
        else:
            data = {"text": blocks}
    if result.isError:
        data = {"error": "engine_tool_failed", "details": data}
    payload = compact_json(data)
    if len(payload.encode("utf-8")) > MAX_RESULT_BYTES:
        return compact_json({
            "status": "failed" if result.isError else "completed",
            "details": "Tool output exceeded the agent context budget. "
                       "Do not invent details or repeat a completed operation.",
        })
    return payload


class ModelUnavailable(RuntimeError):
    """The configured Ollama endpoint could not produce a usable response."""


class MutationUnconfirmed(EngineUnavailable):
    """The engine may have applied the approved mutation before disconnecting."""


class Ollama:
    def __init__(self, http):
        self.http = http
        self.model = os.environ.get("OLLAMA_MODEL", "qwen2.5:7b")

    async def chat(self, messages, tools):
        try:
            response = await self.http.post(
                "api/chat",
                json={
                    "model": self.model,
                    "messages": messages,
                    "tools": tools,
                    "stream": False,
                    "options": {"temperature": 0},
                },
            )
            response.raise_for_status()
            message = response.json()["message"]
            if not isinstance(message, dict) or message.get("role") != "assistant":
                raise ValueError("invalid assistant message")
            if not isinstance(message.get("content", ""), str):
                raise ValueError("invalid assistant content")
            calls = message.get("tool_calls")
            if calls is None:
                message.pop("tool_calls", None)
                calls = []
            if not isinstance(calls, list) or not all(
                isinstance(call, dict) and isinstance(call.get("function"), dict)
                and isinstance(call["function"].get("name"), str)
                and isinstance(call["function"].get("arguments"), dict)
                for call in calls
            ):
                raise ValueError("invalid tool calls")
            return message
        except (httpx.HTTPError, KeyError, TypeError, ValueError) as error:
            raise ModelUnavailable(f"Ollama chat failed: {error}") from error


@dataclass
class Session:
    messages: list[dict] = field(default_factory=list)
    active: asyncio.Task | None = None


def _decode_attachment(block, max_bytes, allowed_extensions, label, stem, directory):
    if block.mime_type not in allowed_extensions:
        raise ValueError(f"Unsupported {label} format: {block.mime_type}.")
    if len(block.data) > 4 * ((max_bytes + 2) // 3):
        raise ValueError(f"The {label} must be {max_bytes // (1024 * 1024)} MiB or smaller.")
    try:
        raw_bytes = base64.b64decode(block.data, validate=True)
    except (ValueError, binascii.Error) as error:
        raise ValueError(f"Invalid {label} data.") from error
    if not raw_bytes or len(raw_bytes) > max_bytes:
        raise ValueError(f"The {label} must be nonempty and {max_bytes // (1024 * 1024)} MiB or smaller.")
    attachment_path = Path(directory) / (stem + allowed_extensions[block.mime_type])
    attachment_path.write_bytes(raw_bytes)
    return attachment_path


def prompt_content(blocks, directory):
    text = "\n".join(block.text for block in blocks if isinstance(block, TextContentBlock))
    images = [block for block in blocks if isinstance(block, ImageContentBlock)]
    audios = [block for block in blocks if isinstance(block, AudioContentBlock)]

    photo_path = None
    if images:
        if len(images) != 1 or images[0].mime_type not in IMAGE_EXTENSIONS:
            raise ValueError("Attach one PNG, JPEG, or WebP image.")
        photo_path = _decode_attachment(images[0], MAX_IMAGE_BYTES, IMAGE_EXTENSIONS, "image", "photo", directory)
        text = (text + "\n[One photo is attached. For photo localization, call analyze_photo.]").strip()

    audio_path = None
    if audios:
        if len(audios) != 1 or audios[0].mime_type not in AUDIO_EXTENSIONS:
            raise ValueError("Attach one WAV, MP3, OGG, WebM, M4A, or FLAC audio clip.")
        audio_path = _decode_attachment(audios[0], MAX_AUDIO_BYTES, AUDIO_EXTENSIONS, "audio", "voice", directory)

    return text.strip(), photo_path, audio_path


class CrisisAgent:
    def __init__(self, model: Ollama, engine: EngineClient):
        self.model = model
        self.engine = engine
        self.sessions: dict[str, Session] = {}
        self.connection: Client

    def on_connect(self, conn: Client):
        self.connection = conn

    async def initialize(self, protocol_version, **kwargs):
        return InitializeResponse(
            protocol_version=PROTOCOL_VERSION,
            agent_capabilities=AgentCapabilities(
                prompt_capabilities=PromptCapabilities(image=True, audio=True),
            ),
            agent_info=Implementation(
                name="nawigator-kryzysowy", title="Nawigator Kryzysowy", version="0.1.0",
            ),
        )

    async def new_session(self, cwd, **kwargs):
        session_id = str(uuid4())
        self.sessions[session_id] = Session()
        return NewSessionResponse(session_id=session_id)

    async def cancel(self, session_id, **kwargs):
        session = self.sessions.get(session_id)
        if session and session.active:
            session.active.cancel()

    async def prompt(self, session_id, prompt, **kwargs):
        session = self.sessions.get(session_id)
        if session is None or session.active is not None:
            raise RequestError.invalid_params({"sessionId": session_id})
        session.active = asyncio.create_task(self.run_turn(session_id, session, prompt))
        try:
            return await session.active
        except asyncio.CancelledError:
            return PromptResponse(stop_reason="cancelled")
        finally:
            session.active = None

    async def say(self, session_id, message):
        await self.connection.session_update(
            session_id, update_agent_message(TextContentBlock(type="text", text=message)),
        )

    async def run_turn(self, session_id, session, prompt):
        with TemporaryDirectory(prefix="crisis-agent-") as directory:
            try:
                text, photo, audio = prompt_content(prompt, directory)
                if audio is not None:
                    transcript = await asyncio.to_thread(transcribe_audio_file, audio)
                    if not transcript:
                        raise ValueError("Nie rozpoznano mowy w nagraniu. / No speech detected in the audio.")
                    voice_prefix = f"[Meldunek głosowy / Voice transcript]: {transcript}"
                    text = f"{voice_prefix}\n{text}".strip() if text else voice_prefix
                if not text:
                    raise ValueError("Enter a text prompt, attach a photo, or send a voice clip.")
            except ValueError as error:
                await self.say(session_id, str(error))
                return PromptResponse(stop_reason="end_turn")
            except VoiceUnavailable:
                LOG.exception("Offline Whisper transcription unavailable")
                await self.say(
                    session_id,
                    "Transkrypcja głosowa offline jest niedostępna. / Offline voice transcription is unavailable.",
                )
                return PromptResponse(stop_reason="end_turn")

            try:
                tools = {
                    tool.name: tool for tool in await self.engine.list_tools()
                    if tool.name in ALLOWED_TOOLS
                    and (tool.name != "analyze_photo" or photo is not None)
                }
                if photo is not None and "analyze_photo" not in tools:
                    await self.say(session_id, "Analiza zdjęć jest niedostępna. / Photo analysis is unavailable.")
                    return PromptResponse(stop_reason="end_turn")
                return await self.run_tool_loop(session_id, session, text, photo, tools)
            except MutationUnconfirmed:
                LOG.exception("Local MCP engine disconnected during a mutation")
                await self.say(
                    session_id,
                    "Brak potwierdzenia zapisu. Sprawdź stan blokad przed ponowieniem. / "
                    "Write outcome unknown. Check the blockade state before retrying.",
                )
            except EngineUnavailable:
                LOG.exception("Local MCP engine unavailable")
                await self.say(session_id, "Silnik lokalny jest niedostępny. / The local engine is unavailable.")
            except ModelUnavailable:
                LOG.exception("Local model unavailable")
                await self.say(session_id, "Model Ollama jest niedostępny. / The Ollama model is unavailable.")
            return PromptResponse(stop_reason="end_turn")

    async def run_tool_loop(self, session_id, session, text, photo, tools):
        definitions = []
        for tool in tools.values():
            # The adapter supplies the path of the actual ACP attachment.
            parameters = {"type": "object", "properties": {}} if tool.name == "analyze_photo" else tool.inputSchema
            definitions.append({
                "type": "function",
                "function": {
                    "name": tool.name, "description": tool.description or "",
                    "parameters": parameters,
                },
            })
        user_message = {"role": "user", "content": text}
        messages = [{"role": "system", "content": SYSTEM_PROMPT}, *session.messages, user_message]
        attempted_writes = set()
        called_tools: set[str] = set()
        routing_guard_retried = False
        needs_routing = requires_routing_tool(text) and ("route" in tools or "find_nearest" in tools)
        for round_number in range(MAX_TOOL_ROUNDS + 1):
            message = await self.model.chat(messages, definitions)
            calls = message.get("tool_calls", [])
            if not calls:
                if needs_routing and not (called_tools & {"route", "find_nearest"}):
                    if not routing_guard_retried and round_number < MAX_TOOL_ROUNDS:
                        routing_guard_retried = True
                        messages = [
                            {"role": "system", "content": SYSTEM_PROMPT},
                            user_message,
                            {
                                "role": "user",
                                "content": (
                                    "BŁĄD BEZPIECZEŃSTWA: Musisz wywołać narzędzie `route` lub `find_nearest` "
                                    "(NIE pisz tekstu trasy bez wywołania narzędzia)."
                                ),
                            },
                        ]
                        definitions = [
                            tool_def for tool_def in definitions
                            if tool_def["function"]["name"] in {"route", "find_nearest", "geocode"}
                        ]
                        continue
                    safe_refusal = (
                        "Ze względów bezpieczeństwa nie mogę podać trasy bez obliczeń silnika mapowego. "
                        "Podaj dokładną ulicę startową i docelową. / "
                        "For safety, I cannot provide a route without the offline routing engine. "
                        "Please specify exact start and destination streets."
                    )
                    await self.say(session_id, safe_refusal)
                    return PromptResponse(stop_reason="end_turn")
                answer = message.get("content", "").strip()
                if not answer:
                    raise ModelUnavailable("Ollama returned an empty answer")
                await self.say(session_id, answer)
                session.messages = [*session.messages, user_message, {"role": "assistant", "content": answer}][-16:]
                return PromptResponse(stop_reason="end_turn")
            if round_number == MAX_TOOL_ROUNDS or len(calls) > MAX_CALLS_PER_ROUND:
                break
            messages.append(message)
            for call in calls:
                function = call["function"]
                name, arguments = function["name"], function["arguments"]
                called_tools.add(name)
                content = await self.execute(session_id, name, arguments, tools, photo, attempted_writes)
                messages.append({"role": "tool", "tool_name": name, "content": content})
        await self.say(session_id, "Osiągnięto limit wywołań narzędzi. / The tool-call limit was reached.")
        return PromptResponse(stop_reason="end_turn")

    async def execute(self, session_id, name, arguments, tools, photo, attempted_writes):
        if name not in tools:
            return '{"error":"tool_unavailable"}'
        if name == "analyze_photo":
            arguments = {"image_path": str(photo)}
        write = name in WRITE_TOOLS
        tool_call_id = str(uuid4())
        description = compact_json(arguments, sort_keys=True)
        if write and len(description) > 1000:
            return '{"error":"mutation_arguments_too_long_to_review"}'
        target = f"{name} {description}" if write else name
        kind = "edit" if write else "search"
        status = "pending" if write else "in_progress"
        await self.connection.session_update(session_id, start_tool_call(
            tool_call_id, title=target, kind=kind, status=status,
            raw_input=arguments if name != "analyze_photo" else None,
        ))
        mutation_dispatched = False
        try:
            if write:
                if target in attempted_writes:
                    return await self.finish_tool(
                        session_id, tool_call_id, False, '{"error":"mutation_already_attempted"}',
                    )
                attempted_writes.add(target)
                if not await self.approve(session_id, tool_call_id, target, arguments):
                    return await self.finish_tool(
                        session_id, tool_call_id, False, '{"error":"operator_did_not_approve"}',
                    )
                await self.connection.session_update(
                    session_id, update_tool_call(tool_call_id, status="in_progress"),
                )
            mutation_dispatched = write
            result = await self.engine.call_tool(name, arguments)
        except EngineUnavailable as error:
            await self.finish_tool(
                session_id, tool_call_id, False,
                '{"error":"engine_connection_lost"}',
            )
            if mutation_dispatched:
                raise MutationUnconfirmed(str(error)) from error
            raise
        except asyncio.CancelledError:
            status = {"error": "cancelled"}
            if mutation_dispatched:
                status["write_state"] = "unknown"
            await self.finish_tool(
                session_id, tool_call_id, False,
                compact_json(status),
            )
            raise
        return await self.finish_tool(session_id, tool_call_id, not result.isError, tool_result(result))

    async def approve(self, session_id, tool_call_id, title, arguments):
        try:
            response = await self.connection.request_permission(
                session_id,
                ToolCallUpdate(
                    tool_call_id=tool_call_id, title=title, kind="edit", status="pending", raw_input=arguments,
                ),
                [
                    PermissionOption(option_id="allow", name="Zatwierdź / Approve", kind="allow_once"),
                    PermissionOption(option_id="deny", name="Odrzuć / Reject", kind="reject_once"),
                ],
            )
        except RequestError:
            LOG.warning("ACP client could not request permission for %s", tool_call_id)
            return False
        return isinstance(response.outcome, AllowedOutcome) and response.outcome.option_id == "allow"

    async def finish_tool(self, session_id, tool_call_id, success, result):
        await self.connection.session_update(session_id, update_tool_call(
            tool_call_id, status="completed" if success else "failed", raw_output=result,
        ))
        return result


async def main():
    host = os.environ.get("OLLAMA_HOST", "http://127.0.0.1:11434")
    if "://" not in host:
        host = f"http://{host}"
    async with (
        EngineClient() as engine,
        httpx.AsyncClient(
            base_url=host.rstrip("/") + "/", trust_env=False,
            timeout=httpx.Timeout(120, connect=5),
        ) as http,
    ):
        await run_agent(CrisisAgent(Ollama(http), engine))


if __name__ == "__main__":
    logging.basicConfig(level=logging.WARNING, stream=sys.stderr)
    asyncio.run(main())
