"""Capture matched Afterlight footage and build an offline comparison player."""

import argparse
import json
import re
import subprocess
from pathlib import Path

from build import HERE, MEASUREMENTS, ROOT, read_rows

MODES = {
    "taa": ("TAA", "", "--aa taa"),
    "q": ("DLSS Quality", "DlssSuperResolution Quality", "--aa dlss"),
    "rr": ("RR Quality", "DlssRayReconstruction Quality", "--aa dlss --denoise rr"),
    "dlaa": ("DLAA", "Dlaa Native", "--aa dlaa"),
    "rrnat": ("RR Native", "DlssRayReconstruction Native", "--denoise rr"),
}
KEYS = [0, 50, 100, 150, 200, 250, 299]


def verify(folder, name):
    log = (folder / f"{name}.log").read_text(encoding="utf-8", errors="replace")
    provider = re.findall(
        r"^\[Reconstruction\] (.+?) \d+x\d+ -> 1920x1080", log, re.MULTILINE
    )
    expected = MODES[name][1]
    if (
        provider != ([expected] if expected else [])
        or "unavailable, using native" in log
        or "evaluation failed" in log
        or "300 frames @ 30 fps" not in log
        or "10.000000 s, 600 fixed steps" not in log
    ):
        raise ValueError(f"Unexpected provider or incomplete recording. See {name}.log")
    files = [folder / f"{name}.mp4"]
    files.extend(folder / name / f"shot_{frame:04}.png" for frame in KEYS)
    for path in files:
        if not path.is_file() or not path.stat().st_size:
            raise FileNotFoundError(path)


def capture(folder, studio):
    common = [
        studio.resolve(),
        "--scene",
        "afterlight",
        "--camera",
        HERE.parent / "cameras/market.json",
        "--npcs",
        "48",
        "--width",
        "1920",
        "--height",
        "1080",
        "--hour",
        "20.65",
        "--particles",
        "off",
        "--exposure",
        "fixed",
        "0",
        "--seconds",
        "10",
        "--fps",
        "30",
    ]
    for name in MODES:
        if any((folder / (name + suffix)).exists() for suffix in ("", ".mp4", ".log")):
            raise FileExistsError("Choose a new directory for recording.")
    for name, (label, _, flags) in MODES.items():
        print(f"Recording {label}", flush=True)
        args = [
            *common,
            *flags.split(),
            "--record-video",
            folder / f"{name}.mp4",
            "--keyframes-dir",
            folder / name,
        ]
        with (folder / f"{name}.log").open("xb") as log:
            subprocess.run(
                args, cwd=ROOT, stdout=log, stderr=subprocess.STDOUT, check=True
            )
        verify(folder, name)


def build(folder):
    data = {
        row["backend"]: row for row in read_rows(MEASUREMENTS / "reconstruction.csv")
    }
    modes = {}
    for name, (label, _, flags) in MODES.items():
        verify(folder, name)
        row = data[label]
        modes[name] = {
            "label": label,
            "flags": flags,
            "input": row["input"],
            "ms": row["wall_mean_ms"],
            "severe": row["1080p_steady_motion_gt22"],
        }
    page = (HERE / "reconstruction.html").read_text(encoding="utf-8")
    for file in ("review.css", "reconstruction.js"):
        page = page.replace(
            "{{" + file + "}}", (HERE / file).read_text(encoding="utf-8")
        )
    payload = json.dumps({"modes": modes, "keys": KEYS}, allow_nan=False)
    page = page.replace("{{data}}", payload.replace("<", r"\u003c"))
    path = folder / "Compare.html"
    path.write_text(page, encoding="utf-8")
    print(path)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--output", type=Path, default=ROOT / "target/afterlight-reconstruction"
    )
    parser.add_argument(
        "--studio", type=Path, default=ROOT / "target/release/citadel-studio.exe"
    )
    parser.add_argument(
        "--capture", action="store_true", help="Record the five modes first"
    )
    opt = parser.parse_args()
    destination = opt.output.resolve()
    destination.mkdir(parents=True, exist_ok=True)
    if opt.capture:
        capture(destination, opt.studio)
    build(destination)
