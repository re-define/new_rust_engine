"""Run inside Blender with --background --factory-startup --python build.py."""

import argparse
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[2]
sys.path.insert(0, str(HERE))
import architecture
import astrolabe
import conservatory
import district
import festival
import frontage
import garden
import izakaya
import lagoon
import longmen
import market
import motors
import parcel
import signage
import skyline
import streets
import surfaces
import transit
from catalog import Catalog


def main():
    p = argparse.ArgumentParser()
    p.add_argument("--output", type=Path, default=ROOT / "assets/afterlight")
    p.add_argument("--skip-maps", action="store_true")
    p.add_argument("--blend", type=Path)
    args = p.parse_args(sys.argv[sys.argv.index("--") + 1 :] if "--" in sys.argv else [])
    folder = args.output.resolve()
    lib = Catalog(folder)
    if not args.skip_maps:
        surfaces.bake_maps(folder / "maps")
    garden.build(lib)
    lagoon.build(lib)
    festival.build(lib)
    streets.build(lib)
    architecture.build(lib)
    astrolabe.build(lib)
    conservatory.build(lib)
    transit.build(lib)
    motors.build(lib)
    skyline.build(lib)
    frontage.build(lib)
    izakaya.build(lib)
    signage.build(lib)
    market.build(lib)
    longmen.build(lib)
    district.build(lib)
    parcel.build(lib)
    lib.export()
    if args.blend:
        lib.save_source(args.blend.resolve())


if __name__ == "__main__":
    main()
