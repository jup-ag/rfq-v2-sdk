"""Proto-generation build hooks for the Jupiter RFQv2 SDK.

All other packaging metadata lives in ``pyproject.toml``; this file exists only to
regenerate the protobuf stubs at build time, and to depend on what they need.

The Python protobuf stubs (``src/rfq_sdk/protos/market_maker_pb2*.py``) are not
checked into git — see ``.gitignore``. They are produced from
``../protos/market_maker.proto`` and need to be generated before importing
the SDK.

Generation strategy:

* Editable installs (``pip install -e .``) and any build that can see the
  sibling ``../protos/`` directory: the :class:`BuildPy` command runs
  :func:`generate_protos.generate` automatically.
* Isolated PEP 517 builds (``pip install .`` from a fresh checkout): the
  parent ``../protos/`` directory is **not** copied into the build sandbox,
  so we skip generation and rely on the user running
  ``python scripts/generate_protos.py`` first.

Run the generator manually any time::

    python scripts/generate_protos.py
"""

import sys
from importlib.metadata import requires
from pathlib import Path

import setuptools
from setuptools import setup
from setuptools.command.build_py import build_py

# PEP 621 metadata (``[project]`` in pyproject.toml) needs setuptools >= 61.2.
# Older versions silently build a nameless, package-less 0.0.0 distribution
# instead of failing, so refuse rather than mis-install.
if tuple(int(p) for p in setuptools.__version__.split(".")[:2]) < (61, 2):
    raise SystemExit(
        f"setuptools>=61.2 is required to build this package "
        f"(found {setuptools.__version__}); run `pip install -U setuptools`."
    )


def _try_generate_protos() -> None:
    """Regenerate stubs in place when the proto file is reachable.

    For a clone of the repo (where ``../protos/market_maker.proto`` is a
    sibling directory) this regenerates the stubs every build. For an
    isolated PEP 517 build the parent directory is **not** copied into the
    build sandbox — in that case we leave whatever stubs are already present
    in ``src/rfq_sdk/protos/`` alone and let the import-time check in
    ``rfq_sdk/protos/__init__.py`` give the user a clear error.
    """
    here = Path(__file__).resolve().parent
    proto_file = here.parent / "protos" / "market_maker.proto"
    stubs_present = (here / "src" / "rfq_sdk" / "protos" / "market_maker_pb2.py").exists()

    if not proto_file.is_file():
        if not stubs_present:
            sys.stderr.write(
                "\n[setup.py] WARNING: protobuf stubs are not generated and the "
                "source proto file is not reachable from this build sandbox.\n"
                "           Run from a fresh clone:\n"
                "             python scripts/generate_protos.py\n"
                "             pip install .\n\n"
            )
        return

    sys.path.insert(0, str(here / "scripts"))
    try:
        from generate_protos import generate

        generate(here)
    finally:
        if str(here / "scripts") in sys.path:
            sys.path.remove(str(here / "scripts"))


class BuildPy(build_py):
    """``build_py`` step that regenerates the proto stubs first."""

    def run(self):
        _try_generate_protos()
        super().run()


setup(
    cmdclass={"build_py": BuildPy},
    # The stubs need the same grpcio and protobuf as the grpcio-tools that generate them. No fixed
    # version of these tools: none has wheels for both the oldest and the newest Python.
    install_requires=[
        need for need in requires("grpcio-tools") if need.startswith(("grpcio", "protobuf"))
    ],
)
