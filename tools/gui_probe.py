"""GUI 探测工具：截图 / 点击 / 键盘输入，用于人工验证 FinalShell-RS 界面。

用法:
  python gui_probe.py shot <out.png>              截图当前 FinalShell-RS 窗口
  python gui_probe.py dblclick <cx> <cy>          在客户区坐标双击
  python gui_probe.py ctrlclick <cx> <cy>         Ctrl+单击（侧边栏连接快捷方式）
  python gui_probe.py click <cx> <cy>             单击
  python gui_probe.py type <text>                 输入 ASCII 文本
  python gui_probe.py key <VK名>                  按键 (ENTER/TAB/ESCAPE/UP/DOWN...)
  python gui_probe.py rect                        打印窗口位置与客户区尺寸
"""
import ctypes
import struct
import sys
import time
import zlib
from ctypes import wintypes

user32 = ctypes.windll.user32
gdi32 = ctypes.windll.gdi32
kernel32 = ctypes.windll.kernel32
TITLE = "FinalShell-RS"


def find_window():
    EnumProc = ctypes.WINFUNCTYPE(ctypes.c_bool, wintypes.HWND, wintypes.LPARAM)
    found = []

    def cb(hwnd, _):
        if user32.IsWindowVisible(hwnd):
            n = user32.GetWindowTextLengthW(hwnd)
            if n > 0:
                buf = ctypes.create_unicode_buffer(n + 1)
                user32.GetWindowTextW(hwnd, buf, n + 1)
                if TITLE in buf.value:
                    found.append(hwnd)
        return True

    user32.EnumWindows(EnumProc(cb), 0)
    return found[0] if found else None


def client_size(hwnd):
    r = wintypes.RECT()
    user32.GetClientRect(hwnd, ctypes.byref(r))
    return r.right - r.left, r.bottom - r.top


def to_screen(hwnd, cx, cy):
    p = wintypes.POINT(cx, cy)
    user32.ClientToScreen(hwnd, ctypes.byref(p))
    return p.x, p.y


def bmp_to_png(data, out):
    w, h = struct.unpack("<ii", data[18:26])
    h = abs(h)
    px = data[54:]
    raw = b""
    for y in range(h):
        row = px[y * w * 4:(y + 1) * w * 4]
        # BGRA -> RGB
        rgb = bytearray()
        for i in range(0, len(row), 4):
            rgb += bytes((row[i + 2], row[i + 1], row[i]))
        raw += b"\x00" + bytes(rgb)

    def chunk(t, d):
        return struct.pack(">I", len(d)) + t + d + struct.pack(">I", zlib.crc32(t + d) & 0xFFFFFFFF)

    png = b"\x89PNG\r\n\x1a\n"
    png += chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0))
    png += chunk(b"IDAT", zlib.compress(raw, 6))
    png += chunk(b"IEND", b"")
    open(out, "wb").write(png)
    return w, h


def shot(out):
    hwnd = find_window()
    if not hwnd:
        print("未找到窗口")
        return False
    user32.SetForegroundWindow(hwnd)
    time.sleep(0.35)
    w, h = client_size(hwnd)
    hdcW = user32.GetDC(hwnd)  # 客户区 DC
    hdcM = gdi32.CreateCompatibleDC(hdcW)
    hbmp = gdi32.CreateCompatibleBitmap(hdcW, w, h)
    gdi32.SelectObject(hdcM, hbmp)
    gdi32.BitBlt(hdcM, 0, 0, w, h, hdcW, 0, 0, 0x00CC0020)

    class BIH(ctypes.Structure):
        _fields_ = [("a", wintypes.DWORD), ("b", wintypes.LONG), ("c", wintypes.LONG),
                    ("d", wintypes.WORD), ("e", wintypes.WORD), ("f", wintypes.DWORD),
                    ("g", wintypes.DWORD), ("h", wintypes.LONG), ("i", wintypes.LONG),
                    ("j", wintypes.DWORD), ("k", wintypes.DWORD)]

    bmi = BIH()
    bmi.a, bmi.b, bmi.c, bmi.d, bmi.e = 40, w, -h, 1, 32
    buf = ctypes.create_string_buffer(w * h * 4)
    gdi32.GetDIBits(hdcM, hbmp, 0, h, buf, ctypes.byref(bmi), 0)
    bmp = b"BM" + struct.pack("<IHHI", 54 + w * h * 4, 0, 0, 54)
    bmp += struct.pack("<IiiHHIIiiII", 40, w, -h, 1, 32, 0, w * h * 4, 0, 0, 0, 0)
    bmp += buf.raw
    gdi32.DeleteObject(hbmp)
    gdi32.DeleteDC(hdcM)
    user32.ReleaseDC(hwnd, hdcW)
    pw, ph = bmp_to_png(bmp, out)
    print(f"截图 {out} 客户区 {pw}x{ph}")
    return True


