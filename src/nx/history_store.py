"""Read-only access to versioned desktop history databases."""
from contextlib import contextmanager
from pathlib import Path
import sqlite3
from urllib.parse import quote

def normalized_path(path):
    """Resolve aliases before comparing ordinary and extended DOS/UNC paths."""
    name = str(Path(path).resolve())
    if name.casefold().startswith('\\\\?\\unc\\'):
        name = '\\\\' + name[8:]
    return Path(name.removeprefix('\\\\?\\'))


def latest_database(home, pattern, *, strict=False):
    candidates = []
    home = Path(home)
    if strict:
        try:
            entries = list(home.iterdir())
        except FileNotFoundError:
            entries = []
        paths = (path for path in entries if path.match(pattern))
    else:
        paths = home.glob(pattern)
    for path in paths:
        try:
            candidates.append((path.stat().st_mtime_ns, path.name, path))
        except FileNotFoundError:
            continue  # A desktop schema migration may remove files mid-scan.
        except OSError:
            if strict:
                raise
    return max(candidates)[2] if candidates else None

@contextmanager
def read_only(path):
    db = sqlite3.connect('file:' + quote(Path(path).resolve().as_posix(), safe='/:') + '?mode=ro',
                         uri=True, timeout=.25)
    try:
        yield db
    finally:
        db.close()
