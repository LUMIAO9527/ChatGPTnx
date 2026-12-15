"""Moving non-sensitive WGC fixture. Ends when its parent closes stdin."""
import ctypes
import random
import sys
import threading
import tkinter as tk

ctypes.windll.user32.SetProcessDpiAwarenessContext(ctypes.c_void_p(-4))
root = tk.Tk()
root.title('NX synthetic capture')
root.geometry('792x528+120+140')
canvas = tk.Canvas(root,bg='#123456',highlightthickness=0)
canvas.pack(fill='both',expand=True)
rng = random.Random(91)
tiles = []
for i in range(480):
    x,y = rng.randrange(792),rng.randrange(528)
    color = rng.choice(['#3dbab6','#182941','#246680','#193956','#673a77'])
    tiles.append((canvas.create_rectangle(x,y,x+12,y+10,fill=color,outline=''),x,y,rng.randrange(1,6)))
canvas.create_rectangle(90,90,700,420,fill='#082240')
label = canvas.create_text(390,250,text='NX',font=('Consolas',52),fill='#83fced')
done = threading.Event()


def animate(i=0):
    if done.is_set():
        root.destroy()
        return
    canvas.itemconfigure(label,text=f'NX  {i:04}')
    for tile,x,y,v in tiles:
        u = (x+i*v)%792
        canvas.coords(tile,u,y,u+12,y+10)
    root.after(33,animate,i+1)


def watch():
    sys.stdin.buffer.read(1)
    done.set()


threading.Thread(target=watch,daemon=True).start()
animate()
root.update()
print(ctypes.windll.user32.GetAncestor(root.winfo_id(),2),flush=True)
root.mainloop()