LEFT_DOWN, LEFT_UP = 0x0002, 0x0004
VK_CONTROL, VK_RETURN, VK_SHIFT = 0x11, 0x0D, 0x10
KEYUP = 0x0002

# ---- SendInput（现代输入注入，绕过 mouse_event 的局限）----
ULONG_PTR = ctypes.c_size_t


class MOUSEINPUT(ctypes.Structure):
    _fields_ = [("dx", wintypes.LONG), ("dy", wintypes.LONG), ("mouseData", wintypes.DWORD),
                ("dwFlags", wintypes.DWORD), ("time", wintypes.DWORD), ("dwExtraInfo", ULONG_PTR)]


class KEYBDINPUT(ctypes.Structure):
    _fields_ = [("wVk", wintypes.WORD), ("wScan", wintypes.WORD), ("dwFlags", wintypes.DWORD),
                ("time", wintypes.DWORD), ("dwExtraInfo", ULONG_PTR)]


class _INPUT_UNION(ctypes.Union):
    _fields_ = [("mi", MOUSEINPUT), ("ki", KEYBDINPUT)]


class INPUT(ctypes.Structure):
    _fields_ = [("type", wintypes.DWORD), ("u", _INPUT_UNION)]


INPUT_MOUSE, INPUT_KEYBOARD = 0, 1
MOUSEEVENTF_MOVE, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_VIRTUALDESK = 0x0001, 0x8000, 0x4000
SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN = 76, 77, 78, 79


def _send_mouse_abs(sx, sy, flags):
    vx = user32.GetSystemMetrics(SM_XVIRTUALSCREEN)
    vy = user32.GetSystemMetrics(SM_YVIRTUALSCREEN)
    vw = user32.GetSystemMetrics(SM_CXVIRTUALSCREEN)
    vh = user32.GetSystemMetrics(SM_CYVIRTUALSCREEN)
    nx = int((sx - vx) * 65535 / max(vw - 1, 1))
    ny = int((sy - vy) * 65535 / max(vh - 1, 1))
    inp = INPUT(type=INPUT_MOUSE)
    inp.u.mi = MOUSEINPUT(nx, ny, 0, flags | MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK, 0, 0)
    return user32.SendInput(1, ctypes.byref(inp), ctypes.sizeof(INPUT))


def _send_key(vk, up=False):
    inp = INPUT(type=INPUT_KEYBOARD)
    inp.u.ki = KEYBDINPUT(vk, 0, KEYUP if up else 0, 0, 0)
    return user32.SendInput(1, ctypes.byref(inp), ctypes.sizeof(INPUT))


WM_MOUSEMOVE, WM_LBUTTONDOWN, WM_LBUTTONUP = 0x0200, 0x0201, 0x0202
WM_LBUTTONDBLCLK, WM_KEYDOWN, WM_KEYUP, WM_CHAR = 0x0203, 0x0100, 0x0101, 0x0102
MK_LBUTTON, MK_CONTROL = 0x0001, 0x0008


