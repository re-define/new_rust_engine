"""Record and label Pico's live graph. Run at the repo root after a release build."""

import argparse
import math
import re
import subprocess
from itertools import groupby
from pathlib import Path

from pico_showcase import FPS, FRAMES, SECONDS, camera, stage, trace


def record(exe, assets, log, video, width, height, fps):
    args = [
        exe,
        "--scene",
        "afterlight",
        "--assets",
        assets,
        "--npcs",
        "1",
        "--camera",
        assets / "follow.json",
        "--hour",
        "20.65",
        "--rays",
        "hardware",
        "--width",
        str(width),
        "--height",
        str(height),
        "--record-video",
        video,
        "--seconds",
        str(SECONDS),
        "--fps",
        str(fps),
        "--validate-resources",
    ]
    print(f"Recording {video.name} ({width}x{height}, {fps} fps)", flush=True)
    with log.open("wb") as output:
        result = subprocess.run(
            args, check=False, stdout=output, stderr=subprocess.STDOUT
        )
    if result.returncode:
        raise RuntimeError(f"Recording failed, see {log}")


def validate(log, fps):
    text = log.read_text(encoding="utf8", errors="replace")
    if f"{fps * SECONDS} frames @ {fps} fps" not in text or "faults: 0" not in text:
        raise ValueError(f"Incomplete capture or failed resource checks in {log}")
    steps = trace(log)
    names = [name for name, _ in groupby(steps, lambda s: s["database"]) if name]
    if names != ["rest", "street", "rush", "street", "rest"]:
        raise ValueError(f"Unexpected databases {names}")
    for i, row in enumerate(steps):
        if row["pose"] != (i or None) or not row["grounded"]:
            raise ValueError(f"Lost tick or ground support at step {i + 1}")
        if i:
            start = steps[i - 1]["position"]
            end = [a + b for a, b in zip(start, row["accepted"], strict=True)]
            if math.dist(end, row["position"]) > 1e-5:
                raise ValueError(f"Mover receipt mismatch at step {i}")
        for q in row["rotations"]:
            if not abs(math.hypot(*q) - 1.0) < 1e-4:
                raise ValueError(f"Invalid joint rotation at step {i + 1}")
    recoil = next(
        (
            i
            for i, row in enumerate(steps)
            if any(a == "recoil" for a, *_ in row["layers"])
        ),
        None,
    )
    if not recoil or not steps[recoil - 1]["layers"]:
        raise ValueError("No active source before hit")
    guard = steps[recoil - 1]["layers"][-1]
    if guard[0] != "guard" or not 0 < guard[1] < 1:
        raise ValueError("Hit did not interrupt a live transition")
    if not any(
        a == "recoil" and captured for row in steps for a, _, captured in row["layers"]
    ):
        raise ValueError("No inertial capture")
    print(
        f"{log.name} validated, guard weight {guard[1]:.3f} at tick {steps[recoil - 1]['tick']}"
    )
    return steps


def action(row, previous):
    base = {"rest": "待机", "street": "步行", "rush": "冲刺"}
    if not row["layers"]:
        return base[row["database"]], None
    name, weight, _ = row["layers"][-1]
    if name == "recoil":
        return "受击打断", weight
    if name == "greet":
        return ("步行中挥手" if row["database"] == "street" else "站立挥手"), weight
    if len(row["layers"]) > 1 and row["layers"][-2][0] == "greet":
        return "抬臂防护", weight
    if (
        previous["layers"]
        and previous["layers"][-1][0] == name
        and previous["layers"][-1][1] > weight
    ):
        return "恢复步行", weight
    return "恢复防护", weight


HEADER = """[Script Info]
ScriptType: v4.00+
PlayResX: 1920
PlayResY: 1080
ScaledBorderAndShadow: yes

[V4+ Styles]
Format: Name,Fontname,Fontsize,PrimaryColour,SecondaryColour,OutlineColour,BackColour,Bold,Italic,Underline,StrikeOut,ScaleX,ScaleY,Spacing,Angle,BorderStyle,Outline,Shadow,Alignment,MarginL,MarginR,MarginV,Encoding
Style: Text,Microsoft YaHei,49,&H00FCFAF6,&H0,&H0,&H0,-1,0,0,0,100,100,0,0,1,0,0,7,0,0,0,1
Style: Mono,Consolas,27,&H00F6E4D4,&H0,&H0,&H0,0,0,0,0,100,100,0,0,1,0,0,7,0,0,0,1

[Events]
Format: Layer,Start,End,Style,Name,MarginL,MarginR,MarginV,Effect,Text
"""


