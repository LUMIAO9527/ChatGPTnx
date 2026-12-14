"""Build the optional private WebRTC transport, keeping Go caches under _wip."""
from pathlib import Path
import os
import shutil
import subprocess


def build_webrtc(resources):
    target = resources/'nx-webrtc.exe'
    target.unlink(missing_ok=True)
    go = shutil.which('go.exe') or r'D:\Tools\Go\bin\go.exe'
    if not Path(go).is_file():
        print('Go not found. Building with JPEG transport only.')
        return
    root = resources.parent
    env = dict(os.environ, CGO_ENABLED='0', GOTOOLCHAIN='local', GOENV='off',
               GOPATH=os.getenv('GOPATH',str(root/'go')),
               GOCACHE=os.getenv('GOCACHE',str(root/'go-cache')))
    subprocess.run([go,'build','-mod=readonly','-buildvcs=false','-trimpath','-ldflags=-s -w',
                    '-o',str(target.resolve()),'.'],cwd=Path(__file__).parent/'nx-webrtc',
                   env=env,check=True)