def post_click(cx, cy, ctrl=False, double=False):
    """直接 PostMessage 到目标窗口（不依赖前台焦点，绕过焦点抢占）。"""
    hwnd = find_window()
    if not hwnd:
        print("未找到窗口")
        return
    lp = (cy << 16) | (cx & 0xFFFF)
    wp = MK_CONTROL if ctrl else 0
    user32.PostMessageW(hwnd, WM_MOUSEMOVE, 0, lp)
    time.sleep(0.05)
    if double:
        # 双击序列：down/up/dblclk/up
        user32.PostMessageW(hwnd, WM_LBUTTONDOWN, wp | MK_LBUTTON, lp)
        time.sleep(0.04)
        user32.PostMessageW(hwnd, WM_LBUTTONUP, wp, lp)
        time.sleep(0.04)
        user32.PostMessageW(hwnd, WM_LBUTTONDBLCLK, wp | MK_LBUTTON, lp)
        time.sleep(0.04)
        user32.PostMessageW(hwnd, WM_LBUTTONUP, wp, lp)
    else:
        user32.PostMessageW(hwnd, WM_LBUTTONDOWN, wp | MK_LBUTTON, lp)
        time.sleep(0.05)
        user32.PostMessageW(hwnd, WM_LBUTTONUP, wp, lp)
    print(f"PostMessage {'Ctrl+' if ctrl else ''}{'双击' if double else '单击'} 客户区({cx},{cy}) → HWND {hwnd}")


def post_text(text):
    hwnd = find_window()
    if not hwnd:
        print("未找到窗口")
        return
    for ch in text:
        if ch == "\n":
            user32.PostMessageW(hwnd, WM_KEYDOWN, VK_RETURN, 0)
            user32.PostMessageW(hwnd, WM_CHAR, 13, 0)
            user32.PostMessageW(hwnd, WM_KEYUP, VK_RETURN, 0)
        else:
            user32.PostMessageW(hwnd, WM_CHAR, ord(ch), 0)
        time.sleep(0.03)
    print(f"PostMessage 输入 {len(text)} 字符")


def force_foreground(hwnd):
    """AttachThreadInput 绕过前台限制，强制把 hwnd 设为前台。"""
    fg = user32.GetForegroundWindow()
    fg_tid = user32.GetWindowThreadProcessId(fg, None)
    target_tid = user32.GetWindowThreadProcessId(hwnd, None)
    cur_tid = kernel32.GetCurrentThreadId()
    user32.AttachThreadInput(cur_tid, fg_tid, True)
    user32.AttachThreadInput(cur_tid, target_tid, True)
    user32.BringWindowToTop(hwnd)
    user32.SetForegroundWindow(hwnd)
    user32.SetActiveWindow(hwnd)
    user32.SetFocus(hwnd)
    user32.AttachThreadInput(cur_tid, fg_tid, False)
    user32.AttachThreadInput(cur_tid, target_tid, False)


def send_click(cx, cy, ctrl=False, double=False):
    """强制前台 + SendInput 真实点击。"""
    hwnd = find_window()
    if not hwnd:
        print("未找到窗口")
        return
    force_foreground(hwnd)
    time.sleep(0.5)
    fg = foreground_title()
    sx, sy = to_screen(hwnd, cx, cy)
    _send_mouse_abs(sx, sy, 0)
    time.sleep(0.25)
    if ctrl:
        _send_key(VK_CONTROL)
        time.sleep(0.08)
    rounds = 2 if double else 1
    for i in range(rounds):
        _send_mouse_abs(sx, sy, LEFT_DOWN)
        time.sleep(0.05)
        _send_mouse_abs(sx, sy, LEFT_UP)
        if double and i == 0:
            time.sleep(0.07)
    if ctrl:
        time.sleep(0.08)
        _send_key(VK_CONTROL, up=True)
    print(f"SendInput {'Ctrl+' if ctrl else ''}{'双击' if double else '单击'} ({cx},{cy}) 前台={fg!r} 光标={cursor_pos()}")


