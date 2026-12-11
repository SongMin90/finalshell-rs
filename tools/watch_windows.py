"""监控指定进程在一段时间内创建的顶层窗口，用于验证控制台弹窗是否消除。
用法: python watch_windows.py <pid> [秒数]
"""
import ctypes
import sys
import time
from ctypes import wintypes

user32 = ctypes.windll.user32
kernel32 = ctypes.windll.kernel32
EnumProc = ctypes.WINFUNCTYPE(ctypes.c_bool, wintypes.HWND, wintypes.LPARAM)


def windows_of(pid):
    found = []

    def cb(hwnd, _):
        p = wintypes.DWORD()
        user32.GetWindowThreadProcessId(hwnd, ctypes.byref(p))
        if p.value == pid:
            n = user32.GetWindowTextLengthW(hwnd)
            buf = ctypes.create_unicode_buffer(n + 1)
            user32.GetWindowTextW(hwnd, buf, n + 1)
            cls = ctypes.create_unicode_buffer(256)
            user32.GetClassNameW(hwnd, cls, 256)
            found.append((hwnd, buf.value, cls.value, bool(user32.IsWindowVisible(hwnd))))
        return True

    user32.EnumWindows(EnumProc(cb), 0)
    return found


def child_processes(pid):
    """用 CreateToolhelp32Snapshot 枚举子进程。"""
    TH32CS_SNAPPROCESS = 0x00000002

    class PROCESSENTRY32W(ctypes.Structure):
        _fields_ = [("dwSize", wintypes.DWORD), ("cntUsage", wintypes.DWORD),
                    ("th32ProcessID", wintypes.DWORD), ("th32DefaultHeapID", ctypes.c_size_t),
                    ("th32ModuleID", wintypes.DWORD), ("cntThreads", wintypes.DWORD),
                    ("th32ParentProcessID", wintypes.DWORD), ("pcPriClassBase", wintypes.LONG),
                    ("dwFlags", wintypes.DWORD), ("szExeFile", ctypes.c_wchar * 260)]

    snap = kernel32.CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0)
    if snap == -1:
        return []
    entry = PROCESSENTRY32W()
    entry.dwSize = ctypes.sizeof(PROCESSENTRY32W)
    kids = []
    if kernel32.Process32FirstW(snap, ctypes.byref(entry)):
        while True:
            if entry.th32ParentProcessID == pid:
                kids.append((entry.th32ProcessID, entry.szExeFile))
            if not kernel32.Process32NextW(snap, ctypes.byref(entry)):
                break
    kernel32.CloseHandle(snap)
    return kids


if __name__ == "__main__":
    pid = int(sys.argv[1])
    secs = float(sys.argv[2]) if len(sys.argv) > 2 else 12.0
    seen_windows = {}
    seen_children = {}
    console_hits = 0
    deadline = time.time() + secs
    samples = 0
    while time.time() < deadline:
        samples += 1
        for hwnd, title, cls, vis in windows_of(pid):
            if hwnd not in seen_windows:
                seen_windows[hwnd] = (title, cls, vis)
                print(f"[窗口] HWND={hwnd} class={cls!r} title={title!r} visible={vis}", flush=True)
            # 控制台窗口类名为 ConsoleWindowClass
            if "Console" in cls:
                console_hits += 1
        for cpid, name in child_processes(pid):
            key = (cpid, name)
            if key not in seen_children:
                seen_children[key] = True
                print(f"[子进程] PID={cpid} {name}", flush=True)
        time.sleep(0.1)
    print(f"\n=== {secs}s 内采样 {samples} 次")
    print(f"该进程创建的窗口总数: {len(seen_windows)}")
    for hwnd, (title, cls, vis) in seen_windows.items():
        print(f"  HWND={hwnd} class={cls!r} title={title!r}")
    print(f"子进程总数: {len(seen_children)} → {list(seen_children.keys())}")
    print(f"控制台窗口采样命中次数: {console_hits}  (0 = 无弹窗)")
