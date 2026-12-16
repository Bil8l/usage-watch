"""Build and verify the signed Sparkle appcast. No network access."""
import argparse
import base64
from io import BytesIO
import os
from pathlib import Path
import plistlib
import re
from xml.etree import ElementTree as ET
from xml.sax.saxutils import escape
import zipfile

from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey

ROOT = Path(__file__).resolve().parents[1]
RELEASES = "https://github.com/Bil8l/usage-watch/releases"
FEED = RELEASES + "/latest/download/appcast.xml"
BUNDLE = "com.usagewatch.app"
NS = "http://www.andymatuschak.org/xml-namespaces/sparkle"
MARKER = b"<!-- sparkle-signatures:\n"
ARCHIVE = "UsageWatch-Sparkle.zip"


def b64(data):
    return base64.b64encode(data).decode("ascii")


def sign_feed(payload, key, *, name, bundle, version, url, description):
    data = f"""<?xml version="1.0" encoding="utf-8"?>
<rss version="2.0" xmlns:sparkle="{NS}">
<channel>
<title>{escape(name)}</title>
<sparkle:bundleIdentifier>{escape(bundle)}</sparkle:bundleIdentifier>
<item>
<title>{escape(name)} {version}</title>
<sparkle:version>{version}</sparkle:version>
<sparkle:shortVersionString>{version}</sparkle:shortVersionString>
<sparkle:minimumSystemVersion>11.0</sparkle:minimumSystemVersion>
<description>{escape(description)}</description>
<enclosure url="{escape(url)}" length="{len(payload)}" type="application/octet-stream" sparkle:edSignature="{b64(key.sign(payload))}"/>
</item>
</channel>
</rss>
""".encode()
    return data + MARKER + f"edSignature: {b64(key.sign(data))}\nlength: {len(data)}\n-->\n".encode()


def verify_feed(xml, payload, public, *, bundle, version, url):
    data, sep, trailer = xml.rpartition(MARKER)
    sig = re.fullmatch(rb"edSignature: (\S+)\nlength: (\d+)\n-->\n", trailer)
    if not sep or not sig or int(sig[2]) != len(data):
        raise ValueError("Invalid feed trailer")
    public.verify(base64.b64decode(sig[1], validate=True), data)
    channel = ET.fromstring(data).find("channel")
    item = channel.find("item")
    enclosure = item.find("enclosure")
    if (channel.findtext(f"{{{NS}}}bundleIdentifier") != bundle
            or item.findtext(f"{{{NS}}}version") != version
            or enclosure.get("url") != url or int(enclosure.get("length")) != len(payload)):
        raise ValueError("Unexpected update metadata")
    public.verify(base64.b64decode(enclosure.get(f"{{{NS}}}edSignature"), validate=True), payload)


def release(directory, version, dry_run):
    if not re.fullmatch(r"\d+\.\d+\.\d+", version):
        raise ValueError("Expected a stable version")
    expected = (ROOT / "assets/sparkle-public-key.txt").read_text().strip()
    payload = (directory / ARCHIVE).read_bytes()
    with zipfile.ZipFile(BytesIO(payload)) as z:
        info = plistlib.loads(z.read("UsageWatch.app/Contents/Info.plist"))
        required = {"CFBundleIdentifier": BUNDLE, "CFBundleVersion": version,
                    "CFBundleShortVersionString": version, "SUPublicEDKey": expected,
                    "SUFeedURL": FEED, "SUVerifyUpdateBeforeExtraction": True,
                    "SURequireSignedFeed": True, "SURequireFeedBundleIdentifier": True}
        if any(info.get(k) != v for k, v in required.items()) or "UWTestDriver" in info:
            raise ValueError("Unexpected Mac bundle settings")
        z.getinfo("UsageWatch.app/Contents/MacOS/UsageWatch")
        z.getinfo("UsageWatch.app/Contents/Frameworks/Sparkle.framework/Versions/B/Sparkle")
    if dry_run:
        key = Ed25519PrivateKey.generate()
    else:
        seed = base64.b64decode(os.environ.pop("SPARKLE_ED25519_SEED").strip(), validate=True)
        key = Ed25519PrivateKey.from_private_bytes(seed)
        if b64(key.public_key().public_bytes_raw()) != expected:
            raise ValueError("The signing key does not match the Mac app")
    args = dict(bundle=BUNDLE, version=version, url=f"{RELEASES}/download/v{version}/{ARCHIVE}")
    xml = sign_feed(payload, key, name="Usage Watch", description=f"Usage Watch {version} for Mac", **args)
    verify_feed(xml, payload, key.public_key(), **args)
    if not dry_run:
        (directory / "appcast.xml").write_bytes(xml)
    print("Verified Sparkle package and feed for", version, "(disposable key)" if dry_run else "")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("directory", type=Path)
    parser.add_argument("version")
    parser.add_argument("--dry-run", action="store_true")
    cli = parser.parse_args()
    release(cli.directory, cli.version, cli.dry_run)
