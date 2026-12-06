"""JetBrains Air entry point for the offline Warsaw Crisis Navigator."""

import asyncio
import base64
import binascii
import difflib
import json
import logging
import os
import re
import sys
from dataclasses import dataclass, field
from pathlib import Path
from tempfile import TemporaryDirectory
from uuid import uuid4

import httpx
from acp import PROTOCOL_VERSION, Client, RequestError, run_agent
from acp import start_tool_call, text_block, tool_content, update_agent_message, update_tool_call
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
# Read-only engine tool the agent runs itself before asking to close a road; never offered to the model.
IMPACT_PREVIEW_TOOL = "impact_preview"
IMPACT_UNAVAILABLE = "Skutki dla karetek: Nie udało się policzyć skutków. Zdecyduj bez podglądu."
MAX_TOOL_ROUNDS = 8
MAX_CALLS_PER_ROUND = 4
MAX_RESULT_BYTES = 3000
ROUTING_INTENT_KEYWORDS = (
    "tras", "objazd", "dojść", "dojsc", "dojechać", "dojechac",
    "najbliższ", "najblizsz", "droga do", "route", "detour", "nearest", "directions",
)


# Distances, times or turn instructions: what a route invented without the engine would contain.
DIRECTIONS_PATTERN = re.compile(
    r"\d\s*(m|km|metr\w*|min\w*)\b|skręć|skrec|idź prosto|idz prosto|turn (left|right)|go straight",
    re.IGNORECASE,
)


def requires_routing_tool(prompt_text: str) -> bool:
    lowered = prompt_text.lower()
    return any(keyword in lowered for keyword in ROUTING_INTENT_KEYWORDS)


def looks_like_directions(answer: str) -> bool:
    """A clarifying question ("Gdzie teraz jesteś?") is safe; only tool-less directions are blocked."""
    return bool(DIRECTIONS_PATTERN.search(answer))


NOT_THERE = re.compile(
    r"nie\s+(jestem\s+)?(tam|tu|tutaj)\b|to\s+nie\s+(tu|tam)\b|jestem\s+gdzie\s+indziej|not there|wrong place",
    re.IGNORECASE,
)
STATES_LOCATION = re.compile(
    r"\b((jestem|stoj[eę])\s+(w|na|przy|obok|koło|kolo|pod|blisko)\b|znajduj[eę]\s+si[eę]\b|"
    r"zmie[nń]\s+(moj[aą]\s+lok|adres)|i\s*(am|'m)\s+(in|at|on|near)\b)",
    re.IGNORECASE,
)
DESCRIBES_SURROUNDINGS = re.compile(r"widz|obok|naprzeciw|i see|i can see", re.IGNORECASE)
LOCATION_QUESTION = re.compile(r"gdzie\s+(teraz\s+|dokładnie\s+|dokladnie\s+)?jeste[śs]|where are you", re.IGNORECASE)
LOCAL_ID_CITATION = re.compile(r"\[(OSM POI|Blokada|Raport)\s+#\d+", re.IGNORECASE)
NEAREST_PHRASE = re.compile(r"(?:najbliższ\w*|najblizsz\w*|nearest)\s+([^?.!]{1,40})", re.IGNORECASE)
NEAREST_CATEGORY_KEYWORDS = {
    "aptek": "pharmacy", "pharmacy": "pharmacy",
    "szpital": "hospital", "hospital": "hospital",
    "schron": "shelter", "shelter": "shelter",
    "policj": "police", "police": "police",
    "straż": "fire_station", "straz": "fire_station", "fire": "fire_station",
    "metro": "metro_station",
}


_PL_FOLD = str.maketrans("ąćęłńóśźż", "acelnoszz")


def _fold_pl(value: str) -> str:
    return value.lower().translate(_PL_FOLD)


def mentions_place(text: str, place: str) -> bool:
    """True if any meaningful token of `place` (fuzzy/diacritic-folded) appears in `text`."""
    text_tokens = re.findall(r"[a-z0-9]{3,}", _fold_pl(text))
    place_tokens = [
        tok for tok in re.findall(r"[a-z0-9]{3,}", _fold_pl(place))
        if tok not in {"ulica", "aleja", "plac", "rondo", "budynek", "droga"}
    ]
    if not place_tokens or not text_tokens:
        return True
    for p_tok in place_tokens:
        for t_tok in text_tokens:
            if p_tok in t_tok or t_tok in p_tok or difflib.SequenceMatcher(None, p_tok, t_tok).ratio() >= 0.65:
                return True
    return False


