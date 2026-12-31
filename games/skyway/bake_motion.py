"""Bake the Y-up Dispatch rig's in-place Skyway clips. Python 3.10+, no DCC or runtime script."""

import argparse
import json
from itertools import pairwise
from math import acos, atan2, cos, hypot, radians, sin, tau
from pathlib import Path
from struct import pack

FPS = 30
SIDES = ((1, "_l"), (-1, "_r"))
BONES = ["pelvis", "spine", "head"]
for group in [("thigh", "calf", "foot"), ("upperarm", "lowerarm", "hand")]:
    BONES.extend(joint + side for _, side in SIDES for joint in group)
HIP, LINK, ANKLE = 0.650, 0.292, 0.066  # metres, matching dispatch.glb
# At the maximum playback rate a stride covers 7.5 metres per game second.
RUN_FRAMES = 22
STRIDE = 7.5 * RUN_FRAMES / (FPS * 1.65)


def rotation(x=0.0, y=0.0, z=0.0):
    """Local XYZW quaternion, yaw then roll then pitch."""
    a, b, c = sin(x / 2), sin(y / 2), sin(z / 2)
    u, v, w = cos(x / 2), cos(y / 2), cos(z / 2)
    return (v * w * a + b * c * u, b * w * u + v * c * a, v * c * u - b * w * a, v * w * u - b * c * a)


def encode(hip, joints, features=()):
    values = [*features, 0.0, *hip]
    for name in BONES:
        values.extend(joints[name])
    return pack(f"<{len(values)}f", *values)


def leg(joints, side, y, lift, forward, pitch):
    # Two equal links. The sole stays flat through support, then rolls off the toe.
    drop = HIP + y - ANKLE - lift
    length = hypot(drop, forward)
    if length > 2 * LINK:
        raise ValueError(f"unreachable foot {side} at {forward=}, {lift=}, {y=}")
    knee = 2 * acos(length / (2 * LINK))
    thigh = atan2(-forward, drop) - knee / 2
    joints["thigh" + side] = rotation(thigh)
    joints["calf" + side] = rotation(knee)
    joints["foot" + side] = rotation(pitch - thigh - knee)


def arm(joints, side, pitch, elbow, spread):
    joints["upperarm" + side] = rotation(pitch, z=spread)
    joints["lowerarm" + side] = rotation(elbow)
    joints["hand" + side] = rotation(-0.08)


def hermite(t, keys):
    for (a, start, v0), (b, end, v1) in pairwise(keys):
        if t <= b:
            u = (t - a) / (b - a)
            return (
                start + (end - start) * u * u * (3 - 2 * u) + (b - a) * u * (1 - u) * ((1 - u) * v0 - u * v1)
            )
    raise ValueError(f"phase outside track {t}")


def foot(t, span):
    # Phase zero is mid-stance. During contact dz/dphase exactly cancels
    # root travel. The shorter running contact leaves two airborne intervals.
    t %= 1.0
    if span <= 1.1:
        u = min(1.0, max(0.0, (t - 0.25) * 2))
        return 0.105 * span * sin(tau / 2 * u) ** 2, span * (u * u * (3 - 2 * u) - t), 0.0
    z = hermite(
        t,
        [
            (0.0, 0.0, -span),
            (0.07, -0.07 * span, -span),
            (0.196, -0.415, 0.0),
            (0.49, 0.015, 1.67),
            (0.80, 0.375, 0.0),
            (0.93, 0.07 * span, -span),
            (1.0, 0.0, -span),
        ],
    )
    lift = hermite(
        t,
        [
            (0.0, 0.0, 0.0),
            (0.07, 0.0, 0.0),
            (0.19, 0.219, 1.39),
            (0.32, 0.315, 0.0),
            (0.55, 0.175, -0.42),
            (0.79, 0.151, -0.11),
            (0.93, 0.0, 0.0),
            (1.0, 0.0, 0.0),
        ],
    )
    return lift, z, min(lift * 4, 0.83) * cos(tau * (t - 0.29))


