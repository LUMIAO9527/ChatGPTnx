"""Stage the optional x64 WGC library, without touching global SDK settings."""
from pathlib import Path
import os
import subprocess
import shutil

ROOT = Path(__file__).resolve().parents[1]


def build_capture(resources):
    resources.mkdir(parents=True, exist_ok=True)
    target = resources / 'nx_capture.dll'
    override = os.getenv('NX_CAPTURE_DLL')
    if override:
        if Path(override).resolve() != target:
            shutil.copyfile(override, target)
        return
    probe = Path(os.environ['ProgramFiles(x86)']) / 'Microsoft Visual Studio/Installer/vswhere.exe'
    vs = subprocess.check_output([probe, '-latest', '-products', '*', '-requires',
        'Microsoft.VisualStudio.Component.VC.Tools.x86.x64', '-property', 'installationPath'],
        text=True).strip() if probe.exists() else ''
    if not vs:
        target.unlink(missing_ok=True)
        print('No MSVC. Remote console only.')
        return
    vc = Path(vs) / 'VC/Auxiliary/Build/vcvarsall.bat'
    source = ROOT / 'src/native/nx_capture.cpp'
    obj = resources.parent / 'capture'
    obj.mkdir(exist_ok=True)
    command = (f'call "{vc}" x64 10.0.26100.0 && cl /nologo /std:c++20 /EHsc /MT /O2 /LD '
               f'/utf-8 "{source}" /link /OUT:"{target}" user32.lib d3d11.lib dxgi.lib windowsapp.lib')
    subprocess.run(command, cwd=obj, shell=True, check=True)


if __name__ == '__main__':
    build_capture(Path(os.getenv('NX_BUILD_ROOT', ROOT / '_wip/build')).resolve() / 'resources')