def cursor_pos():
    p = wintypes.POINT()
    user32.GetCursorPos(ctypes.byref(p))
    return p.x, p.y


def foreground_title():
    h = user32.GetForegroundWindow()
    n = user32.GetWindowTextLengthW(h)
    buf = ctypes.create_unicode_buffer(n + 1)
    user32.GetWindowTextW(h, buf, n + 1)
    return buf.value
VKMAP = {"ENTER": 0x0D, "TAB": 0x09, "ESCAPE": 0x1B, "UP": 0x26, "DOWN": 0x28,
         "LEFT": 0x25, "RIGHT": 0x27, "BACK": 0x08, "DELETE": 0x2E,
         "HOME": 0x24, "END": 0x23, "PGUP": 0x21, "PGDN": 0x22, "SPACE": 0x20,
         "F1": 0x70, "F2": 0x71, "F3": 0x72, "F11": 0x7A, "CTRL": 0x11}


def click_at(cx, cy, ctrl=False, double=False):
    hwnd = find_window()
    if not hwnd:
        print("未找到窗口")
        return
    user32.SetForegroundWindow(hwnd)
    time.sleep(0.4)
    sx, sy = to_screen(hwnd, cx, cy)
    # 移动鼠标到目标（绝对坐标 SendInput）
    _send_mouse_abs(sx, sy, 0)
    time.sleep(0.2)
    actual = cursor_pos()
    fg = foreground_title()
    print(f"目标屏幕({sx},{sy}) 实际光标{actual} 前台窗口={fg!r}")
    if ctrl:
        _send_key(VK_CONTROL)
        time.sleep(0.08)
    rounds = 2 if double else 1
    for i in range(rounds):
        _send_mouse_abs(sx, sy, LEFT_DOWN)
        time.sleep(0.04)
        _send_mouse_abs(sx, sy, LEFT_UP)
        if double and i == 0:
            time.sleep(0.06)  # 双击间隔须 < 系统双击时间(默认500ms)
    if ctrl:
        time.sleep(0.08)
        _send_key(VK_CONTROL, up=True)
    print(f"{'Ctrl+' if ctrl else ''}{'双击' if double else '单击'} 客户区({cx},{cy}) 已注入")


def type_text(text):
    hwnd = find_window()
    if not hwnd:
        print("未找到窗口")
        return
    user32.SetForegroundWindow(hwnd)
    time.sleep(0.3)
    for ch in text:
        if ch == "\n":
            user32.keybd_event(VK_RETURN, 0, 0, 0)
            time.sleep(0.03)
            user32.keybd_event(VK_RETURN, 0, KEYUP, 0)
            time.sleep(0.05)
            continue
        vk = user32.VkKeyScanW(ord(ch))
        if vk == -1:
            continue
        code = vk & 0xFF
        shift = (vk >> 8) & 1
        if shift:
            user32.keybd_event(VK_SHIFT, 0, 0, 0)
            time.sleep(0.02)
        user32.keybd_event(code, 0, 0, 0)
        time.sleep(0.025)
        user32.keybd_event(code, 0, KEYUP, 0)
        if shift:
            time.sleep(0.02)
            user32.keybd_event(VK_SHIFT, 0, KEYUP, 0)
        time.sleep(0.025)
    print(f"已输入 {len(text)} 字符")


def press_key(name):
    hwnd = find_window()
    if not hwnd:
        print("未找到窗口")
        return
    user32.SetForegroundWindow(hwnd)
    time.sleep(0.25)
    vk = VKMAP.get(name.upper())
    if vk is None:
        print("未知按键", name)
        return
    user32.keybd_event(vk, 0, 0, 0)
    time.sleep(0.04)
    user32.keybd_event(vk, 0, KEYUP, 0)
    print("按键", name)


