"""Prepare release executables to compare enabling Python against a stripped build.

This isolates the optional feature's cost. Also compare an archived pre-change
build when modifying native execution paths; the two comparisons answer different
questions. Cargo JSON selects the actual executable rather than a stale glob.
"""
import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys


def build(root, command, name):
    print(" ".join(command), flush=True)
    executable = None
    with subprocess.Popen(command, cwd=root, stdout=subprocess.PIPE, text=True,
                          encoding="utf-8", errors="replace") as process:
        for line in process.stdout:
            try:
                message = json.loads(line)
            except ValueError:
                print(line, end="", flush=True)
                continue
            if message.get("reason") == "compiler-message":
                print(message["message"].get("rendered", ""), end="", file=sys.stderr)
            if (message.get("reason") == "compiler-artifact"
                    and message["target"]["name"] == name and message.get("executable")):
                executable = Path(message["executable"])
        status = process.wait()
    if status:
        raise subprocess.CalledProcessError(status, command)
    if executable is None:
        raise RuntimeError(f"Cargo did not report an executable for {name}")
    return executable


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, default=Path("target/native-python-inputs"))
    args = parser.parse_args()
    root = Path(__file__).resolve().parents[1]
    output = args.output.resolve()
    output.mkdir(parents=True, exist_ok=True)
    suffix = ".exe" if os.name == "nt" else ""
    manifest = {"rustc": subprocess.check_output(["rustc", "--version"], text=True).strip(),
                "builds": {}}
    for label, features in (("before", ["--no-default-features", "--features", "mn"]),
                            ("after", [])):
        cli = build(root, ["cargo", "build", "--locked", "--release", "--bin", "Optive",
                           "--message-format=json", *features], "Optive")
        cli_copy = output / f"{label}-Optive{suffix}"
        shutil.copy2(cli, cli_copy)
        bench = build(root, ["cargo", "bench", "--locked", "--bench", "language_compare",
                             "--no-run", "--message-format=json", *features], "language_compare")
        bench_copy = output / f"{label}-bench{suffix}"
        shutil.copy2(bench, bench_copy)
        manifest["builds"][label] = {"cli": str(cli_copy), "bench": str(bench_copy),
                                      "features": features}
    (output / "builds.json").write_text(json.dumps(manifest, indent=2), encoding="utf-8")


if __name__ == "__main__":
    main()
