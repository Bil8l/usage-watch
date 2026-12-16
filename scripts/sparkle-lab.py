"""Isolated Sparkle update rehearsal. No release workflow, production keys or upload."""
import argparse
import base64
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from io import BytesIO
import json
import os
from pathlib import Path
import plistlib
import re
import shutil
import subprocess
import sys
import tempfile
import threading
import time
from urllib.parse import urlsplit
from urllib.request import urlopen
from xml.etree import ElementTree as ET
import zipfile

from cryptography.exceptions import InvalidSignature
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey

ROOT = Path(__file__).resolve().parents[1]
FRAMEWORK_VERSION = "2.11.0"
DIGEST = "34940e60a4f8a0b1c3bcbb8a6ecc15a0708b55d0b667e9a3bfc732df354bb89e"
BUNDLE = "com.usagewatch.sparkle-lab"
NAME = "Usage Watch Lab"
VERSIONS = ("1.6.1", "1.6.2")
NS = "http://www.andymatuschak.org/xml-namespaces/sparkle"
MARKER = b"<!-- sparkle-signatures:\n"
ARCHIVE = "UsageWatchLab.zip"
CI_DRIVER = False


def b64(data):
    return base64.b64encode(data).decode("ascii")


def info(version, base, public):
    return dict(UWTestDriver=CI_DRIVER, CFBundleName=NAME, CFBundleDisplayName=NAME, CFBundleIdentifier=BUNDLE,
                CFBundleExecutable="UsageWatch", CFBundlePackageType="APPL",
                CFBundleVersion=version, CFBundleShortVersionString=version,
                LSMinimumSystemVersion="11.0", LSUIElement=True, NSHighResolutionCapable=True,
                NSPrincipalClass="NSApplication", SUFeedURL=base + "appcast.xml",
                SUPublicEDKey=b64(public.public_bytes_raw()), SURequireSignedFeed=True,
                SURequireFeedBundleIdentifier=True, SUVerifyUpdateBeforeExtraction=True,
                SUEnableAutomaticChecks=True, SUAutomaticallyUpdate=True,
                SUScheduledCheckInterval=21600, SUSendProfileInfo=False,
                NSAppTransportSecurity={"NSAllowsLocalNetworking": True})


def feed(base, payload, key):
    data = f"""<?xml version="1.0" encoding="utf-8"?>
<rss version="2.0" xmlns:sparkle="{NS}">
<channel>
<title>{NAME}</title>
<sparkle:bundleIdentifier>{BUNDLE}</sparkle:bundleIdentifier>
<item>
<title>Local update {VERSIONS[1]}</title>
<sparkle:version>{VERSIONS[1]}</sparkle:version>
<sparkle:shortVersionString>{VERSIONS[1]}</sparkle:shortVersionString>
<sparkle:minimumSystemVersion>11.0</sparkle:minimumSystemVersion>
<description>Test automatic installation and relaunch on this Mac.</description>
<enclosure url="{base}{ARCHIVE}" length="{len(payload)}" type="application/octet-stream" sparkle:edSignature="{b64(key.sign(payload))}"/>
</item>
</channel>
</rss>
""".encode()
    return data + MARKER + f"edSignature: {b64(key.sign(data))}\nlength: {len(data)}\n-->\n".encode()


def verify(xml, payload, public, base):
    data, sep, trailer = xml.rpartition(MARKER)
    sig = re.fullmatch(rb"edSignature: (\S+)\nlength: (\d+)\n-->\n", trailer)
    if not sep or not sig or int(sig[2]) != len(data):
        raise ValueError("Invalid feed trailer")
    public.verify(base64.b64decode(sig[1], validate=True), data)
    channel = ET.fromstring(data).find("channel")
    item = channel.find("item")
    enclosure = item.find("enclosure")
    if (channel.findtext(f"{{{NS}}}bundleIdentifier") != BUNDLE
            or item.findtext(f"{{{NS}}}version") != VERSIONS[1]
            or enclosure.get("url") != base + ARCHIVE or int(enclosure.get("length")) != len(payload)):
        raise ValueError("Unexpected lab update")
    public.verify(base64.b64decode(enclosure.get(f"{{{NS}}}edSignature"), validate=True), payload)
    with zipfile.ZipFile(BytesIO(payload)) as z:
        metadata = plistlib.loads(z.read(f"{NAME}.app/Contents/Info.plist"))
        if metadata != info(VERSIONS[1], base, public):
            raise ValueError("Wrong bundle, signing key or version")


