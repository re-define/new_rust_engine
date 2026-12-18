"""Prepare a standalone Afterlight animation preview. Run at the repo root.
Only the staged motion bank is changed. Pico uses local glTF Y-up rotations.
"""

import argparse
import json
import math
import shutil
import struct
from pathlib import Path


def rotation(x=0, y=0, z=0):
    """Compose Rz Ry Rx about the joint's local hinge axes."""
    a, b, c = [math.sin(v / 2) for v in (x, y, z)]
    u, v, w = [math.cos(v / 2) for v in (x, y, z)]
    return (
        a * v * w - u * b * c,
        u * b * w + a * v * c,
        u * v * c - a * b * w,
        u * v * w + a * b * c,
    )


def gesture(name, t):
    wave = math.sin(2 * math.pi * 1.8 * t)
    pulse = math.exp(-4 * t)
    if name == "greet":
        return {
            "spine": rotation(0.04, -0.17, -0.055),
            "head": rotation(-0.07 + 0.035 * wave, 0.3, 0.12),
            "upperarm_l": rotation(-0.26, 0.12, 1.28 + 0.07 * wave),
            "lowerarm_l": rotation(-0.39, 0.04, 1.64 + 0.27 * wave),
            "hand_l": rotation(-0.08, -0.2, 0.23 * wave),
        }
    if name == "recoil":
        return {
            "spine": rotation(-0.22 - 0.28 * pulse, -0.19, 0.21),
            "head": rotation(-0.1 - 0.2 * pulse, 0.25, -0.12),
            **arms(-0.21 - 0.18 * pulse, -0.61, 1.07 + 0.24 * pulse),
        }
    return {
        "spine": rotation(0.24, 0.18, -0.07),
        "head": rotation(0.09, -0.14, 0.1),
        **arms(-0.92, -1.6, 0.16),
    }


def arms(shoulder, elbow, spread):
    result = {}
    for sign, side in [(1, "_l"), (-1, "_r")]:
        result["upperarm" + side] = rotation(shoulder, -0.18 * sign, spread * sign)
        result["lowerarm" + side] = rotation(elbow, -0.1 * sign)
        result["hand" + side] = rotation(-0.19)
    return result


def save(path, doc):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(doc, indent=2) + "\n", encoding="utf8")


def prepare(assets, output):
    source = assets / "afterlight/dispatch"
    target = output / "afterlight/dispatch"
    if (
        assets.resolve() in (output.resolve(), *output.resolve().parents)
        or target.resolve() == source.resolve()
        or source.resolve() in target.resolve().parents
    ):
        raise ValueError("Choose a separate staged asset directory")
    if not output.exists():
        shutil.copytree(assets, output)
    if not (target / "poses.bin").is_file():
        raise ValueError("Choose a fresh path or an existing staged asset copy")
    # A new directory for the action library keeps the locomotion bytes intact.
    manifest = json.loads((source / "bank.json").read_text(encoding="utf8"))
    lib = target / "signals"
    lib.mkdir(parents=True, exist_ok=True)
    names = ["greet", "guard", "recoil"]
    fps = manifest["fps"]
    count = 3 * fps
    with (lib / "poses.bin").open("wb") as stream:
        for name in names:
            for i in range(count):
                q = gesture(name, i / fps)
                row = [0.0] * 28
                for bone in manifest["bones"]:
                    row.extend(q.get(bone, rotation()))
                stream.write(struct.pack(f"<{len(row)}f", *row))
    save(
        lib / "bank.json",
        {**manifest, "clips": [{"name": n, "frames": count} for n in names]},
    )
    manifest["libraries"] = [{"namespace": "signals", "path": "signals"}]
    save(target / "bank.json", manifest)
    save(
        target / "pose-search.json",
        {
            "channels": [
                {"feature": {"kind": "speed"}, "weight": 3},
                {
                    "feature": {"kind": "trajectory_position", "time_s": 0.4},
                    "weight": 3,
                },
                {"feature": {"kind": "foot_position", "side": "left"}, "weight": 0.5},
                {"feature": {"kind": "foot_position", "side": "right"}, "weight": 0.5},
            ],
            "databases": [
                {"name": "rest", "clips": ["idle_*"]},
                {"name": "street", "clips": ["walk_*"]},
            ],
        },
    )
    return target, manifest, names


def locomotion():
    return [
        {"id": "stride", "op": "motion_match", "footsteps": ["foot_r", "foot_l"]},
        {"id": "smooth", "op": "inertialize", "input": "stride"},
        {"id": "base", "op": "foot_ik", "input": "smooth"},
    ]


def stage(assets, output):
    if (output / "afterlight/dispatch/review.json").exists():
        raise ValueError(
            "Choose a preview directory separate from the performance demo"
        )
    target, _, names = prepare(assets, output)
    nodes = locomotion()
    masks = {}
    for name in names:
        masks[name] = {"bones": dict.fromkeys(gesture(name, 0), 1)}
        nodes.extend(
            [
                {
                    "id": name,
                    "op": "sequence",
                    "clip": "signals/" + name,
                    "loop_mode": "force_non_loop",
                },
                {
                    "id": name + "_mix",
                    "op": "blend",
                    "a": "base",
                    "b": name,
                    "weight": 1,
                    "mask": name,
                },
            ]
        )
    states = [
        ("walk", "base"),
        ("hello", "greet_mix"),
        ("raise", "guard_mix"),
        ("hit", "recoil_mix"),
        ("defend", "guard_mix"),
        ("recover", "base"),
    ]
    cuts = [
        (1.0, 0.42, "smooth"),
        (1.85, 0.53, "smoother"),
        (0.29, 0.13, "ease_out"),
        (0.48, 0.36, "smooth"),
        (1.13, 0.58, "smoother"),
    ]
    nodes.append(
        {
            "id": "actions",
            "op": "state_machine",
            "entry": "walk",
            "states": [{"name": s, "input": p} for s, p in states],
            "transitions": [
                {
                    "from": states[i][0],
                    "to": states[i + 1][0],
                    "when": {"after": delay},
                    "blend_s": duration,
                    "curve": curve,
                }
                for i, (delay, duration, curve) in enumerate(cuts)
            ],
        }
    )
    save(
        target / "pose-graphs/evaluation.json",
        {"root": "actions", "masks": masks, "nodes": nodes},
    )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--assets", type=Path, default=Path("assets"))
    parser.add_argument(
        "--output", type=Path, default=Path("target/pico-preview/assets")
    )
    opts = parser.parse_args()
    stage(opts.assets, opts.output)