def press_combo(mods, key):
    """组合键：mods 为逗号分隔的修饰键名（CTRL/SHIFT/ALT），key 为按键名或单字符。"""
    hwnd = find_window()
    if not hwnd:
        print("未找到窗口")
        return
    user32.SetForegroundWindow(hwnd)
    time.sleep(0.25)
    mod_vks = []
    for m in mods.split(","):
        m = m.strip().upper()
        if m in VKMAP:
            mod_vks.append(VKMAP[m])
    ku = key.strip().upper()
    vk = VKMAP.get(ku)
    if vk is None and len(ku) == 1:
        vk = ord(ku)
    if vk is None:
        print("未知按键", key)
        return
    for mv in mod_vks:
        user32.keybd_event(mv, 0, 0, 0)
        time.sleep(0.03)
    user32.keybd_event(vk, 0, 0, 0)
    time.sleep(0.04)
    user32.keybd_event(vk, 0, KEYUP, 0)
    for mv in reversed(mod_vks):
        time.sleep(0.03)
        user32.keybd_event(mv, 0, KEYUP, 0)
    print("组合键", "+".join(m.strip().upper() for m in mods.split(",")) + "+" + key)


def launch(logfile="gui_run.log"):
    import subprocess
    exe = "target/release/finalshell-rs.exe"
    log = open(logfile, "wb")
    p = subprocess.Popen([exe], stdout=log, stderr=subprocess.STDOUT,
                         creationflags=0x00000008)
    open("gui.pid", "w").write(str(p.pid))
    print(f"已启动 PID {p.pid}，日志 → {logfile}")


def alive():
    try:
        pid = int(open("gui.pid").read().strip())
    except Exception:
        print("无 gui.pid")
        return
    k = ctypes.windll.kernel32
    h = k.OpenProcess(0x1000, False, pid)
    if h:
        k.CloseHandle(h)
        print(f"PID {pid} 存活")
    else:
        print(f"PID {pid} 已退出")


if __name__ == "__main__":
    if len(sys.argv) < 2:
        print(__doc__)
        sys.exit(1)
    cmd = sys.argv[1]
    if cmd == "launch":
        launch(sys.argv[2] if len(sys.argv) > 2 else "gui_run.log")
    elif cmd == "alive":
        alive()
    elif cmd == "shot":
        shot(sys.argv[2] if len(sys.argv) > 2 else "gui.png")
    elif cmd == "rect":
        h = find_window()
        if h:
            r = wintypes.RECT()
            user32.GetWindowRect(h, ctypes.byref(r))
            cw, ch = client_size(h)
            print(f"窗口({r.left},{r.top})-({r.right},{r.bottom}) 客户区 {cw}x{ch}")
        else:
            print("未找到窗口")
    elif cmd == "dblclick":
        click_at(int(sys.argv[2]), int(sys.argv[3]), double=True)
    elif cmd == "ctrlclick":
        click_at(int(sys.argv[2]), int(sys.argv[3]), ctrl=True)
    elif cmd == "click":
        click_at(int(sys.argv[2]), int(sys.argv[3]))
    elif cmd == "pdblclick":
        post_click(int(sys.argv[2]), int(sys.argv[3]), double=True)
    elif cmd == "pctrlclick":
        post_click(int(sys.argv[2]), int(sys.argv[3]), ctrl=True)
    elif cmd == "pclick":
        post_click(int(sys.argv[2]), int(sys.argv[3]))
    elif cmd == "ptype":
        post_text(sys.argv[2])
    elif cmd == "sdblclick":
        send_click(int(sys.argv[2]), int(sys.argv[3]), double=True)
    elif cmd == "sctrlclick":
        send_click(int(sys.argv[2]), int(sys.argv[3]), ctrl=True)
    elif cmd == "sclick":
        send_click(int(sys.argv[2]), int(sys.argv[3]))
    elif cmd == "type":
        type_text(sys.argv[2])
    elif cmd == "key":
        press_key(sys.argv[2])
    elif cmd == "combo":
        press_combo(sys.argv[2], sys.argv[3])
    else:
        print(__doc__)
