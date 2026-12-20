"""Run inside Blender 5.3.1:
blender.exe -b --factory-startup --disable-autoexec --python-exit-code 1 -P scenes/kovir/blender/build.py -- --blend captures/kovir/Kovir.blend
"""

import argparse
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[2]
sys.path.insert(0, str(HERE))

import architecture
import characters
import nature
import surfaces
import world
from catalog import Catalog


def main():
    p = argparse.ArgumentParser()
    p.add_argument("--output", type=Path, default=ROOT / "assets/kovir")
    p.add_argument("--skip-maps", action="store_true")
    p.add_argument("--blend", type=Path)
    args = p.parse_args(sys.argv[sys.argv.index("--") + 1 :] if "--" in sys.argv else [])
    folder = args.output.resolve()
    lib = Catalog(folder)
    if not args.skip_maps:
        surfaces.bake_maps(folder / "maps")
    nature.build(lib)
    architecture.build(lib)
    characters.build(lib)
    world.build(lib)
    lib.export()
    if args.blend:
        lib.save_source(args.blend.resolve())


if __name__ == "__main__":
    main()
