"""Keep one local Rust MCP process available to all ACP sessions."""

import asyncio
import json
import os
import sys
from datetime import timedelta
from pathlib import Path
from typing import Any

from mcp import ClientSession, StdioServerParameters
from mcp.client.stdio import stdio_client
from mcp.types import CallToolResult, PaginatedRequestParams, Tool


REPO_ROOT = Path(__file__).resolve().parents[1]
DEFAULT_ENGINE_PATH = REPO_ROOT / "engine" / "target" / "release" / "crisis-engine"


class EngineUnavailable(RuntimeError):
    """The local MCP engine did not provide a usable protocol response."""


def _server_parameters() -> StdioServerParameters:
    command = Path(os.environ.get("CRISIS_ENGINE_PATH") or DEFAULT_ENGINE_PATH).expanduser()
    try:
        args = json.loads(os.environ.get("CRISIS_ENGINE_ARGS", "[]"))
    except json.JSONDecodeError as exc:
        raise ValueError("CRISIS_ENGINE_ARGS must be a JSON array of strings.") from exc
    if not isinstance(args, list) or not all(isinstance(arg, str) for arg in args):
        raise ValueError("CRISIS_ENGINE_ARGS must be a JSON array of strings.")

    env = {
        name: os.environ[name]
        for name in (
            "CRISIS_DATA_DIR",
            "CRISIS_DB_PATH",
            "CRISIS_BACKUP_DIR",
            "CRISIS_GRAPH_PATH",
            "WARSAW_GRAPH_PATH",
            "OLLAMA_HOST",
            "OLLAMA_MODEL",
            "OLLAMA_VLM_MODEL",
        )
        if name in os.environ
    }
    return StdioServerParameters(command=str(REPO_ROOT / command), args=args, cwd=REPO_ROOT, env=env)


class EngineClient:
    def __init__(self) -> None:
        self._active = False
        self._task: asyncio.Task[None] | None = None
        self._ready: asyncio.Future[ClientSession | EngineUnavailable] | None = None
        self._stop = asyncio.Event()

    async def __aenter__(self) -> "EngineClient":
        self._active = True
        return self

    async def __aexit__(self, *_: object) -> None:
        self._active = False
        self._stop.set()
        if self._task is not None:
            await self._task

    async def _run(
        self,
        params: StdioServerParameters,
        ready: asyncio.Future[ClientSession | EngineUnavailable],
    ) -> None:
        # The SDK's AnyIO transport scopes must open and close in the same task.
        try:
            async with stdio_client(params, errlog=sys.stderr) as (read, write):
                async with ClientSession(read, write, read_timeout_seconds=timedelta(seconds=30)) as session:
                    await session.initialize()
                    ready.set_result(session)
                    await self._stop.wait()
        except Exception as exc:
            if not ready.done():
                error = EngineUnavailable(f"Could not start the MCP engine ({params.command}): {exc}")
                error.__cause__ = exc
                ready.set_result(error)

    async def _session(self) -> ClientSession:
        if not self._active:
            raise RuntimeError("Use EngineClient inside its async context manager.")
        if self._task is not None and self._stop.is_set():
            await asyncio.shield(self._task)
        if self._task is None or self._task.done():
            try:
                params = _server_parameters()
            except ValueError as exc:
                raise EngineUnavailable(str(exc)) from exc
            self._stop.clear()
            self._ready = asyncio.get_running_loop().create_future()
            self._task = asyncio.create_task(self._run(params, self._ready))
        assert self._ready is not None
        result = await asyncio.shield(self._ready)
        if isinstance(result, EngineUnavailable):
            raise result
        return result

    def _disconnect(self, session: ClientSession) -> None:
        if self._ready is not None and self._ready.done() and self._ready.result() is session:
            self._stop.set()

    async def list_tools(self) -> list[Tool]:
        session = await self._session()
        tools: list[Tool] = []
        cursor: str | None = None
        seen_cursors: set[str] = set()
        try:
            while True:
                params = PaginatedRequestParams(cursor=cursor) if cursor is not None else None
                page = await session.list_tools(params=params)
                tools.extend(page.tools)
                cursor = page.nextCursor
                if cursor is None:
                    return tools
                if cursor in seen_cursors:
                    raise ValueError("The MCP engine repeated a tools/list pagination cursor.")
                seen_cursors.add(cursor)
        except Exception as exc:
            self._disconnect(session)
            raise EngineUnavailable(f"MCP tool discovery failed: {exc}") from exc

    async def call_tool(self, name: str, arguments: dict[str, Any]) -> CallToolResult:
        session = await self._session()
        try:
            # OCR plus up to three VLM questions; a CPU-only laptop needs minutes, a GPU seconds.
            timeout = timedelta(seconds=300) if name == "analyze_photo" else None
            return await session.call_tool(name, arguments, read_timeout_seconds=timeout)
        except Exception as exc:
            self._disconnect(session)
            # A write may have reached the engine before the response failed.
            # Let the caller inspect state before retrying the operation.
            raise EngineUnavailable(f"MCP did not confirm the result of {name}: {exc}") from exc