def is_ambiguous_candidates(candidates):
    """True when the top two candidates are both plausible and far enough apart to need confirmation."""
    if len(candidates) < 2 or not isinstance(candidates[1], dict):
        return False
    first, second = candidates[0], candidates[1]
    lat0, lon0 = first.get("lat"), first.get("lon")
    lat1, lon1 = second.get("lat"), second.get("lon")
    if all(isinstance(v, (int, float)) for v in (lat0, lon0, lat1, lon1)):
        if abs(lat0 - lat1) + abs(lon0 - lon1) < 0.002:
            return False  # within ~150-200m: effectively the same spot
    elif first.get("intersection") and first.get("intersection") == second.get("intersection"):
        return False
    c0, c1 = first.get("confidence"), second.get("confidence")
    if isinstance(c0, (int, float)) and isinstance(c1, (int, float)):
        return c1 >= 0.5 and (c0 - c1) <= 0.15
    return True


def located_start(tool_result):
    """(place, node_id) of a clear match from analyze_photo/locate_by_clues, 'ambiguous', or None."""
    try:
        result = json.loads(tool_result)
    except ValueError:
        return None
    if not isinstance(result, dict) or not result.get("found"):
        return None
    candidates = result.get("location_candidates", result.get("candidates"))
    if not isinstance(candidates, list) or not candidates or not isinstance(candidates[0], dict):
        return None
    if is_ambiguous_candidates(candidates):
        return "ambiguous"
    if candidates[0].get("node_id") is None:
        return None
    return candidates[0].get("intersection"), candidates[0]["node_id"]


