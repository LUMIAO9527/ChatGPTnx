"""Assemble an offline copy of the Remote mobile page plus the ChatGPTnx layer.

The pairing proxy injects one stylesheet and one deferred script into the page
the Remote runtime serves. This tool produces the same document on disk, so
browser regressions and review screenshots can run without the runtime, without
a phone and without any network.
"""
from __future__ import annotations

import argparse
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
LINK = '<link rel="stylesheet" href="nx-enhance.css">'
SCRIPT = '<script src="nx-enhance.js" defer></script>'


def stage(output: Path, resources: Path) -> dict:
    web = resources / 'remote' / '_internal' / 'web'
    required = {'native.html': web / 'native.html', 'native.js': web / 'native.js',
                'mobile.css': web / 'mobile.css', 'nx-enhance.css': resources / 'remote-mobile.css',
                'nx-enhance.js': resources / 'remote-mobile.js'}
    missing = [name for name, path in required.items() if not path.is_file()]
    if missing:
        raise RuntimeError('stage the build resources first; missing: ' + ', '.join(sorted(missing)))
    output.mkdir(parents=True, exist_ok=True)
    for name, path in required.items():
        (output / name).write_bytes(path.read_bytes())
    page = (web / 'native.html').read_text(encoding='utf-8')
    # The broker serves these from the origin root; on disk they sit beside the page.
    for name in ('mobile.css', 'native.js'):
        page = page.replace(f'href="/{name}', f'href="{name}').replace(f'src="/{name}', f'src="{name}')
    if LINK not in page:
        page = page.replace('</head>', LINK + '</head>', 1)
        page = page.replace('</body>', SCRIPT + '</body>', 1)
    (output / 'native.html').write_text(page, encoding='utf-8')
    return {'directory': str(output), 'page': str(output / 'native.html')}


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('--output', type=Path, default=ROOT / '_wip' / 'mobile-harness')
    parser.add_argument('--resources', type=Path,
                        default=Path(ROOT / '_wip/build/resources'))
    arguments = parser.parse_args()
    print(stage(arguments.output.resolve(), arguments.resources.resolve())['page'])