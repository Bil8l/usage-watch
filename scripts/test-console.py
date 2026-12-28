"""Run the actual Windows cleanup test while watching for visible console windows."""
import ctypes as c
from ctypes import wintypes as w
import subprocess
import time

user = c.windll.user32
callback = c.WINFUNCTYPE(None, w.HANDLE, w.DWORD, w.HWND, w.LONG, w.LONG,
                         w.DWORD, w.DWORD)
shown = []


@callback
def on_show(hook, event, window, obj, child, thread, timestamp):
    if obj or child:
        return
    name = c.create_unicode_buffer(128)
    user.GetClassNameW(window, name, len(name))
    if name.value in ("ConsoleWindowClass", "CASCADIA_HOSTING_WINDOW_CLASS"):
        shown.append(name.value)


user.SetWinEventHook.restype = w.HANDLE
# EVENT_OBJECT_SHOW catches flashes too brief to see in a screenshot.
hook = user.SetWinEventHook(0x8002, 0x8002, None, on_show, 0, 0, 0)
if not hook:
    raise c.WinError()
try:
    test = "core::updater::tests::windows_cleanup_removes_helper_after_exit"
    with subprocess.Popen(["cargo", "test", "--locked", "--lib", test, "--", "--exact"],
                          stdout=subprocess.PIPE, text=True) as proc:
        msg = w.MSG()
        while True:
            while user.PeekMessageW(c.byref(msg), None, 0, 0, 1):
                user.DispatchMessageW(c.byref(msg))
            if proc.poll() is not None:
                break
            time.sleep(.005)
        output = proc.stdout.read()
        if proc.returncode or "1 passed" not in output:
            raise SystemExit(output)
finally:
    user.UnhookWinEvent(w.HANDLE(hook))
if shown:
    raise SystemExit(f"Console shown during cleanup: {shown}. Close unrelated consoles and retry.")
print("Cleanup passed without a visible console.")