class Handler(BaseHTTPRequestHandler):
    def do_GET(self):
        path = urlsplit(self.path).path
        if path not in self.server.files:
            return self.send_error(404)
        self.server.requests.add(path)
        data = self.server.files[path]
        self.send_response(200)
        self.send_header("Content-Type", "application/xml" if path.endswith("xml") else "application/zip")
        self.send_header("Content-Length", str(len(data)))
        self.send_header("Cache-Control", "no-store")
        self.end_headers()
        self.wfile.write(data)


def build(work, base, public):
    sdk = work / "sdk"
    sdk.mkdir()
    filename = f"Sparkle-{FRAMEWORK_VERSION}.tar.xz"
    cached = ROOT / ".scratch/sparkle" / filename
    archive = sdk / filename
    if cached.is_file():
        shutil.copyfile(cached, archive)
    else:
        url = f"https://github.com/sparkle-project/Sparkle/releases/download/{FRAMEWORK_VERSION}/{filename}"
        with urlopen(url, timeout=60) as response, archive.open("wb") as output:
            shutil.copyfileobj(response, output)
    if hashlib.sha256(archive.read_bytes()).hexdigest() != DIGEST:
        raise ValueError("Sparkle SDK checksum mismatch")
    run = lambda *args: subprocess.run(args, check=True)
    run("/usr/bin/tar", "-xf", archive, "-C", sdk)
    source = work / "source"
    source.mkdir()
    for directory in ("src", "assets", "ui"):
        shutil.copytree(ROOT / directory, source / directory)
    shutil.copyfile(ROOT / "build.rs", source / "build.rs")
    env = dict(os.environ, UW_SPARKLE_LAB_FRAMEWORKS=str(sdk), UW_POSTHOG_TOKEN="",
               UW_SUPPORT_URL="", CARGO_TARGET_DIR=str(source / "target"))
    apps = []
    # Files copied from Windows may contain CRLF. Python normalizes them on read.
    for version in VERSIONS:
        for file in ("Cargo.toml", "Cargo.lock"):
            original = (ROOT / file).read_text(encoding="utf-8")
            text, count = re.subn(r'(name = "usage-watch"\nversion = ")[^"]+', r'\g<1>' + version, original)
            if count != 1:
                raise ValueError(f"Unexpected version field in {file}")
            (source / file).write_text(text, encoding="utf-8")
        subprocess.run(["cargo", "build", "--locked", "--bin", "UsageWatch"], cwd=source, env=env, check=True)
        app = work / version / f"{NAME}.app"
        contents = app / "Contents"
        (contents / "MacOS").mkdir(parents=True)
        shutil.copy2(source / "target/debug/UsageWatch", contents / "MacOS/UsageWatch")
        run("/usr/bin/ditto", sdk / "Sparkle.framework", contents / "Frameworks/Sparkle.framework")
        (contents / "Resources").mkdir()
        shutil.copyfile(sdk / "LICENSE", contents / "Resources/Sparkle-LICENSE.txt")
        (contents / "Info.plist").write_bytes(plistlib.dumps(info(version, base, public)))
        run("/usr/bin/codesign", "--force", "--sign", "-", app)
        run("/usr/bin/codesign", "--verify", "--strict", "--deep", app)
        apps.append(app)
    payload = work / ARCHIVE
    run("/usr/bin/ditto", "-c", "-k", "--keepParent", apps[1], payload)
    return apps[0], payload.read_bytes()


