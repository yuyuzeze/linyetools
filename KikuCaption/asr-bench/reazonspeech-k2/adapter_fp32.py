"""fp32 variant of adapter.py (official precision="fp32", the package default)."""
import importlib.util
import pathlib

_spec = importlib.util.spec_from_file_location(
    "reazon_k2_adapter_int8", pathlib.Path(__file__).resolve().parent / "adapter.py")
_mod = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(_mod)


class Adapter(_mod.Adapter):
    precision = "fp32"
