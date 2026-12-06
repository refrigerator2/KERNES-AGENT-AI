# Nawigator Kryzysowy — Python ACP agent

The agent connects JetBrains Air to Ollama and a local Rust MCP process. It discovers tool schemas at runtime. The Rust engine owns the Warsaw graph, SQLite state, routing, OCR, audit log and backups.

## Run in JetBrains Air

1. From the repository root, create a Python 3.10–3.14 environment and install the dependencies.

   ```sh
   python3 -m venv agent/.venv
   agent/.venv/bin/python -m pip install -r agent/requirements.txt
   ```

2. Have the Warsaw data and Rust MCP binary ready. Start the local Ollama server and make sure `qwen2.5:7b` is downloaded before taking the laptop offline. Use a tool-capable Ollama model when overriding the default.
3. In Air, use **Edit acp.json** to open `~/.jetbrains/acp.json`. Merge the `Nawigator Kryzysowy` entry from [acp.example.json](acp.example.json) into `agent_servers` and replace the example paths with absolute paths on your machine. Restart the IDE and select **Nawigator Kryzysowy**. See the [JetBrains custom ACP agent guide](https://www.jetbrains.com/help/air/air-in-ides-manage-agents.html#add-custom-acp-agent).
4. With Warsaw data loaded, try `Jak pieszo dojść z ronda ONZ do najbliższej apteki?`. Check that the answer cites actual tool IDs. Then submit a test blockade report and reject the permission request. Verify the blockade state in the dashboard or engine.

| Setting | Default or use |
| --- | --- |
| `OLLAMA_HOST` | `http://127.0.0.1:11434` |
| `OLLAMA_MODEL` | `qwen2.5:7b` |
| `CRISIS_ENGINE_PATH` | `engine/target/release/crisis-engine` relative to the repository root. Set the actual path if the Rust binary has a different name. |
| `CRISIS_ENGINE_ARGS` | Optional JSON-encoded array of strings for the engine command. Defaults to `[]`. |
| `CRISIS_DB_PATH`, `CRISIS_GRAPH_PATH` | Optional overrides passed through to the engine. Its working directory is the repository root. |
| `WHISPER_MODEL`, `WHISPER_CACHE_DIR`, `WHISPER_LANGUAGE` | Offline `faster-whisper` speech-to-text settings (defaults: `small`, `data/whisper`, `pl`; strict `local_files_only=True`). |

The engine must expose MCP over stdio. The agent accepts only the project tools `geocode`, `locate_by_clues`, `analyze_photo`, `check_conflicts`, `route`, `find_nearest`, `enrich_route_with_landmarks`, `list_blockades`, `verify_blackbox`, `add_blockade`, `clear_blockade` and `resolve_conflict`. MCP results should be compact and carry the exact IDs needed for citations. For photo localization, send one inline ACP image (PNG, JPEG or WebP, up to 10 MiB). The agent provides the attached image's temporary local path as `image_path`. For hands-free voice input, send one inline ACP audio clip (WAV, MP3, OGG, WebM, M4A or FLAC, up to 15 MiB) — the agent transcribes it locally with `faster-whisper` before calling Ollama, or use `python3 scripts/voice_navigator.py` for live Push-to-Talk microphone capture.

The agent requires one-time ACP permission for every add, clear or conflict resolution. A rejection or cancelled permission leaves the call unexecuted. Once an approved request has reached the engine, consult the engine's state or audit log if its result is lost before retrying.

## Verify the ACP integration

```sh
agent/.venv/bin/python -m unittest discover -s agent/tests -v
```

The smoke tests start the real Python ACP entry point over stdio, an isolated MCP fixture over stdio and an Ollama API fixture on the loopback interface. They require no model download or Warsaw data. The manual Air walkthrough above exercises the real model and engine.
