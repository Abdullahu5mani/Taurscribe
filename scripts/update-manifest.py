#!/usr/bin/env python3
"""Build the updater's latest.json (see src-tauri/src/app/updater.rs).

Each build job writes a fragment for the platform it built:
    update-manifest.py fragment <target> <file name> <signature file>
The release job merges them:
    update-manifest.py merge <tag> <download base URL> <fragment>...

latest.json looks like:
    {"version": "0.2.1", "notes": "...", "pub_date": "...",
     "platforms": {"darwin-aarch64": {"url": "...", "signature": "..."}, ...}}
"""
import json
import sys
from datetime import datetime, timezone
from pathlib import Path


def fragment(target: str, file_name: str, sig_path: str) -> dict:
    return {"target": target, "file": file_name, "signature": Path(sig_path).read_text().strip()}


def merge(tag: str, base_url: str, fragments: list[str], notes: str = "") -> dict:
    platforms = {}
    for path in fragments:
        f = json.loads(Path(path).read_text())
        if f["target"] in platforms:
            raise SystemExit(f"two builds claim {f['target']}")
        platforms[f["target"]] = {"url": f"{base_url.rstrip('/')}/{f['file']}", "signature": f["signature"]}
    if not platforms:
        raise SystemExit("no update fragments: was TAURI_SIGNING_PRIVATE_KEY set?")
    return {
        "version": tag.removeprefix("v"),
        "notes": notes or f"Taurscribe {tag}",
        "pub_date": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "platforms": dict(sorted(platforms.items())),
    }


if __name__ == "__main__":
    cmd, *rest = sys.argv[1:]
    if cmd == "fragment":
        print(json.dumps(fragment(*rest)))
    elif cmd == "merge":
        tag, base, *frags = rest
        print(json.dumps(merge(tag, base, frags), indent=2))
    else:
        raise SystemExit(__doc__)
