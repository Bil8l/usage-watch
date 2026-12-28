"""Run the real native shell against isolated data. Never modify release assets."""
from pathlib import Path
import os
import shutil
import subprocess
import sys
import tempfile

root = Path(__file__).resolve().parents[1]
with tempfile.TemporaryDirectory(prefix="usage-watch-smoke-") as tmp:
    work = Path(tmp)
    for directory in ("src", "ui", "assets"):
        shutil.copytree(root / directory, work / directory)
    for name in ("Cargo.toml", "Cargo.lock", "build.rs"):
        shutil.copyfile(root / name, work / name)
    shutil.copyfile(root / "scripts/ui-smoke.rs", work / "src/main.rs")
    if sys.platform == "darwin":
        with (work / "src/platform/macos/native_ui.m").open("ab") as out:
            out.write(b"\n" + (root / "scripts/ui-smoke.m").read_bytes())
    # Keep the test's view toggles separate from the user's saved window mode.
    app = work / "ui/app.js"
    app.write_bytes(app.read_bytes().replace(b"localStorage.", b"sessionStorage."))
    with app.open("ab") as out:
        out.write(b"\n" + (root / "scripts/ui-smoke.js").read_bytes())
    subprocess.run([os.getenv("CARGO", "cargo"), "build", "--locked", "--target-dir", "target"],
                   cwd=work, check=True)
    exe = work / "target/debug" / ("UsageWatch.exe" if os.name == "nt" else "UsageWatch")
    if os.getenv("UW_SMOKE_COPY"):
        shutil.copy2(exe, os.environ["UW_SMOKE_COPY"])
    command = [exe]
    if sys.platform == "linux" and (os.environ.get("CI") or not os.environ.get("DISPLAY")):
        # WebKit runs unprivileged even when the build container runs as root.
        runner = []
        if os.getuid() == 0:
            shutil.chown(work, user="nobody")
            runner = ["runuser", "-u", "nobody", "--"]
        command = runner + ["env", f"HOME={work}", f"XDG_RUNTIME_DIR={work}", "GDK_BACKEND=x11",
                            "LIBGL_ALWAYS_SOFTWARE=1", "dbus-run-session", "--", "xvfb-run", "-a", exe]
    subprocess.run(command, cwd=work, check=True, timeout=45)
    if sys.platform == "darwin":
        dest = root / "target/ui-snapshots"
        dest.mkdir(parents=True, exist_ok=True)
        for view in ("accounts", "preferences", "agents", "about", "widget"):
            shutil.copyfile(work / f"{view}.png", dest / f"{view}.png")
