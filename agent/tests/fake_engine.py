import base64
import json
import sys
from pathlib import Path

from mcp.server.fastmcp import FastMCP


engine = FastMCP("Warsaw test engine")


@engine.tool()
def route(from_node: int, to_node: int, mode: str) -> dict:
    """Return a short deterministic route for the smoke test."""
    assert (from_node, to_node, mode) == (10, 20, "foot")
    return {
        "instructions_md": "Idź 310 m do przystanku [OSM POI #4821].",
        "avoided_blockade_ids": [12],
        "report_ids": [41],
    }


@engine.tool()
def check_conflicts(street: str) -> dict:
    """Check whether the requested street has conflicting reports."""
    return {"street": street, "conflicts": [], "is_major_road": True}


@engine.tool()
def add_blockade(street: str, hazard_type: str) -> dict:
    """Record a blockade on a major street."""
    assert (street, hazard_type) == ("Marszałkowska", "fire")
    Path(sys.argv[1]).write_text(street, encoding="utf-8")
    return {"blockade_id": 12, "report_id": 41, "status": "confirmed"}


@engine.tool()
def analyze_photo(image_path: str) -> dict:
    """Capture which image bytes were actually sent to the engine."""
    path = Path(image_path)
    record = {"path": str(path), "data": base64.b64encode(path.read_bytes()).decode()}
    Path(sys.argv[2]).write_text(json.dumps(record), encoding="utf-8")
    return {"text_clues": ["ul. Świętokrzyska"]}


if __name__ == "__main__":
    engine.run(transport="stdio")
