"""Exercise both hosts using the current CPython and the built native backend."""
import argparse
import os
from pathlib import Path
import subprocess
import sys
import tempfile


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--profile", choices=("debug","release"), default="debug")
    parser.add_argument("--python-package",type=Path,help="installed package directory to test instead of source python/")
    args=parser.parse_args()
    root=Path(__file__).resolve().parents[1]
    target=Path(os.environ.get("CARGO_TARGET_DIR", root / "target"))
    if not target.is_absolute():
        target=root / target
    executable=target / args.profile / ("Optive.exe" if os.name=="nt" else "Optive")
    filename="_optive.dll" if os.name=="nt" else "lib_optive.dylib" if sys.platform=="darwin" else "lib_optive.so"
    backend=target / args.profile / "python" / "abi3" / filename
    if not backend.is_file():
        backend=target / args.profile / filename
    env=dict(os.environ, OPTIVE_PYTHON=sys.executable, OPTIVE_PYTHON_BACKEND=str(backend), PYTHONPATH=str((args.python_package or root / "python").resolve()))
    subprocess.run([sys.executable,"-m","unittest","discover","-s","tests/python","-v"],cwd=root,env=env,check=True,timeout=180)
    source='let f = std.language.Python.from("functools")\nfunc add(a,b) { a+b }\nprint(f.reduce(add,[1,2,3],0))'
    result=subprocess.run([str(executable),"-c",source],cwd=root,env=env,check=True,text=True,capture_output=True,timeout=30)
    assert result.stdout.strip()=="6", result
    # A real script discovers a user Python library beside it. Exercise saved
    # callbacks and foreign threads with the standalone CLI as the true host.
    with tempfile.TemporaryDirectory(prefix="python-bridge-",dir=target) as temporary:
        directory=Path(temporary)
        helper=(root / "tests/python/hooks.py").read_text(encoding="utf-8")
        helper+='\nimport gc\ndef bounce(callback, n):\n    gc.collect()\n    return callback(n)\n'
        (directory / "optive_bridge_fixture.py").write_text(helper,encoding="utf-8")
        script=directory / "main.tive"
        script.write_text('''let hooks = std.language.Python.from("optive_bridge_fixture")
func add(a,b) { a+b }
hooks.retain(add)
print(hooks.on_thread(hooks.saved,20,22))
func bounce(n) { if (n == 0) { 42 } else { hooks.bounce(bounce,n-1) } }
print(bounce(24))
''',encoding="utf-8")
        result=subprocess.run([str(executable),str(script)],cwd=root,env=env,
                              check=True,text=True,capture_output=True,timeout=45)
        assert result.stdout.strip().splitlines()==["42","42"],result
    for flag in ("--no-ffi","--no-network","--sandbox"):
        denied=subprocess.run([str(executable),"-c",source,flag],cwd=root,env=env,text=True,capture_output=True,timeout=30)
        assert denied.returncode != 0, (flag,denied)
        assert "FFI disabled" in denied.stderr or "requires unrestricted" in denied.stderr, (flag,denied.stderr)
    print("Python-host and Optive-host checks passed")


if __name__=="__main__": main()
