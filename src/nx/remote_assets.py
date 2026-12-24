import hashlib

FILES = ('index.html','tokens.css','mobile.css','app.js','relay.js','control.js','window.js','media.js','rtc.js','viewport.js','surface.js','keyboard.js','icons.js','shortcuts.js','files.js','notifications.js')

# Reviewed source pin shared with tools/nx-relay/server.mjs. The delivery
# version and SRI are derived later and cannot detect truncated source files.
SOURCE_SHA256 = 'd3c6afa06209d897511cc5bfdb491fdd6c4c34422d516fadcfa0f78bd5c433db'


def source_digest(files):
    digest = hashlib.sha256()
    for name in sorted(FILES):
        digest.update(name.encode()+b'\0'+files[name].replace(b'\r\n',b'\n')+b'\0')
    return digest.hexdigest()


if __name__ == '__main__':
    from pathlib import Path
    ui = Path(__file__).resolve().parents[1]/'ui'
    print(source_digest({n:(ui/('' if n=='tokens.css' else 'remote-mobile')/n).read_bytes() for n in FILES}))
