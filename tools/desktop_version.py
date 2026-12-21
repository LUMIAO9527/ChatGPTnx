"""Version of the native desktop release and offline explorer."""
from pathlib import Path
import tomllib

_MANIFEST = Path(__file__).resolve().parents[1] / "rust/crates/nx-desktop/Cargo.toml"
DESKTOP_VERSION = tomllib.loads(_MANIFEST.read_text(encoding="utf-8"))["package"]["version"]
