"""WGC smoke on two synthetic windows only."""
import ctypes
import sys
import subprocess
import time
from pathlib import Path
import threading

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / 'src'))
from nx.remote_capture import capture
from nx.remote_windows import geometry, unlocked, physical_pixels, u
from nx.remote_input import absolute
import win32gui


@physical_pixels
def nine_points(hwnd, bounds, image):
    assert u.AreDpiAwarenessContextsEqual(ctypes.c_void_p(u.GetThreadDpiAwarenessContext()), ctypes.c_void_p(-4))
    (x,y,w,h), (left,top,_,_), _ = bounds
    desktop = a,b,width,height = [u.GetSystemMetrics(i) for i in range(76,80)]
    for dx in (8,w//2,w-9):
        for dy in (8,h//2,h-9):
            point = x+dx,y+dy
            # Windows rounds fractional client coordinates for the DPI-unaware Tk window.
            cx,cy = win32gui.ScreenToClient(hwnd,point)
            assert max(abs(cx-dx),abs(cy-dy)) <= 1
            ax,ay = absolute(*point,desktop)
            assert (a+ax*width//65536,b+ay*height//65536) == point
            red,green,blue = image.getpixel((left+dx,top+dy))
            assert green>150 and red<100 and blue<150
    print('9/9 physical points')


def probe(hwnd, result, resize):
    original = u.GetThreadDpiAwarenessContext()
    start = time.perf_counter()
    first_size = None
    with capture(ROOT / '_wip/build/resources', hwnd) as latest:
        while time.perf_counter() - start < 3:
            frame = latest()
            if frame:
                image, ticks = frame
                if image.size == first_size:
                    time.sleep(.005)
                    continue
                elapsed = time.perf_counter()-start
                count = sum(n for n, (r,g,b) in image.getcolors(1<<20) if g>150 and r<100 and b<150)
                unlocked()
                bounds = geometry(hwnd,image.size)
                assert u.GetThreadDpiAwarenessContext() == original
                nine_points(hwnd,bounds,image)
                assert u.GetThreadDpiAwarenessContext() == original
                print('Client', bounds[1], 'DPI', bounds[2])
                print(image.size, round(elapsed*1000), 'ms', count, 'green pixels')
                result.append(count > 30000)
                if not resize or first_size:
                    break
                first_size = image.size
                resize.set()
                start = time.perf_counter()
            time.sleep(.005)
    result.append(u.GetThreadDpiAwarenessContext() == original)


def compare_printwindow(hwnd, parent):
    """Synchronous API, child process only, accept only the fixture parent's window."""
    import win32gui
    import win32process
    import win32ui
    from PIL import Image
    assert win32process.GetWindowThreadProcessId(hwnd)[1] == parent
    assert win32gui.GetWindowText(hwnd) == 'NX WGC fixture'
    l,t,r,b = win32gui.GetWindowRect(hwnd)
    dc = win32gui.GetWindowDC(hwnd)
    src = win32ui.CreateDCFromHandle(dc)
    dst = src.CreateCompatibleDC()
    bmp = win32ui.CreateBitmap()
    try:
        bmp.CreateCompatibleBitmap(src,r-l,b-t)
        dst.SelectObject(bmp)
        ok = ctypes.windll.user32.PrintWindow(hwnd,dst.GetSafeHdc(),2)
        image = Image.frombytes('RGB',(r-l,b-t),bmp.GetBitmapBits(True),'raw','BGRX')
        count = sum(n for n,(red,g,blue) in image.getcolors(1<<20) if g>150 and red<100 and blue<150)
        print('PrintWindow',ok,image.size,count,'green pixels')
    finally:
        dst.DeleteDC()
        src.DeleteDC()
        win32gui.ReleaseDC(hwnd,dc)
        win32gui.DeleteObject(bmp.GetHandle())


if __name__ == '__main__':
    if len(sys.argv)==3:
        compare_printwindow(int(sys.argv[1]),int(sys.argv[2]))
        sys.exit()
    import os
    import tkinter as tk
    root = tk.Tk()
    root.geometry('400x260+120+120')
    root.configure(bg='#00bb44')
    root.title('NX WGC fixture')
    root.update()
    hwnd = ctypes.windll.user32.GetAncestor(root.winfo_id(), 2)
    results = []
    for covered in (False, True):
        if covered:
            blocker = tk.Toplevel(root, bg='red')
            blocker.geometry('640x480+60+60')
            blocker.attributes('-topmost',True)
            root.update()
        resize = None if covered else threading.Event()
        thread = threading.Thread(target=probe,args=(hwnd,results,resize))
        thread.start()
        while thread.is_alive():
            if resize and resize.is_set():
                root.geometry('480x300+120+120')
                resize.clear()
            root.update()
            time.sleep(.01)
    child = subprocess.Popen([sys.executable,'-B',__file__,str(hwnd),str(os.getpid())])
    deadline = time.monotonic()+4
    while child.poll() is None and time.monotonic()<deadline:
        root.update()
        time.sleep(.01)
    if child.poll() is None:
        child.kill()
        child.wait()
        print('PrintWindow timed out')
    root.destroy()
    assert results == [True] * 5
