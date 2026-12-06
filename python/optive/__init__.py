"""Native, bidirectional Optive interoperability."""
from importlib import import_module
from importlib.machinery import ExtensionFileLoader
from importlib.util import spec_from_loader, module_from_spec
from pathlib import Path
import os
import sys

try:
    _native = import_module("optive._optive")
except ModuleNotFoundError as error:
    if error.name != "optive._optive":
        raise
    _root = Path(__file__).resolve().parents[2]
    _filename = "_optive.dll" if os.name == "nt" else "lib_optive.dylib" if sys.platform == "darwin" else "lib_optive.so"
    _candidates = [Path(os.environ["OPTIVE_PYTHON_BACKEND"])] if "OPTIVE_PYTHON_BACKEND" in os.environ else [_root / "target" / mode / _filename for mode in ("debug", "release")]
    _path = next((p for p in _candidates if p.is_file()), None)
    if _path is None:
        raise ImportError("Optive native backend is missing; run cargo build -p optive-python or install an Optive wheel") from None
    _loader = ExtensionFileLoader("optive._optive", str(_path))
    _spec = spec_from_loader("optive._optive", _loader)
    _native = module_from_spec(_spec)
    sys.modules["optive._optive"] = _native
    _loader.exec_module(_native)

Engine = _native.Engine
Object = _native.Object
OptiveError = _native.OptiveError
collect = _native.collect
current_engine = _native.current_engine
__all__ = ["Engine", "Object", "OptiveError", "collect", "current_engine"]
