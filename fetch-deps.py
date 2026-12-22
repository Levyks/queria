"""Clones TrixDB and its two wire libraries into .deps, at the commits this project uses.

    python fetch-deps.py

They aren't on crates.io in these versions, and TrixDB expects the other two beside it.
Run it again after a commit here changes: it moves clones without changes of their own.
"""

import pathlib
import subprocess
import sys

COMMITS = {
    "trixdb": "a830b12f9208bfa64310ac9547b88a61f219f9d7",
    "tnswire": "a8e8eea325ef0b87feec63f2c532728532861089",
    "mysqlwire": "bf1b292c0999ff07e573782fee2cdb21b08c4ada",
}


def git(*arguments):
    result = subprocess.run(["git", *arguments], check=True, stdout=subprocess.PIPE, text=True)
    return result.stdout.strip()


def main():
    folder = pathlib.Path(__file__).resolve().parent / ".deps"
    folder.mkdir(exist_ok=True)
    for name, commit in COMMITS.items():
        path = str(folder / name)
        if not (folder / name / ".git").exists():
            git("clone", "--no-checkout", f"https://github.com/Levyks/{name}.git", path)
        elif git("-C", path, "rev-parse", "HEAD") == commit:
            continue
        elif git("-C", path, "status", "--porcelain"):
            sys.exit(f"{path} has changes; commit or remove them first")
        else:
            git("-C", path, "fetch", "origin")
        git("-C", path, "checkout", "--detach", commit)
        print(f"{name} is at {commit[:12]}")


if __name__ == "__main__":
    main()