def stamp(frame):
    # Boundaries are quantized down, so the label is active at the frame PTS.
    whole, frac = divmod(frame * 100 // FPS, 100)
    return f"0:00:{whole:02d}.{frac:02d}"


def subtitles(steps, path):
    lines = [HEADER]

    def put(start, end, style, x, y, text, layer=1):
        lines.append(
            f"Dialogue: {layer},{stamp(start)},{stamp(end)},{style},,0,0,0,,"
            + rf"{{\pos({x},{y})}}"
            + text
            + "\n"
        )

    put(
        0,
        FRAMES,
        "Text",
        58,
        56,
        r"{\1c&H170E07&\alpha&H21&\p1}m 0 0 l 464 0 464 174 0 174",
        0,
    )
    put(0, FRAMES, "Text", 58, 56, r"{\1c&HDCF56B&\p1}m 0 0 l 5 0 5 174 0 174")
    put(
        0,
        FRAMES,
        "Mono",
        88,
        75,
        r"{\b1\fs24\fsp1\1c&HDCF56B&}PICO   /   MOTION MATCHING",
    )
    for f, step in enumerate(steps):
        # The first display snaps to pose 1. Subsequent 60 Hz frames display
        # the preceding simulation endpoint at alpha=0. STEP is the tick id.
        row = steps[max(f, 1)]
        label, weight = action(row, steps[max(f - 1, 1)])
        speed = math.hypot(*row["velocity"])
        status = (
            f"{row['database'].upper():<6}   {speed:4.2f} m/s   STEP {step['tick']:04d}"
        )
        put(f, f + 1, "Text", 86, 105, label)
        put(f, f + 1, "Mono", 88, 180, status)
        if weight is not None:
            put(
                f, f + 1, "Mono", 490, 120, r"{\an9\fs33\1c&HDCF56B&}" + f"{weight:.0%}"
            )
    groups = groupby(
        range(FRAMES), lambda f: action(steps[max(f, 1)], steps[max(f - 1, 1)])[0]
    )
    if any(len(list(indices)) < FPS // 6 for _, indices in groups):
        raise ValueError("A caption flickers for less than 1/6 second")
    path.write_text("".join(lines), encoding="utf8")


def annotate(ffmpeg, work, raw, output):
    subprocess.run(
        [
            ffmpeg,
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-i",
            raw.resolve(),
            "-vf",
            "ass=labels.ass",
            "-c:v",
            "libx264",
            "-crf",
            "15",
            "-preset",
            "fast",
            "-pix_fmt",
            "yuv420p",
            "-movflags",
            "+faststart",
            output.resolve(),
        ],
        cwd=work,
        check=True,
    )
    check = subprocess.run(
        [
            ffmpeg,
            "-hide_banner",
            "-loglevel",
            "error",
            "-xerror",
            "-i",
            output,
            "-progress",
            "pipe:1",
            "-f",
            "null",
            "-",
        ],
        check=True,
        capture_output=True,
        text=True,
    )
    counts = re.findall(r"^frame=(\d+)$", check.stdout, re.MULTILINE)
    if not counts or int(counts[-1]) != FRAMES:
        raise ValueError("Incomplete encoded output")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--assets", type=Path, default=Path("assets"))
    parser.add_argument("--work", type=Path, default=Path("target/pico-showcase"))
    parser.add_argument(
        "--exe", type=Path, default=Path("target/release/citadel-studio.exe")
    )
    parser.add_argument("--ffmpeg", default="ffmpeg")
    parser.add_argument("--output", type=Path, default=Path("captures"))
    parser.add_argument(
        "--labels-only",
        action="store_true",
        help="Reuse the two capture logs and clean video",
    )
    opts = parser.parse_args()
    work = opts.work
    assets = work / "assets"
    scout = work / "scout.log"
    final = work / "capture.log"
    raw = opts.output / "Pico-Showcase-Clean.mp4"
    output = opts.output / "Pico-Showcase.mp4"
    if not opts.labels_only:
        opts.output.mkdir(exist_ok=True, parents=True)
        stage(opts.assets, assets)
        record(opts.exe, assets, scout, work / "scout.mp4", 832, 468, 30)
    first = validate(scout, 30)
    if not opts.labels_only:
        camera([s["position"] for s in first], assets / "follow.json")
        record(opts.exe, assets, final, raw, 1920, 1080, FPS)
    second = validate(final, FPS)
    for a, b in zip(first, second, strict=True):
        if a != b:
            raise ValueError(
                f"Capture divergence at step {a['tick']}: {[k for k in a if a[k] != b[k]]}"
            )
    subtitles(second, work / "labels.ass")
    annotate(opts.ffmpeg, work, raw, output)
    print(f"{FRAMES} matching steps, {output} decoded successfully.")


if __name__ == "__main__":
    main()