def rehearse(args):
    key = Ed25519PrivateKey.generate()
    public = key.public_key()
    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        base = f"http://127.0.0.1:{server.server_port}/"
        if args.self_test:
            buf = BytesIO()
            with zipfile.ZipFile(buf, "w") as z:
                z.writestr(f"{NAME}.app/Contents/Info.plist", plistlib.dumps(info(VERSIONS[1], base, public)))
            payload = buf.getvalue()
        else:
            if sys.platform != "darwin":
                raise SystemExit("Native installation requires macOS. Use --self-test on other hosts.")
            lab_root = Path.home() / "Applications" / "Usage Watch Tests"
            lab_root.mkdir(parents=True, exist_ok=True)
            work = Path(tempfile.mkdtemp(prefix="usage-watch-lab-", dir=lab_root))
            print("Lab directory:", work, flush=True)
            app, payload = build(work, base, public)
        xml = feed(base, payload, key)
        del key
        changed = bytes([payload[0] ^ 1]) + payload[1:]
        server.requests = set()
        server.files = {"/appcast.xml": xml, "/" + ARCHIVE: changed if args.tamper else payload}
        threading.Thread(target=server.serve_forever, daemon=True).start()
        try:
            with urlopen(base + "appcast.xml", timeout=5) as r:
                received = r.read()
            with urlopen(base + ARCHIVE, timeout=5) as r:
                downloaded = r.read()
            verify(received, payload, public, base)
            if not args.tamper:
                verify(received, downloaded, public, base)
            if args.self_test:
                for doc, data, pub in [(xml.replace(b"Local", b"Other"), payload, public),
                                       (xml, changed, public), (xml, payload, Ed25519PrivateKey.generate().public_key())]:
                    try:
                        verify(doc, data, pub, base)
                    except InvalidSignature:
                        continue
                    raise AssertionError("Unexpected signature acceptance")
                print("Verified local feed and ZIP. Rejected changed feed, changed ZIP and wrong key.")
                return
            log = Path.home() / ".config/UsageWatchSparkleLab/runtime.log"
            server.requests.clear()
            config = log.parent / "config.json"
            if args.ci:
                log.parent.mkdir(parents=True, exist_ok=True)
                with config.open("x") as f:
                    json.dump({"ui": {"alertThreshold": 30, "theme": "light", "autoCheckUpdates": True}}, f)
            original = hashlib.sha256((app / "Contents/MacOS/UsageWatch").read_bytes()).digest()
            old = log.stat().st_size if log.exists() else 0
            subprocess.run(["/usr/bin/open", "-n", app], check=True)
            print("Check About in Usage Watch Lab. Ctrl+C stops the feed.", flush=True)
            seen = {}
            deadline = time.monotonic() + 100
            while True:
                if args.ci and time.monotonic() > deadline:
                    raise TimeoutError(f"Sparkle timed out. HTTP paths {server.requests}, windows {seen}")
                time.sleep(1)
                if not log.exists():
                    continue
                with log.open("rb") as stream:
                    if log.stat().st_size < old:
                        old = 0
                    stream.seek(old)
                    for line in stream:
                        if not line.endswith(b"\n"):
                            break
                        old += len(line)
                        event = json.loads(line)
                        print(event, flush=True)
                        if event.get("event") == "window-ready":
                            version = event["version"]
                            seen[version] = event["pid"]
                            print("Window ready:", version, flush=True)
                            if version == VERSIONS[1]:
                                installed = plistlib.loads((app / "Contents/Info.plist").read_bytes())
                                if (args.tamper or VERSIONS[0] not in seen
                                        or seen[VERSIONS[0]] == seen[version]
                                        or installed["CFBundleVersion"] != version):
                                    raise AssertionError("Unexpected relaunch")
                                if args.ci:
                                    assert server.requests >= {"/appcast.xml", "/" + ARCHIVE}
                                    assert hashlib.sha256((app / "Contents/MacOS/UsageWatch").read_bytes()).digest() != original
                                    prefs = json.loads(config.read_text())["ui"]
                                    assert prefs["alertThreshold"] == 30 and prefs["theme"] == "light"
                                    subprocess.run(["codesign", "--verify", "--deep", "--strict", app], check=True)
                                    print("PASS: new binary, new PID, expected version and preserved settings")
                                    return
                                print("Confirmed updated app launched.", flush=True)
                        if event.get("event") == "sparkle-error":
                            print("Sparkle:", event["reason"], flush=True)
                            if args.ci:
                                if not args.tamper or "rejected" not in event["reason"]:
                                    raise RuntimeError(event["reason"])
                                assert "/" + ARCHIVE in server.requests
                                time.sleep(2)
                                assert hashlib.sha256((app / "Contents/MacOS/UsageWatch").read_bytes()).digest() == original
                                os.kill(seen[VERSIONS[0]], 0)
                                print("PASS: Sparkle rejected modified ZIP and original app is still running")
                                return
        finally:
            server.shutdown()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--self-test", action="store_true", help="Portable signing and transport tests only")
    mode.add_argument("--tamper", action="store_true", help="Mac only. Serve a corrupted test ZIP")
    parser.add_argument("--ci", action="store_true", help="Run on a disposable GitHub-hosted Mac")
    options = parser.parse_args()
    if options.ci and os.environ.get("GITHUB_ACTIONS") != "true":
        parser.error("--ci requires GitHub Actions")
    CI_DRIVER = options.ci
    try:
        rehearse(options)
    except KeyboardInterrupt:
        pass
