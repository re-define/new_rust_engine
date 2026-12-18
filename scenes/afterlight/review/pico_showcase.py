"""Build a stand-alone fixed-step Pico performance and tracking camera."""

import argparse
import json
import math
import struct
from pathlib import Path

from pico_preview import gesture, locomotion, prepare, rotation, save

FPS, SECONDS = 60, 11
FRAMES = FPS * SECONDS
SPEED, PERIOD = 2.35, 17
SIDES = ((1, "_l"), (-1, "_r"))
HIP, SHIN = 0.65, 0.292
LAND = 0.32


def load(path):
    return json.loads(path.read_text(encoding="utf8"))


def foot(t, side, span):
    """Short stance at minus root velocity, then a cubic return in the air."""
    phase = (t + (0.5 if side < 0 else 0)) % 1
    swing = max(0, (phase - LAND) / (1 - LAND))
    y = HIP - SHIN * 2 + 0.187 * math.sin(math.pi * swing) ** 2
    z = span * (LAND * 0.5 - phase + swing * swing * (3 - 2 * swing))
    return side * 0.112, y, z


def run_pose(t, fps, bones):
    span = SPEED * PERIOD / fps
    phase = math.tau * (t - LAND * 0.5)
    height = -0.079 - 0.032 * math.cos(2 * phase)
    turns = {
        "spine": rotation(0.21 - 0.04 * math.cos(phase * 2), 0.18 * math.cos(phase)),
        "head": rotation(-0.16, -0.12 * math.cos(phase)),
    }
    row = []
    for ahead in (0.2, 0.4, 0.6):
        row.extend((0, ahead * SPEED, 0, 1))
    for side, suffix in SIDES:
        pos = foot(t, side, span)
        row.extend(pos)
        drop = HIP + height - pos[1]
        reach = math.hypot(drop, pos[2]) / (2 * SHIN)
        if reach > 1:
            raise ValueError(f"Run exceeds leg reach at phase {t}, ratio {reach}")
        knee = 2 * math.acos(reach)
        thigh = math.atan2(-pos[2], drop) - 0.5 * knee
        counter = side * math.cos(math.tau * t)
        for joint, x in (
            ("thigh", thigh),
            ("calf", knee),
            ("foot", -knee - thigh),
            ("upperarm", 0.31 + 0.69 * counter),
            ("lowerarm", -1.12 + 0.31 * counter),
            ("hand", -0.13),
        ):
            turns[joint + suffix] = rotation(x)
    for side, _ in SIDES:
        before = foot(t - 0.5 / PERIOD, side, span)
        after = foot(t + 0.5 / PERIOD, side, span)
        row.extend((b - a) * fps for a, b in zip(before, after))
    row.extend((0, 0, height, 0))
    for bone in bones:
        row.extend(turns.get(bone, rotation()))
    return struct.pack(f"<{len(row)}f", *row)


def action(name):
    return {
        "mask": name,
        "blend_in_s": 0.38,
        "blend_out_s": 0.44,
        "blend": {
            "curve": "ease_out" if name == "recoil" else "smooth",
            "method": "inertial" if name == "recoil" else "live",
        },
        "graph": {
            "root": "clip",
            "nodes": [
                {
                    "id": "clip",
                    "op": "sequence",
                    "clip": "signals/" + name,
                    "loop_mode": "force_non_loop",
                }
            ],
        },
    }


def stage(assets, output):
    target, manifest, names = prepare(assets, output)
    library = target / "signals"
    clips = load(library / "bank.json")
    frames = PERIOD * 8
    with (library / "poses.bin").open("ab") as data:
        for i in range(frames):
            data.write(run_pose(i / PERIOD, manifest["fps"], manifest["bones"]))
    clips["clips"].append({"name": "run", "frames": frames, "looped": True})
    save(library / "bank.json", clips)
    search = load(target / "pose-search.json")
    search["databases"].append({"name": "rush", "clips": ["signals/run"]})
    save(target / "pose-search.json", search)
    stack = {
        "id": "body",
        "op": "blend_stack",
        "base": "base",
        "actions": {n: action(n) for n in names},
    }
    save(
        target / "pose-graphs/evaluation.json",
        {
            "root": "body",
            "nodes": [*locomotion(), stack],
            "masks": {n: {"bones": dict.fromkeys(gesture(n, 0), 1)} for n in names},
        },
    )
    script = {
        "start": 0.046,
        "speeds": [1, SPEED],
        "pace": [[43, "walk"], [355, "run"], [457, "walk"], [535, "rest"]],
        "cues": [
            [91, {"op": "push", "action": "greet"}],
            [187, {"op": "transition", "action": "guard", "seconds": 0.68}],
            [207, {"op": "transition", "action": "recoil", "seconds": 0.16}],
            [242, {"op": "transition", "action": "guard", "seconds": 0.36}],
            [291, {"op": "stop"}],
            [565, {"op": "push", "action": "greet"}],
            [621, {"op": "stop"}],
        ],
        "trace_steps": FRAMES,
    }
    save(target / "review.json", script)
    # Initial dolly path for a scout run. The final path uses measured positions.
    route = load(output / "afterlight/district.json")["walks"][0]
    x, y, z = route["a"]
    start = script["start"] * (y - route["b"][1]) - y
    pace = {"rest": 0, "walk": 1, "run": SPEED}
    points = []
    speed = 0
    for f in range(FRAMES):
        for tick, name in script["pace"]:
            if tick == f + 1:
                speed = pace[name]
        points.append((x, z, start))
        start += speed / FPS
    camera(points, output / "follow.json")


def camera(points, path):
    keys = []
    for f in [*range(0, FRAMES - 1, 15), FRAMES - 1]:
        u = f / (FRAMES - 1)
        x, y, _ = points[f]
        # Filter only the camera path. The world and the skeleton use actual poses.
        z = sum(points[min(FRAMES - 1, max(0, f + i))][2] for i in range(-10, 11)) / 21
        arc = math.exp(-(((u - 0.64) / 0.142) ** 2))
        dx = 0.71 * math.cos(u * math.pi) - 1.03 * arc
        distance = math.sqrt((2.21 + 0.10 * arc) ** 2 - dx**2)
        lift = 0.91 + 0.10 * math.cos(u * math.tau)
        keys.append(
            {
                "t": u,
                "eye": [x + dx, y + lift, z + distance],
                "target": [x, y + 0.772, z],
            }
        )
    save(
        path,
        {
            "tour_seconds": SECONDS,
            "fly_speed": 2,
            "fov_y_degrees": 52,
            "near": 0.065,
            "keys": keys,
        },
    )


def trace(path):
    lines = path.read_text(encoding="utf8", errors="replace").splitlines()
    data = [json.loads(line[5:]) for line in lines if line.startswith("PICO ")]
    if [s["tick"] for s in data] != list(range(1, FRAMES + 1)):
        raise ValueError(f"Expected {FRAMES} distinct steps in order, read {len(data)}")
    return data


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--assets", type=Path, default=Path("assets"))
    parser.add_argument(
        "--output", type=Path, default=Path("target/pico-showcase/assets")
    )
    parser.add_argument(
        "--track", type=Path, help="Use measured positions from a 60 fps log"
    )
    opts = parser.parse_args()
    if opts.track:
        camera([s["position"] for s in trace(opts.track)], opts.output / "follow.json")
    else:
        stage(opts.assets, opts.output)
