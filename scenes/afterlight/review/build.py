"""Bundle local Studio captures and measurements into a file:// review page."""

import argparse
import csv
import json
import math
import subprocess
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[2]
MEASUREMENTS = ROOT / "docs/measurements"
SHOTS = (
    ("市场入口", 0),
    ("汐见食堂", 0.17),
    ("高空俯视", 0.5058),
    ("龙形天线", 0.657),
    ("公园上空", 0.716),
    ("锦鲤灯", 0.77),
    ("水上花园", 0.89),
)
COLUMNS = (
    "frame",
    "hlod_switches",
    "representation_changes",
    "simplified_changes",
    "overlap_rows",
    "max_visible_error_px",
    "luma",
    "dark_pct",
    "cold_aggregates",
    "bounds_within_320m",
    "clipped",
    "logical_static",
    "eye_y",
)


def render(folder, studio):
    if any(
        (folder / path).exists() for path in ("Afterlight.mp4", "film.csv", "shadows")
    ):
        raise FileExistsError("Choose a new output directory to record a fresh tour.")
    common = [
        studio.resolve(),
        "--scene",
        "afterlight",
        "--npcs",
        "48",
        "--width",
        "1920",
        "--height",
        "1080",
    ]
    for mode in ("mega", "vsm"):
        args = [
            *common,
            "--shadows",
            mode,
            "--hour",
            "15.6",
            "--shots",
            folder / "shadows" / mode,
        ]
        for _, t in SHOTS:
            args.extend(["--at", str(t)])
        subprocess.run(args, cwd=ROOT, check=True)
    subprocess.run(
        [
            *common,
            "--shadows",
            "auto",
            "--hour",
            "20.65",
            "--seconds",
            "100",
            "--fps",
            "30",
            "--record-video",
            folder / "Afterlight.mp4",
            "--stream-report",
            folder / "film.csv",
        ],
        cwd=ROOT,
        check=True,
    )


def read_rows(path):
    with path.open(encoding="utf-8-sig", newline="") as f:
        return list(csv.DictReader(f))


def trace(path):
    rows = read_rows(path)
    if len(rows) != 3000:
        raise ValueError("Expected the full 100 s / 30 FPS Afterlight tour.")
    result = []
    for i, row in enumerate(rows):
        if (
            int(row["video_frame"]) != i
            or int(row["frame"]) != int(rows[0]["frame"]) + i
            or not math.isclose(float(row["pts_s"]), i / 30, abs_tol=1e-6)
        ):
            raise ValueError(f"Video time mismatch at frame {i}")
        result.append(
            [float(row[k]) if "." in row[k] else int(row[k]) for k in COLUMNS]
        )
    return result


def build(folder):
    media = [folder / "Afterlight.mp4"] + [
        folder / "shadows" / mode / f"shot_{i:02}.png"
        for i in range(len(SHOTS))
        for mode in ("mega", "vsm")
    ]
    for f in media:
        if not f.is_file() or f.stat().st_size == 0:
            raise FileNotFoundError(f)
    data = {
        "columns": COLUMNS,
        "frames": trace(folder / "film.csv"),
        "shots": SHOTS,
        "culling": read_rows(MEASUREMENTS / "afterlight-culling.csv")
        if (MEASUREMENTS / "afterlight-culling.csv").is_file()
        else [],
        "layers": read_rows(MEASUREMENTS / "afterlight-layers.csv")
        if (MEASUREMENTS / "afterlight-layers.csv").is_file()
        else [],
    }
    page = (HERE / "index.html").read_text(encoding="utf8")
    for key in ("review.css", "player.js"):
        page = page.replace("{{" + key + "}}", (HERE / key).read_text(encoding="utf8"))
    text = json.dumps(data, ensure_ascii=False, separators=(",", ":"), allow_nan=False)
    page = page.replace("{{data}}", text.replace("<", r"\u003c"))
    path = folder / "Review.html"
    path.write_text(page, encoding="utf-8")
    print(path)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--output", type=Path, default=ROOT / "target/afterlight-review"
    )
    parser.add_argument(
        "--studio", type=Path, default=ROOT / "target/release/citadel-studio.exe"
    )
    parser.add_argument(
        "--capture", action="store_true", help="Render video and shadow pairs first"
    )
    opt = parser.parse_args()
    destination = opt.output.resolve()
    destination.mkdir(parents=True, exist_ok=True)
    if opt.capture:
        render(destination, opt.studio)
    build(destination)
