"""Add browser credentials only to the app named in the supplied Developer ID profile."""

import plistlib
import sys
from pathlib import Path

PASSKEYS = "com.apple.developer.web-browser.public-key-credential"
APP_ID = "com.apple.application-identifier"
TEAM = "com.apple.developer.team-identifier"


def app_entitlements(bundle, profile, base):
    schemes = {
        scheme
        for item in bundle.get("CFBundleURLTypes", [])
        for scheme in item["CFBundleURLSchemes"]
    }
    if not {"http", "https"} <= schemes:
        raise ValueError("The browser must handle HTTP and HTTPS before enabling passkeys.")
    grants = profile["Entitlements"]
    if grants.get(PASSKEYS) is not True:
        raise ValueError("This profile does not grant browser passkeys.")
    prefix = profile["ApplicationIdentifierPrefix"][0]
    if grants.get(APP_ID) != f'{prefix}.{bundle["CFBundleIdentifier"]}':
        raise ValueError("This profile is for a different app.")
    if grants.get(TEAM) not in profile["TeamIdentifier"]:
        raise ValueError("The profile's team identifier does not match.")
    return {**base, APP_ID: grants[APP_ID], TEAM: grants[TEAM], PASSKEYS: True}


if __name__ == "__main__":
    bundle = plistlib.loads(Path(sys.argv[1]).read_bytes())
    base = plistlib.loads(Path(sys.argv[2]).read_bytes())
    profile = plistlib.loads(sys.stdin.buffer.read())
    plistlib.dump(app_entitlements(bundle, profile, base), sys.stdout.buffer)
