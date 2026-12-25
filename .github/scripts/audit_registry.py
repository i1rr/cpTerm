"""Validate locked crate checksums and yank status against the public sparse index."""
from concurrent.futures import ThreadPoolExecutor
import json
from pathlib import Path
import re
import time
import tomllib
from urllib.request import Request, urlopen


def index_path(name):
    if not re.fullmatch(r"[A-Za-z0-9_-]+", name):
        raise ValueError(f"Invalid registry name {name!r}")
    name = name.lower()
    if len(name) <= 2:
        return f"{len(name)}/{name}"
    if len(name) == 3:
        return f"3/{name[0]}/{name}"
    return f"{name[:2]}/{name[2:4]}/{name}"


def check_versions(versions, records):
    found = {r["vers"]: r for r in records if r["vers"] in versions}
    for version, checksum in versions.items():
        if version not in found:
            yield f"{version} missing from registry"
        elif found[version]["cksum"] != checksum:
            yield f"{version} checksum mismatch"
        elif found[version]["yanked"]:
            yield f"{version} yanked"


def check_crate(item):
    name, versions = item
    request = Request("https://index.crates.io/" + index_path(name),
                      headers={"User-Agent": "cpTerm lock check (github.com/i1rr/cpTerm)"})
    for attempt in range(3):
        try:
            with urlopen(request, timeout=30) as stream:
                problems = list(check_versions(versions, (json.loads(line) for line in stream)))
            return [f"{name} {problem}" for problem in problems]
        except (OSError, ValueError, KeyError) as error:
            if attempt == 2:
                return [f"{name} registry lookup failed: {error}"]
            time.sleep(2 ** attempt)


def main():
    packages = tomllib.loads(Path("Cargo.lock").read_text(encoding="utf8"))["package"]
    crates = {}
    for p in packages:
        if "source" in p:
            crates.setdefault(p["name"], {})[p["version"]] = p["checksum"]
    if not crates:
        raise ValueError("Missing locked dependencies")
    with ThreadPoolExecutor(max_workers=6) as pool:
        errors = [e for group in pool.map(check_crate, crates.items()) for e in group]
    for error in errors:
        print(error)
    print(f"Checked {sum(map(len, crates.values()))} versions, {len(errors)} registry errors")
    return int(bool(errors))


if __name__ == "__main__":
    raise SystemExit(main())
