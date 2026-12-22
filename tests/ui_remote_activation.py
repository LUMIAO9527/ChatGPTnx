"""Opt-in Chrome touch test using only two disposable Windows targets.

NX_ACTIVATION_EXE points to the compiled nx-win browser_activation test.
The loopback fixture supplies video and transport. Rust performs actual
foreground activation. No clicks or keystrokes are injected into Windows.
"""
from contextlib import ExitStack
import os
from pathlib import Path
import subprocess
import sys
import time
import win32gui

from ui_remote_mobile_checks import browser_session, fixture


def windows():
    import tkinter as tk
    a = tk.Tk()
    b = tk.Toplevel(a)
    for index, (win, name) in enumerate(((a, 'fixture'), (b, 'orca'))):
        win.title('NX activation test ' + name)
        win.geometry(f'320x220+{40+index*350}+100')
        tk.Label(win, text=name).pack()
    # Make the fixture process the last input source, like a locally active app.
    import win32api
    a.after(120, lambda: win32api.mouse_event(1, 0, 0))
    a.after(60000, a.destroy)
    a.mainloop()


def run():
    with ExitStack() as stack:
        def spawn(args, **kw):
            child = stack.enter_context(subprocess.Popen(args, **kw))
            stack.callback(child.terminate)
            return child

        browser = stack.enter_context(browser_session(Path(os.environ['NX_BROWSER'])))
        host = stack.enter_context(fixture(True))
        page = browser.new_page(viewport=dict(width=400, height=702),
                                device_scale_factor=3.2, is_mobile=True, has_touch=True)
        page.set_default_timeout(5000)
        page.goto(host.url)
        page.wait_for_selector('#choices [data-target=fixture]')
        app = spawn([sys.executable, '-B', __file__, 'windows'])
        for _ in range(80):
            handles = {n: win32gui.FindWindow(None, 'NX activation test '+n)
                       for n in ('fixture', 'orca')}
            if all(handles.values()):
                break
            time.sleep(.05)
        assert all(handles.values())
        time.sleep(.3)
        helper = spawn([os.environ['NX_ACTIVATION_EXE'], '--ignored', '--nocapture'],
                       env=dict(os.environ, NX_TEST_WINDOW_PID=str(app.pid)),
                       text=True, stdin=subprocess.PIPE, stdout=subprocess.PIPE)

        def activate(m):
            target = m['windowId']
            assert target in handles and app.poll() is None
            mode = 'automatic' if m.get('automatic') else 'explicit'
            print(mode, target, file=helper.stdin, flush=True)
            for line in helper.stdout:
                if line.startswith('activation '):
                    return line.strip() == 'activation true'
            raise RuntimeError('activation helper exited')

        # The first browser request is deliberately refused. It must
        # remain view-only until a new explicit tap arrives.
        deny_once = [True]
        def guarded(m):
            if deny_once:
                deny_once.pop()
                return False
            return activate(m)
        host.activate_test_window = guarded
        first = 'orca' if win32gui.GetForegroundWindow() == handles['fixture'] else 'fixture'
        second = 'fixture' if first == 'orca' else 'orca'
        assert not activate(dict(windowId=first, automatic=True))
        for index, name in enumerate([first, second]*5):
            if index:
                page.tap('#pick')
            start = time.monotonic()
            page.tap(('.fs-card' if index else '#choices ') + f'[data-target={name}]')
            page.wait_for_selector('#keyboard:enabled,#retryFocus:visible')
            if index == 0:
                assert page.is_disabled('#keyboard') and page.is_visible('#plane canvas')
                assert win32gui.GetForegroundWindow() != handles[name]
                page.tap('#retryFocus')
                page.wait_for_selector('#keyboard:enabled')
            actual = win32gui.GetForegroundWindow() == handles[name]
            print(index, name, round((time.monotonic()-start)*1000), 'ms',
                  'foreground', actual, 'notice', page.inner_text('#notice'), flush=True)
            assert actual and page.is_enabled('#keyboard') and page.is_visible('#plane canvas')
            assert '未激活' not in page.inner_text('#notice')
        # Transfer foreground to the other test window, then break video.
        assert activate(dict(windowId=first))
        with host.lock:
            frame_channel = next(iter(host.auth.sessions.values()))['channels']['/v2/frames']
        frame_channel.close()
        page.wait_for_selector('#retryFocus:visible')
        assert win32gui.GetForegroundWindow() == handles[first]
        assert page.is_disabled('#keyboard')
        claims = [m for m in host.messages if m['type']=='acquire']
        assert claims[-1].get('automatic') and claims[-1]['windowId']==second
        page.tap('#retryFocus')
        page.wait_for_selector('#keyboard:enabled')
        assert win32gui.GetForegroundWindow() == handles[second]
        assert '未激活' not in page.inner_text('#notice')
        print('reconnected view-only, explicit reacquisition passed')
        page.close()


if __name__ == '__main__':
    windows() if sys.argv[1:] == ['windows'] else run()
