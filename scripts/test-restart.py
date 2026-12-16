"""Exercise the real app, UI queue, helper, swap and restart in a disposable CI profile."""
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import time

if not os.getenv("CI"):
    sys.exit("Run only on a disposable CI machine")
root = Path(__file__).resolve().parents[1]
mac = sys.platform == "darwin"
# WebView2 can hold the working directory after the native window exits.
with tempfile.TemporaryDirectory(prefix="uw-restart-", ignore_cleanup_errors=os.name == "nt") as tmp:
    work = Path(tmp).resolve()
    for name in ("src", "ui", "assets"):
        shutil.copytree(root / name, work / name)
    for name in ("Cargo.toml", "Cargo.lock", "build.rs"):
        shutil.copyfile(root / name, work / name)

    # Only this temporary copy substitutes a local download for the network.
    updater = work / "src/core/updater.rs"
    code = updater.read_text()
    start = code.index("        let needs_check =", code.index("fn install_update_inner"))
    end = code.index("        let (asset_opt,", start)
    code = code[:start] + '''
        let file = PathBuf::from(std::env::var("UW_TEST_FILE").unwrap());
        let kind = if cfg!(target_os="macos") { "macos-app-zip" }
            else if cfg!(windows) { "exe" } else { "unix-bin" };
        self.inner.lock().unwrap().selected_asset = Some(json_obj! {
            "kind" => kind, "sha256" => sha256_file_hex(&file).unwrap(),
            "size" => fs::metadata(&file).unwrap().len() as i64
        });
        self.apply_patch(json_obj! {
            "status" => "available", "canAutoUpdate" => true,
            "latestVersion" => self.current_version.clone()
        });
''' + code[end:]
    start = code.index("            let dl = download_to_file(", start)
    end = code.index("            if self.cancelled", code.index("            )?;", start))
    code = code[:start] + '''
            struct Fixture { bytes: u64, sha256: String }
            let dl = Fixture {
                bytes: fs::copy(&file, &part_path).unwrap(),
                sha256: sha256_file_hex(&part_path).unwrap(),
            };
''' + code[end:]
    if mac:
        # The disposable fixture is locally built. Verify its ad hoc signature
        # here. Release packaging assesses the real ZIP using Gatekeeper.
        start = code.index('Command::new("/usr/sbin/spctl")')
        end = code.index('.status()', start)
        code = code[:start] + '''Command::new("/usr/bin/codesign")
                .arg("--verify")
                .arg(app_p.join("Contents/MacOS/UsageWatch"))
                ''' + code[end:]
    updater.write_text(code)
    app = work / "src/app.rs"
    code = app.read_text()
    hook = "let _ = cb_state_wv.updater.confirm_startup();"
    assert code.count(hook) == 1
    app.write_text(code.replace(hook, """
            let restarting = std::env::var_os("USAGE_WATCH_UPDATED_TO").is_some();
            let _ = cb_state_wv.updater.confirm_startup();
            if restarting {
                std::thread::spawn(|| {
                    std::thread::sleep(std::time::Duration::from_secs(3));
                    std::process::exit(0);
                });
            } else {
                trigger_install_update(&cb_state_wv, &cb_wh_wv, None);
            }
    """))
    # This fixture simulates a first launch and update. Never count either in PostHog.
    build_env = dict(os.environ, UW_POSTHOG_TOKEN="", UW_POSTHOG_REGION="")
    subprocess.run([os.getenv("CARGO", "cargo"), "build", "--locked", "--release"],
                   cwd=work, env=build_env, check=True)
    name = "UsageWatch.exe" if os.name == "nt" else "UsageWatch"
    original = work / "target/release" / name
    install = work / "install"
    install.mkdir()
    exe = install / ("UsageWatch.app/Contents/MacOS" if mac else "") / name
    exe.parent.mkdir(parents=True, exist_ok=True)
    shutil.copy2(original, exe)
    payload = work / "payload"
    if mac:
        import plistlib
        import re
        version = re.search(r'^version\s*=\s*"([^"]+)"', (work / "Cargo.toml").read_text(), re.M).group(1)
        (exe.parent.parent / "Info.plist").write_bytes(plistlib.dumps({"CFBundleShortVersionString": version}))
        subprocess.run(["codesign", "--force", "--sign", "-", exe], check=True)
        subprocess.run(["ditto", "-c", "-k", "--keepParent", install / "UsageWatch.app", payload], check=True)
    else:
        shutil.copy2(original, payload)
    profile = work / "profile"
    profile.mkdir(mode=0o700)
    env = dict(os.environ, HOME=str(profile), USERPROFILE=str(profile),
               UW_TEST_FILE=str(payload), XDG_RUNTIME_DIR=str(profile))
    command = [str(exe)]
    if sys.platform == "linux":
        if os.getuid() == 0:
            for p in (work, profile, install):
                shutil.chown(p, user="nobody")
            cookie = profile / "Xauthority"
            shutil.copyfile(env["XAUTHORITY"], cookie)
            shutil.chown(cookie, user="nobody")
            env["XAUTHORITY"] = str(cookie)
            command = ["runuser", "-u", "nobody", "--", "env", f"HOME={profile}"] + command
        env["GDK_BACKEND"] = "x11"
        env["LIBGL_ALWAYS_SOFTWARE"] = "1"
    log = profile / ".config/LiveUsageWatch/runtime.log"
    proc = subprocess.Popen(command, cwd=install, env=env)
    for _ in range(450):
        proc.poll()
        if log.exists():
            events = [json.loads(line) for line in log.read_text().splitlines() if line.endswith("}")]
            old = {e["pid"] for e in events if e.get("reason") == "update"}
            new = {e["pid"] for e in events if e.get("status") == "updated"}
            ready = {e["pid"] for e in events if e["event"] == "window-ready"}
            if old and (new & ready) - old and proc.returncode == 0:
                print("Confirmed native update shutdown and startup", old, new, flush=True)
                time.sleep(5)
                break
        time.sleep(.1)
    else:
        print(log.read_text() if log.exists() else "No startup log")
        raise RuntimeError(f"Update restart not confirmed, original exit code {proc.poll()}")
