"""Sync reviewed phone asset pins and verify byte-identical delivery copies.

Pure standard-library helper; it never starts a browser, relay server or GUI.
Default mode rewrites the reviewed pins for the Python loader and both relay
implementations when the source digest changes. --check verifies them
without writing. --public copies the 11 reviewed source files byte-for-byte to
a relay public directory and verifies the delivery copy matches the source.
"""
from pathlib import Path
import argparse
import os
import re
import stat
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / 'src'))
from nx.remote_assets import FILES, source_digest

UI = ROOT / 'src/ui'
REMOTE = UI / 'remote-mobile'
ASSETS = ROOT / 'src/nx/remote_assets.py'
RELAY = ROOT / 'tools/nx-relay/server.mjs'
RUST_RELAY = ROOT / 'rust/crates/nx-relay/src/assets.rs'
HEX = rb'[0-9a-f]{64}'
PINS = (
    (ASSETS, rb"SOURCE_SHA256\s*=\s*'", rb"'"),
    (RELAY, rb"source\.digest\('hex'\)\s*===\s*'", rb"'"),
    (RUST_RELAY, rb'pub const SOURCE_SHA256: &str\s*=\s*"', rb'"'),
)


def source_files():
    return {name: (UI if name == 'tokens.css' else REMOTE).joinpath(name).read_bytes()
            for name in FILES}


def source_paths():
    return {name: (UI if name == 'tokens.css' else REMOTE).joinpath(name) for name in FILES}


def stage_pin(path, data, mode, temporary):
    fd, name = tempfile.mkstemp(dir=path.parent, prefix=f'.{path.name}.', suffix='.tmp')
    staged = Path(name)
    temporary.add(staged)
    os.close(fd)
    staged.write_bytes(data)
    if os.name != 'nt':
        staged.chmod(mode)
    return staged


def write_pins(digest):
    changes = []
    for path, prefix, suffix in PINS:
        data = path.read_bytes()
        pattern = rb'(' + prefix + rb')' + HEX + rb'(' + suffix + rb')'
        updated, count = re.subn(pattern, lambda match: match.group(1) + digest + match.group(2), data)
        if count != 1:
            raise RuntimeError(f'expected exactly one reviewed pin in {path}')
        if updated != data:
            changes.append((path, data, updated))

    temporary = set()
    replaced = []
    try:
        staged = []
        for path, original, updated in changes:
            mode = stat.S_IMODE(path.stat().st_mode)
            replacement = stage_pin(path, updated, mode, temporary)
            backup = stage_pin(path, original, mode, temporary)
            staged.append((path, replacement, backup))
        for path, replacement, backup in staged:
            os.replace(replacement, path)
            replaced.append((path, backup))
    except OSError as error:
        recovery = []
        for path, backup in reversed(replaced):
            try:
                os.replace(backup, path)
            except OSError:
                temporary.discard(backup)
                recovery.append(f'{path} from {backup}')
        if recovery:
            raise RuntimeError('could not restore ' + ', '.join(recovery)) from error
        raise
    finally:
        for path in temporary:
            path.unlink(missing_ok=True)
    return [path.relative_to(ROOT).as_posix() for path, _, _ in changes]


def verify_pins(digest):
    for path, prefix, suffix in PINS:
        pattern = prefix + rb'(' + HEX + rb')' + suffix
        matches = re.findall(pattern, path.read_bytes())
        if matches != [digest]:
            raise RuntimeError(f'reviewed pin is stale in {path.relative_to(ROOT)}')


def sync_public(folder):
    folder.mkdir(parents=True, exist_ok=True)
    expected = {}
    for name, path in source_paths().items():
        data = path.read_bytes()
        target = folder / name
        if not target.is_file() or target.read_bytes() != data:
            target.write_bytes(data)
        if target.read_bytes() != data:
            raise RuntimeError(f'delivery copy differs from source: {name}')
        expected[name] = target.read_bytes()
    digest = source_digest(expected)
    return digest


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--check', action='store_true', help='verify pins and delivery copy without writing')
    parser.add_argument('--public', type=Path, help='relay public directory to sync or verify')
    args = parser.parse_args()
    files = source_files()
    digest = source_digest(files).encode('ascii')
    print('mobile source digest:', digest.decode('ascii'))
    if args.check:
        verify_pins(digest)
    else:
        changed = write_pins(digest)
        print('updated pins:', ', '.join(changed) if changed else 'none (already in sync)')
        verify_pins(digest)
    if args.public:
        public = args.public.resolve()
        if args.check:
            for name, path in source_paths().items():
                target = public / name
                if not target.is_file() or target.read_bytes() != path.read_bytes():
                    raise RuntimeError(f'delivery copy differs from source: {name}')
            print('delivery copy matches source:', public)
        else:
            delivery = sync_public(public)
            if delivery != digest.decode('ascii'):
                raise RuntimeError('delivery digest disagrees with source digest')
            print('synced delivery copy:', public)
    return 0


if __name__ == '__main__':
    try:
        raise SystemExit(main())
    except RuntimeError as error:
        print('error:', error, file=sys.stderr)
        raise SystemExit(1)
