"""Offline local speech-to-text using faster-whisper (no network calls at runtime)."""

import logging
import os
import threading
from pathlib import Path

LOG = logging.getLogger(__name__)
REPO_ROOT = Path(__file__).resolve().parent.parent

_MODEL_LOCK = threading.Lock()
_CACHED_MODEL = None
_CACHED_KEY: tuple[str, str, str, str] | None = None


class VoiceUnavailable(RuntimeError):
    """Raised when local offline Whisper transcription cannot run."""


def _resolve_cache_directory() -> Path:
    configured_dir = os.environ.get("WHISPER_CACHE_DIR")
    if configured_dir:
        return Path(configured_dir)
    return REPO_ROOT / "data" / "whisper"


def _load_whisper_model():
    global _CACHED_MODEL, _CACHED_KEY

    model_name = os.environ.get("WHISPER_MODEL", "small")
    device = os.environ.get("WHISPER_DEVICE", "cpu")
    compute_type = os.environ.get("WHISPER_COMPUTE_TYPE", "int8")
    cache_directory = _resolve_cache_directory()
    cache_key = (model_name, device, compute_type, str(cache_directory))

    with _MODEL_LOCK:
        if _CACHED_MODEL is not None and _CACHED_KEY == cache_key:
            return _CACHED_MODEL
        try:
            from faster_whisper import WhisperModel
        except ImportError as error:
            raise VoiceUnavailable("faster-whisper is not installed in agent/.venv") from error

        # Strict offline-first: never touch HuggingFace Hub at runtime.
        try:
            model = WhisperModel(
                model_name,
                device=device,
                compute_type=compute_type,
                download_root=str(cache_directory),
                local_files_only=True,
            )
        except Exception as error:
            raise VoiceUnavailable(
                f"Offline Whisper model '{model_name}' not found in {cache_directory}: {error}"
            ) from error

        _CACHED_MODEL = model
        _CACHED_KEY = cache_key
        LOG.info("Loaded offline Whisper model '%s' from %s", model_name, cache_directory)
        return model


def transcribe_audio_file(audio_path: Path) -> str:
    """Transcribe a local audio file offline and return plain text."""
    language = os.environ.get("WHISPER_LANGUAGE", "pl").strip() or None
    model = _load_whisper_model()
    try:
        segments, _info = model.transcribe(
            str(audio_path),
            language=language,
            beam_size=1,
            vad_filter=True,
        )
        transcript = " ".join(segment.text.strip() for segment in segments if segment.text.strip())
    except Exception as error:
        raise VoiceUnavailable(f"Audio transcription failed: {error}") from error
    return transcript.strip()