def gait(t, period, span):
    phase, speed = t * tau, span * FPS / period
    if span == 0.0:
        y, lean, twist = -0.034 + 0.009 * sin(phase), 0.046, 0.052 * sin(phase)
    elif span < 1.1:
        y, lean, twist = -0.076 - 0.003 * cos(2 * phase), 0.080, -0.100 * sin(phase)
    else:
        y, lean, twist = -0.074 - 0.044 * cos(2 * phase), 0.231, -0.175 * sin(phase)
    joints = {
        "pelvis": rotation(),
        "spine": rotation(lean + 0.015 * cos(2 * phase), twist, -0.035 * cos(phase)),
        "head": rotation(-0.84 * lean, -0.82 * twist if span else 0.19 * sin(phase), 0.026 * cos(phase)),
    }
    features, velocities = [], []
    for ahead in (0.2, 0.4, 0.6):
        features.extend((0.0, speed * ahead, 0.0, 1.0))
    for s, side in SIDES:
        p = t + (0.5 if s < 0 else 0.0)
        lift, z, pitch = foot(p, span)
        leg(joints, side, y, lift, z, pitch)
        swing = -sin(tau * p - 0.17)
        if span > 1.1:
            arm(joints, side, 0.19 + 0.91 * swing, -1.21 + 0.34 * swing, s * 0.19)
        else:
            arm(joints, side, 0.16 + (0.49 if span else 0.05) * swing, -0.40, s * 0.07)
        features.extend((s * 0.112, ANKLE + lift, z))
        before, after = (foot(p + delta / period, span) for delta in (-0.5, 0.5))
        velocities.extend((0.0, (after[0] - before[0]) * FPS, (after[1] - before[1]) * FPS))
    return encode((0.0, y, 0.0), joints, features + velocities)


# Frame, pelvis offset, spine pitch, then L/R ankle (lift, forward, pitch),
# L/R upper arm pitch, and outward spread. Distances in metres, angles in degrees.
# UAF maps vertical velocity onto 0..11..22 and landing time onto 22..29.
JUMP = [
    (0, -0.065, 17, 0.130, 0.205, 4, 0.070, -0.265, 19, 47, -37, 13),
    (5, 0.000, 17, 0.325, 0.273, 16, 0.180, -0.311, 33, 65, -75, 23),
    (11, 0.006, 11, 0.335, 0.241, 14, 0.272, -0.141, 32, 38, -54, 49),
    (17, -0.018, 7, 0.175, 0.224, -5, 0.158, -0.198, 19, 21, -26, 54),
    (22, -0.031, 12, 0.000, 0.145, 0, 0.030, -0.149, 6, -18, 12, 33),
    (25, -0.151, 25, 0.000, 0.058, 0, 0.000, -0.106, 0, -42, 38, 23),
    (29, -0.057, 14, 0.041, -0.160, 6, 0.047, 0.138, 0, -31, 53, 12),
]


def jump(frame):
    values = [hermite(frame, [(key[0], key[i], 0.0) for key in JUMP]) for i in range(1, 12)]
    y, lean, *motion = values
    joints = {"pelvis": rotation(), "spine": rotation(radians(lean)), "head": rotation(radians(5 - lean))}
    for i, (s, side) in enumerate(SIDES):
        lift, z, pitch = motion[i * 3 : i * 3 + 3]
        leg(joints, side, y, lift, z, radians(pitch))
        arm(joints, side, radians(motion[6 + i]), -0.81, radians(s * motion[8]))
    return encode((0.0, y, 0.0), joints)


def bake(assets: Path):
    output = assets / "skyway/runner"
    clips, poses = [], bytearray()
    profile = {"actions": {"jump": {"flight": {"takeoff": 0, "landing": 22}}}, "clips": {}}
    for family, period, span in [("idle", 90, 0.0), ("walk", 24, 1.024), ("run", RUN_FRAMES, STRIDE)]:
        name = family + "_01"
        clips.append({"name": name, "frames": period, "looped": True})
        profile["clips"][name] = "idle" if not span else "steady"
        for i in range(period):
            poses.extend(gait(i / period, period, span))
    flight = b"".join(jump(i) for i in range(JUMP[-1][0] + 1))
    bank = {"version": 1, "fps": FPS, "bones": BONES, "clips": clips}
    (output / "traversal").mkdir(parents=True, exist_ok=True)
    (output / "poses.bin").write_bytes(poses)
    (output / "traversal/jump.bin").write_bytes(flight)
    for name, data in [("bank", bank), ("character-profile", profile)]:
        (output / f"{name}.json").write_text(
            json.dumps(data, indent=2) + "\n", encoding="utf-8", newline="\n"
        )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--assets", type=Path, default=Path("assets"), help="Project asset root")
    bake(parser.parse_args().assets)
