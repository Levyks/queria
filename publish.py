"""Publishes every crate of this version that crates.io doesn't have yet.

    python publish.py              # only checks
    python publish.py --publish    # uploads, which can't be undone

It uses the login that `cargo login` saved. crates.io allows few new names at a time, so it
waits and goes on. It can be stopped and run again.
"""

import re
import subprocess
import sys
import time
import tomllib
import urllib.error
import urllib.request

# Each one needs only the ones before it.
CRATES = [
    "queria-macros",
    "queria",
    "queria-mysql-dialect",
    "queria-trixdb",
    "queria-mysql",
    "queria-postgres",
    "queria-sqlite",
    "queria-sqlserver",
    "oracle-rs-queria",
    "queria-oracle",
    "queria-cli",
]


def published(name, version):
    url = f"https://index.crates.io/{name[:2]}/{name[2:4]}/{name}"
    request = urllib.request.Request(url, headers={"User-Agent": "release-check"})
    try:
        with urllib.request.urlopen(request, timeout=30) as response:
            return f'"vers":"{version}"' in response.read().decode()
    except urllib.error.HTTPError as error:
        if error.code == 404:
            return False
        raise


def main():
    if sys.argv[1:] not in ([], ["--publish"]):
        sys.exit(__doc__)
    with open("Cargo.toml", "rb") as file:
        version = tomllib.load(file)["workspace"]["package"]["version"]
    if not sys.argv[1:]:
        command = ["cargo", "publish", "--workspace", "--locked", "--dry-run"]
        sys.exit(subprocess.run(command).returncode)
    for name in CRATES:
        while not published(name, version):
            print(f"publishing {name} {version}", flush=True)
            # Cargo refuses uncommitted changes, and waits until the crate can be used.
            command = ["cargo", "publish", "--locked", "-p", name]
            result = subprocess.run(command, stderr=subprocess.PIPE, text=True, errors="replace")
            print(result.stderr[-1500:], flush=True)
            if result.returncode == 0:
                break
            if not re.search(r"\b429\b|too many requests", result.stderr, re.IGNORECASE):
                sys.exit(f"{name} was not published")
            print("crates.io wants a pause; trying again in 10 minutes", flush=True)
            time.sleep(600)
        else:
            print(f"{name} {version} is there already", flush=True)
            continue
        print(f"{name} {version} is published", flush=True)


if __name__ == "__main__":
    main()