def requested_nearest_category(user_texts):
    """find_nearest category from the latest "najbliższa apteka"-style request, or None."""
    for text in reversed(user_texts):
        match = NEAREST_PHRASE.search(text)
        if not match:
            continue
        target_phrase = match.group(1).lower()
        for keyword, category in NEAREST_CATEGORY_KEYWORDS.items():
            if keyword in target_phrase:
                return category
    return None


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
            payload = {
                "model": self.model,
                "messages": messages,
                "tools": tools,
                "stream": False,
                "options": {"temperature": 0, "num_ctx": 8192},
            }
            if "qwen3" in self.model.lower():
                payload["think"] = False
            response = await self.http.post("api/chat", json=payload)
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
    start: tuple | None = None  # (place, node_id) last located from a photo or description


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
        text = (text + "\n[One photo is attached; its analyze_photo result follows.]").strip()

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
            if tool.name == "analyze_photo":
                continue  # run below by the adapter, never left to the model
            definitions.append({
                "type": "function",
                "function": {
                    "name": tool.name, "description": tool.description or "",
                    "parameters": tool.inputSchema,
                },
            })
        user_message = {"role": "user", "content": text}
        messages = [{"role": "system", "content": SYSTEM_PROMPT}, *session.messages, user_message]
        attempted_writes = set()
        called_tools: set[str] = set()
        routing_guard_retried = False
        citation_guard_retried = False
        photo_messages = []
        user_texts = [item["content"] for item in [*session.messages, user_message] if item["role"] == "user"]
        location_updated = bool(NOT_THERE.search(text) or STATES_LOCATION.search(text))
        if photo is not None or location_updated:
            session.start = None  # a new photo, correction, or explicit location replaces the old pinned start
        if photo is None and location_updated and session.messages:
            # Stop small models from clinging to a street mentioned in an earlier turn.
            messages.append({"role": "system", "content": (
                "Użytkownik właśnie podał lub skorygował swoją lokalizację. Zignoruj wcześniejsze "
                "ulice i punkty startowe z poprzednich wiadomości — wyszukaj wyłącznie nowe miejsce "
                "wskazane w ostatniej wiadomości (przez geocode lub locate_by_clues). "
                "Jeśli narzędzie zwróci found=false, poinformuj wprost, że tego miejsca nie ma na mapie offline."
            )})
        photo_ambiguous = False
        if photo is not None:
            # Small local models often describe the call in text instead of making it, so it always runs here.
            photo_result = await self.execute(session_id, "analyze_photo", {}, tools, photo, attempted_writes)
            called_tools.add("analyze_photo")
            photo_messages = [
                {"role": "assistant", "content": "", "tool_calls": [
                    {"function": {"name": "analyze_photo", "arguments": {}}},
                ]},
                {"role": "tool", "tool_name": "analyze_photo", "content": photo_result},
            ]
            photo_ambiguous = located_start(photo_result) == "ambiguous"
            located = await self.start_from(
                session_id, session, photo_result, user_texts, tools, photo, attempted_writes, called_tools,
            )
            photo_messages += located
            messages.extend(photo_messages)
        if session.start and not (photo is not None and located):
            # A place found in an earlier message is still where they are; only this message names a target.
            pinned = await self.pin_start(
                session_id, session.start, [text], tools, photo, attempted_writes, called_tools,
            )
            photo_messages += pinned
            messages.extend(pinned)
        # The destination is often asked for turns before the user says where they are.
        asked_for_route = any(
            requires_routing_tool(message["content"])
            for message in [*session.messages, user_message] if message["role"] == "user"
        )
        needs_routing = asked_for_route and ("route" in tools or "find_nearest" in tools)
        location_retried = False
        round_definitions = (
            [] if photo_ambiguous else
            [tool_def for tool_def in definitions if tool_def["function"]["name"] == "locate_by_clues"]
            if (not session.start and photo is None and needs_routing
                and "locate_by_clues" in tools and DESCRIBES_SURROUNDINGS.search(text))
            else None
        )
        for round_number in range(MAX_TOOL_ROUNDS + 1):
            active_definitions = definitions if round_definitions is None else round_definitions
            message = await self.model.chat(messages, active_definitions)
            round_definitions = None
            calls = message.get("tool_calls", [])
            if not calls:
                # Never let the model invent [OSM POI #...], [Blokada #...], or [Raport #...] without calling a tool.
                if (
                    not citation_guard_retried and round_number < MAX_TOOL_ROUNDS
                    and not called_tools and LOCAL_ID_CITATION.search(message.get("content", ""))
                ):
                    citation_guard_retried = True
                    messages = [*messages, {"role": "user", "content": (
                        "BŁĄD BEZPIECZEŃSTWA: Zacytowałeś [OSM POI #...], [Blokada #...] lub [Raport #...] "
                        "bez wywołania żadnego narzędzia w tej turze! Nie wymyślaj ID ani nie potwierdzaj zmian z pamięci. "
                        "Wywołaj teraz odpowiednie narzędzie (geocode, locate_by_clues, add_blockade, clear_blockade lub list_blockades)."
                    )}]
                    continue
                if (
                    not location_retried and round_number < MAX_TOOL_ROUNDS and session.start
                    and LOCATION_QUESTION.search(message.get("content", ""))
                ):
                    location_retried = True
                    messages = [*messages, message, {"role": "user", "content": (
                        f'Moje położenie jest już ustalone: {session.start[0]} (użyj from="{session.start[1]}"). '
                        "Nie pytaj o nie, wywołaj teraz narzędzie `route` lub odpowiedz na moją wiadomość."
                    )}]
                    continue
                if (
                    not location_retried and round_number < MAX_TOOL_ROUNDS and "locate_by_clues" in tools
                    and not (called_tools & {"analyze_photo", "locate_by_clues"})
                    and DESCRIBES_SURROUNDINGS.search(text)
                    and LOCATION_QUESTION.search(message.get("content", ""))
                ):
                    # Small models ask "where are you?" even right after the user described it.
                    location_retried = True
                    messages = [*messages, message, {"role": "user", "content": (
                        "Opisałem już, co widzę. Wywołaj teraz locate_by_clues z widocznymi obiektami "
                        "z moich wiadomości jako text_clues, zamiast pytać o moje położenie."
                    )}]
                    round_definitions = [
                        tool_def for tool_def in definitions if tool_def["function"]["name"] == "locate_by_clues"
                    ]
                    continue
                if (
                    needs_routing
                    and not (called_tools & {"route", "find_nearest", *WRITE_TOOLS, "list_blockades", "verify_blackbox"})
                    and looks_like_directions(message.get("content", ""))
                ):
                    if not routing_guard_retried and round_number < MAX_TOOL_ROUNDS:
                        routing_guard_retried = True
                        start_hint = (
                            f' Punkt startowy użytkownika to {session.start[0]} — wywołaj `route` z from="{session.start[1]}".'
                            if session.start else
                            " Jeśli nie znasz punktu startowego, najpierw wywołaj `locate_by_clues` z opisu otoczenia."
                        )
                        messages = [
                            {"role": "system", "content": SYSTEM_PROMPT},
                            *session.messages,  # the destination may have been named in an earlier turn
                            user_message,
                            *photo_messages,
                            {
                                "role": "user",
                                "content": (
                                    "BŁĄD BEZPIECZEŃSTWA: Musisz wywołać narzędzie `route` lub `find_nearest` "
                                    f"(NIE pisz tekstu trasy bez wywołania narzędzia; nie powtarzaj tego nagłówka).{start_hint}"
                                ),
                            },
                        ]
                        definitions = [
                            tool_def for tool_def in definitions
                            if tool_def["function"]["name"] in {"route", "find_nearest", "geocode", "locate_by_clues"}
                        ]
                        continue
                    safe_refusal = (
                        "Nie mogę wyznaczyć tej trasy z mapy offline, a nie podam drogi z pamięci. "
                        "Prowadzę do ulicy albo do najbliższego szpitala, apteki, schronu, policji, "
                        "straży pożarnej lub metra. / "
                        "I cannot compute this route from the offline map and will not guess one. "
                        "I can guide you to a street or the nearest hospital, pharmacy, shelter, "
                        "police station, fire station or metro."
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
            deferred = []
            for call in calls:
                function = call["function"]
                name, arguments = function["name"], function["arguments"]
                if (
                    name == "geocode" and location_updated and photo is None and session.messages
                    and isinstance(arguments.get("street"), str) and arguments["street"].strip()
                    and not mentions_place(text, arguments["street"])
                ):
                    # Reject stale streets carried over from earlier turns (e.g. "Złota" when user said "The Tides").
                    stale = arguments["street"]
                    messages.append({"role": "tool", "tool_name": name, "content": compact_json({
                        "found": False,
                        "error": (
                            f"Ulica '{stale}' nie pochodzi z ostatniej wiadomości użytkownika. "
                            "Wywołaj geocode wyłącznie z nowym miejscem podanym w ostatniej wiadomości "
                            "(bez cross_street ze starszych tur)."
                        ),
                    })})
                    continue
                called_tools.add(name)
                content = await self.execute(session_id, name, arguments, tools, photo, attempted_writes)
                messages.append({"role": "tool", "tool_name": name, "content": content})
                if name == "locate_by_clues":
                    if location_updated:
                        try:
                            clue_data = json.loads(content)
                            if isinstance(clue_data, dict) and clue_data.get("found") is False:
                                msg = clue_data.get("message") or clue_data.get("error")
                                if msg:
                                    await self.say(session_id, msg)
                                    session.messages = [*session.messages, user_message, {"role": "assistant", "content": msg}][-16:]
                                    return PromptResponse(stop_reason="end_turn")
                        except ValueError:
                            pass
                    located = await self.start_from(
                        session_id, session, content, user_texts, tools, photo, attempted_writes, called_tools,
                    )
                    if located_start(content) == "ambiguous":
                        round_definitions = []  # Force confirmation question instead of silently routing.
                    deferred += located
                elif name == "geocode" and location_updated:
                    # When the user explicitly updates their location and geocode resolves it, pin it as session.start.
                    try:
                        geo = json.loads(content)
                        if isinstance(geo, dict) and geo.get("found") and geo.get("node_id") is not None:
                            label = geo.get("poi_name") or geo.get("street") or "wskazane miejsce"
                            session.start = (label, geo["node_id"])
                        elif isinstance(geo, dict) and geo.get("found") is False and geo.get("error"):
                            # Return the engine's honest not-found message directly so the model never clings to a prior turn's place.
                            await self.say(session_id, geo["error"])
                            session.messages = [*session.messages, user_message, {"role": "assistant", "content": geo["error"]}][-16:]
                            return PromptResponse(stop_reason="end_turn")
                    except ValueError:
                        pass
            if deferred:
                photo_messages += deferred
                messages.extend(deferred)
        await self.say(session_id, "Osiągnięto limit wywołań narzędzi. / The tool-call limit was reached.")
        return PromptResponse(stop_reason="end_turn")

    async def start_from(self, session_id, session, tool_result, user_texts, tools, photo, attempted_writes, called_tools):
        """Messages for a place a tool just located, an ambiguity reminder, or [] when none found."""
        start = located_start(tool_result)
        if not start:
            return []
        if start == "ambiguous":
            # AGENTS.md Rule 4: never silently guess among multiple plausible matches.
            return [{"role": "system", "content": (
                "Narzędzie zwróciło kilka prawdopodobnych lokalizacji (niejednoznaczne dopasowanie). "
                "NIE zgaduj i NIE wyznaczaj jeszcze trasy. Przedstaw użytkownikowi 2–3 najlepsze "
                "kandydatury z ich charakterystycznymi punktami i dokładnymi cytowaniami [OSM POI #...], "
                "a następnie zadaj jedno krótkie, spokojne pytanie potwierdzające."
            )}]
        session.start = start
        return await self.pin_start(session_id, start, user_texts, tools, photo, attempted_writes, called_tools)

    async def pin_start(self, session_id, start, user_texts, tools, photo, attempted_writes, called_tools):
        """Messages that pin a known place as the user's start, routing on if they asked for a nearest place."""
        place, node_id = start
        # Small models keep asking "where are you?" after a tool answered it.
        messages = [{"role": "system", "content": (
            f"Ustalono położenie użytkownika: {place}. To jest jego punkt startowy: nie pytaj, "
            "gdzie jest, ani o nazwę ulicy. Jeśli prosił o trasę, wywołaj route z "
            f'from="{node_id}". To numer węzła mapy, nie POI: nie pokazuj go użytkownikowi.'
        )}]
        category = requested_nearest_category(user_texts)
        if category and "find_nearest" in tools and "find_nearest" not in called_tools:
            # They already said where to go; route there instead of waiting for the model to.
            arguments = {"from": str(node_id), "category": category, "mode": "foot"}
            nearest = await self.execute(session_id, "find_nearest", arguments, tools, photo, attempted_writes)
            called_tools.add("find_nearest")
            messages += [
                {"role": "assistant", "content": "", "tool_calls": [
                    {"function": {"name": "find_nearest", "arguments": arguments}},
                ]},
                {"role": "tool", "tool_name": "find_nearest", "content": nearest},
            ]
        return messages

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
                impact = await self.preview_impact(arguments) if name == "add_blockade" else None
                if impact:
                    await self.connection.session_update(session_id, update_tool_call(
                        tool_call_id, content=[tool_content(text_block(impact))],
                    ))
                if not await self.approve(session_id, tool_call_id, target, arguments, impact):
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

    async def preview_impact(self, arguments):
        """What the closure would do to ambulance access, computed by the engine before the operator decides."""
        try:
            result = await self.engine.call_tool(IMPACT_PREVIEW_TOOL, arguments)
        except EngineUnavailable:
            LOG.exception("Impact preview failed")
            return IMPACT_UNAVAILABLE
        data = json.loads(tool_result(result))
        if result.isError:
            LOG.warning("Impact preview returned an error: %s", data)
            return IMPACT_UNAVAILABLE
        if data.get("found") is False:
            return "Skutki dla karetek: Nie udało się policzyć skutków, bo tej ulicy nie da się jednoznacznie wskazać na mapie."
        summary = data.get("summary_pl")
        return f"Skutki dla karetek: {summary}" if isinstance(summary, str) and summary else IMPACT_UNAVAILABLE

    async def approve(self, session_id, tool_call_id, title, arguments, impact=None):
        try:
            response = await self.connection.request_permission(
                session_id,
                ToolCallUpdate(
                    tool_call_id=tool_call_id, title=title, kind="edit", status="pending", raw_input=arguments,
                    content=[tool_content(text_block(impact))] if impact else None,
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
            # CPU-only Ollama needs over 2 min for one answer on a laptop; a GPU needs seconds.
            timeout=httpx.Timeout(300, connect=5),
        ) as http,
    ):
        await run_agent(CrisisAgent(Ollama(http), engine))


if __name__ == "__main__":
    logging.basicConfig(level=logging.WARNING, stream=sys.stderr)
    asyncio.run(main())
