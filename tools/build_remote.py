"""Stage the verified Windows Remote runtime shipped with ChatGPTnx."""
from __future__ import annotations

import hashlib
import os
from pathlib import Path
import shutil
import subprocess
from urllib.request import urlopen
from zipfile import ZipFile

from build import BUILD_ROOT, RESOURCES

REMOTE_VERSION = '2.5.0'
REMOTE_ARTIFACT_RELEASE = '2.0.0'
ASSET = f'ChatGPTnx-Remote-{REMOTE_ARTIFACT_RELEASE}-runtime.zip'
SHA256 = 'e9506269dae1a547d6226c4b1e43c5d099e54b4547e75f395b25beed5c18700f'
DOWNLOAD = f'https://github.com/LUMIAO9527/ChatGPTnx/releases/download/v{REMOTE_ARTIFACT_RELEASE}/{ASSET}'
EXE = 'ChatGPTRemote.Native.exe'


def stage():
    override = os.environ.get('NX_REMOTE_ARCHIVE')
    archive = Path(override) if override else BUILD_ROOT / ASSET
    if not override and not archive.is_file():
        BUILD_ROOT.mkdir(parents=True, exist_ok=True)
        pending = archive.with_suffix('.download')
        try:
            with urlopen(DOWNLOAD, timeout=45) as response, pending.open('wb') as output:
                shutil.copyfileobj(response, output)
            pending.replace(archive)
        finally:
            pending.unlink(missing_ok=True)
    with archive.open('rb') as stream:
        if hashlib.file_digest(stream, 'sha256').hexdigest() != SHA256:
            raise RuntimeError('Remote package SHA-256 mismatch')
    stage_root = RESOURCES / 'remote'
    recorded = BUILD_ROOT / 'remote-stage-sha256'
    if not (recorded.is_file() and recorded.read_text(encoding='ascii') == SHA256 and (stage_root / EXE).is_file()):
        if stage_root.resolve() != stage_root:
            raise RuntimeError('Remote staging path is redirected')
        if stage_root.is_dir():
            shutil.rmtree(stage_root)
        stage_root.mkdir(parents=True)
        with ZipFile(archive) as bundle:
            members = [file for file in bundle.namelist() if file.startswith('_internal/') or
                       file in {EXE, 'LICENSE', 'THIRD_PARTY_NOTICES.md'}]
            if any(name not in members for name in (EXE, 'LICENSE', 'THIRD_PARTY_NOTICES.md')):
                raise RuntimeError('Remote package is missing required files')
            bundle.extractall(stage_root, members)
        recorded.write_text(SHA256, encoding='ascii')
    reported = subprocess.check_output([str(stage_root / EXE), '--version'], timeout=20, text=True)
    if reported.strip() != REMOTE_VERSION:
        raise RuntimeError('Remote package version mismatch')
    print('Verified ChatGPT Remote ' + REMOTE_VERSION)


if __name__ == '__main__':
    stage()
