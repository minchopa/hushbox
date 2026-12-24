#!/usr/bin/env python3
"""Acts on the windows of the X display in $DISPLAY.
x11.py close TITLE   ask that window to close, as its X button does
x11.py shot FILE.png take a picture of the whole display once something is drawn"""
import ctypes as c
import sys
import time

action, arg = sys.argv[1:]
if action == "shot":
    import gi
    gi.require_version("Gdk", "3.0")
    from gi.repository import Gdk
    root = Gdk.get_default_root_window()
    # A busy computer draws late. An empty screen or window has at most two
    # colours: the black background and the blank page.
    for _ in range(20):
        picture = Gdk.pixbuf_get_from_window(root, 0, 0, root.get_width(), root.get_height())
        data, step = picture.get_pixels(), picture.get_n_channels()
        drawn = len({data[i:i + 3] for i in range(0, len(data) - 2, step)}) > 2
        if drawn:
            break
        time.sleep(0.5)
    saved = picture.savev(arg, "png", [], [])
    sys.exit(0 if saved and drawn else "nothing is drawn")

x = c.CDLL("libX11.so.6")
W, P = c.c_ulong, c.c_void_p
x.XOpenDisplay.restype = P
x.XDefaultRootWindow.argtypes, x.XDefaultRootWindow.restype = [P], W
x.XInternAtom.argtypes, x.XInternAtom.restype = [P, c.c_char_p, c.c_int], W
x.XQueryTree.argtypes = [P, W, P, P, P, P]
x.XGetWindowProperty.argtypes = [P, W, W, c.c_long, c.c_long, c.c_int, W, P, P, P, P, P]
x.XSendEvent.argtypes = [P, W, c.c_int, c.c_long, P]
x.XSync.argtypes = [P, c.c_int]


class ClientMessage(c.Structure):
    _fields_ = [("type", c.c_int), ("serial", W), ("send_event", c.c_int), ("display", P),
                ("window", W), ("message_type", W), ("format", c.c_int), ("data", c.c_long * 5),
                ("pad", c.c_long * 24)]


display = x.XOpenDisplay(None) or sys.exit("no display")
atom = lambda name: x.XInternAtom(display, name, 0)


def title(window):
    kind, bits, size, rest, text = W(), c.c_int(), W(), W(), c.c_char_p()
    x.XGetWindowProperty(display, window, atom(b"_NET_WM_NAME"), 0, 256, 0, 0, c.byref(kind),
                         c.byref(bits), c.byref(size), c.byref(rest), c.byref(text))
    return (text.value or b"").decode()


root, parent, children, count = W(), W(), c.POINTER(W)(), c.c_uint()
x.XQueryTree(display, x.XDefaultRootWindow(display), c.byref(root), c.byref(parent),
             c.byref(children), c.byref(count))
found = 0
for window in children[:count.value]:
    if title(window) == arg:
        event = ClientMessage(type=33, window=window, message_type=atom(b"WM_PROTOCOLS"), format=32)
        event.data[0] = atom(b"WM_DELETE_WINDOW")
        x.XSendEvent(display, window, 0, 0, c.byref(event))
        found += 1
x.XSync(display, 0)
sys.exit(0 if found else f"no window named {arg}")
