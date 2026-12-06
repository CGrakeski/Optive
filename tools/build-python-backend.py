"""Build a backend for this CPython and install it next to the selected Optive profile."""
import argparse
import os
from pathlib import Path
import shutil
import subprocess
import sys
import sysconfig


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--release", action="store_true")
    parser.add_argument("--output", type=Path)
    args = parser.parse_args()
    if sys.implementation.name != "cpython" or not (3, 12) <= sys.version_info[:2] <= (3, 15):
        parser.error("use CPython 3.12 through 3.15")
    if sysconfig.get_config_var("Py_GIL_DISABLED") or sysconfig.get_config_var("Py_DEBUG"):
        parser.error("use a regular, GIL-enabled CPython build")
    root = Path(__file__).resolve().parents[1]
    env = dict(os.environ, PYO3_PYTHON=sys.executable, CARGO_INCREMENTAL="0")
    command = ["cargo", "build", "--locked", "-p", "optive-python", "--lib"]
    if args.release:
        command.append("--release")
    subprocess.run(command, cwd=root, env=env, check=True)
    target = Path(env.get("CARGO_TARGET_DIR", root / "target"))
    if not target.is_absolute():
        target = root / target
    profile = target / ("release" if args.release else "debug")
    filename = "_optive.dll" if os.name == "nt" else "lib_optive.dylib" if sys.platform == "darwin" else "lib_optive.so"
    destination = args.output or profile / "python" / f"cp3{sys.version_info.minor}"
    destination.mkdir(parents=True, exist_ok=True)
    result = destination / filename
    shutil.copy2(profile / filename, result)
    print(result)


if __name__ == "__main__":
    main()
