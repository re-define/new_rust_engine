"""Bake the Courier actions. Requires NumPy and SciPy.

The source rig uses +Z up and -Y forward. A traversal stores an independent
root sample in Mover axes (lateral, up, forward, yaw radians) followed by the
in-place pose. Only Mover may apply that root to a character.
"""
import json
import math
from pathlib import Path

import numpy as np
from scipy.interpolate import PchipInterpolator
from scipy.spatial.transform import Rotation, Slerp

ROOT = Path(__file__).resolve().parents[1]
MANIFEST = json.loads((ROOT / "bank.json").read_text(encoding="utf-8"))
PARENTS = [-1, 0, 1, 2, 3, 2, 5, 6, 7, 2, 9, 10, 11, 0, 13, 14, 15, 0, 17, 18, 19]
assert len(MANIFEST["bones"]) == len(PARENTS)


def unit(v):
    return v / np.linalg.norm(v)


def orient(y, front):
    """A segment extends along local Y. The second axis controls twist."""
    y = unit(np.array(y, float))
    x = unit(np.cross(y, front))
    return Rotation.from_matrix(np.column_stack((x, y, np.cross(x, y))))


def slide(t):
    # Settle onto the right hip, glide with the leading heel on the ground,
    # gather the trailing leg and hold low until the character can stand.
    settle = math.sin(t * math.pi)
    lean = 0.17 + 0.33 * settle
    hip = 0.30 - 0.046 * settle
    pose = np.zeros((22, 4))
    pose[0] = [0, -0.034 * settle, 0, hip - 0.963]
    front = [0, -1, 0]
    back = [0, 1, 0]
    up = [0, 0, 1]
    joints = [
        orient([0, lean, 1], front),
        orient([0, lean + 0.15, 1], front),
        orient([0, lean - 0.10, 1], front),
        orient([0, -0.15, 1], front),
        orient([0, -0.18, 1], front),
        orient([-1, 0.20, -0.18], up),
        orient([-0.48, 0.54, -0.85], [-1, 0, 0]),
        orient([-0.21, 0.08, -1], [-1, 0, 0]),
        orient([-0.12, 0.25, -1], [-1, 0, 0]),
        orient([1, -0.10, -0.06], up),
        orient([0.55, -0.67, -0.62], [1, 0, 0]),
        orient([-0.14, -1, 0.14 + 0.32 * settle], [1, 0, 0]),
        orient([-0.21, -1, 0.15], [1, 0, 0]),
    ]
    for x, thigh_z, calf_h, toe in [
        (-0.10, 0.095 - 0.085 * settle, -1, [-0.1, -0.44, 0.90]),
        (0.38, 0.47 - 0.20 * settle, 1, [0.33, -0.86, -0.49]),
    ]:
        thigh = unit(np.array([x, -1, thigh_z]))
        knee_z = hip - 0.032 / math.hypot(1, lean) + 0.391 * thigh[2]
        heel_z = 0.097 if calf_h < 0 else 0.132
        dz = (heel_z - knee_z) / 0.409
        swing = math.sqrt(1 - dz * dz)
        calf = [0.08 * swing, calf_h * swing, dz]
        joints.extend([
            orient(thigh, [0, 0, -1]),
            orient(calf, back if calf_h > 0 else [0, 0, -1]),
            orient(toe, front if calf_h < 0 else back),
            orient(toe if calf_h < 0 else [0.22, -1, -0.24], up),
        ])
    for i, parent in enumerate(PARENTS):
        q = joints[i] if parent < 0 else joints[parent].inv() * joints[i]
        pose[i + 1] = q.as_quat()
    return pose


def dash():
    start = 0
    for clip in MANIFEST["clips"]:
        if clip["name"] == "run_41":
            break
        start += clip["frames"]
    else:
        raise ValueError("missing running stride")
    frames = np.fromfile(ROOT / "poses.bin", dtype="<f4").reshape(-1, 28, 4)
    for i in range(10):
        pose = frames[start + i, 6:].copy()
        pose[0, 0] = 0
        pose[0, 3] -= 0.075
        root = Rotation.from_quat(pose[1])
        pitch = Rotation.from_rotvec([0.46 - 0.24 * i / 9, 0, 0])
        spine = Rotation.from_quat(pose[2])
        pose[2] = (root.inv() * pitch * root * spine).as_quat()
        yield pose


def mantle():
    """Reach for the lip, tuck the leading knee, transfer weight and rise.

    Retain the bank's shoulder and neck motion while posing both hands for
    support. The runtime aligns the palms to the measured platform edge.
    """
    duck = np.fromfile(ROOT / "traversal/duck.bin", dtype="<f4").reshape(-1, 22, 4)
    times = [0, 0.22, 0.36, 0.52, 0.66, 0.78, 0.91, 1]
    keys = []
    for t, index, hip, reach, knee in zip(
        times,
        [2, 3, 8, 16, 23, 39, 54, 64],
        [0.90, 0.89, 0.78, 0.59, 0.51, 0.49, 0.75, 0.92],
        [0, 1, 1, 1, 0.75, 0.1, 0, 0],
        [0, 0.03, 0.56, 1, 1, 0.69, 0.26, 0],
    ):
        frame = duck[index].copy()
        frame[0] = [0, 0.035 * knee, -0.045 * reach, hip - 0.963]
        world = []
        for i, parent in enumerate(PARENTS):
            q = Rotation.from_quat(frame[i + 1])
            world.append(q if parent < 0 else world[parent] * q)
        front = [0, -1, 0]
        back = [0, 1, 0]

        def aim(joint, direction, twist, amount):
            wanted = orient(direction, twist)
            delta = world[joint].inv() * wanted
            world[joint] = world[joint] * Rotation.from_rotvec(delta.as_rotvec() * amount)

        push = np.clip((t - 0.25) / 0.32, 0, 1)
        for arm, side in [(6, -1), (10, 1)]:
            aim(arm, [0.29 * side, -0.58 + 0.54 * push, -0.64], [side, 0, 0], reach)
            aim(arm + 1, [-0.15 * side, -0.95 + 0.74 * push, 0.46 - 1.42 * push], [side, 0, 0], reach)
            aim(arm + 2, [0, -1, -0.25], [side, 0, 0], reach)
        aim(13, [-0.32, -1, 0.58], [0, 0, -1], knee)
        aim(14, [0.15, 0.36, -1], back, knee)
        aim(15, [0, -1, -0.65], [0, 0, -1], knee)
        trail = min(1.0, knee * 1.8) * (1 - np.clip((t - 0.49) / 0.24, 0, 1))
        aim(17, [0.12, 0.14, -1], front, trail)
        aim(18, [0, 0.83, -1], back, trail)
        for i, parent in enumerate(PARENTS):
            q = world[i] if parent < 0 else world[parent].inv() * world[i]
            frame[i + 1] = q.as_quat()
        keys.append(frame)
    times_out = np.linspace(0, 1, 33)
    frames = np.zeros((len(times_out), 22, 4))
    for k in range(4):
        frames[:, 0, k] = np.interp(times_out, times, [p[0, k] for p in keys])
    for i in range(1, 22):
        rotations = Rotation.from_quat([pose[i] for pose in keys])
        frames[:, i] = Slerp(times, rotations)(times_out).as_quat()
    # Plant the leading foot after it clears the edge. Solve two rigid links in
    # model space. The length of either segment is unchanged by the correction.
    for t, frame in zip(times_out, frames):
        weight = np.clip(min((t - 0.52) / 0.14, (1 - t) / 0.09), 0, 1)
        if weight == 0:
            continue
        hip = np.array([0, -0.02, 0.963]) + frame[0, 1:]
        root = Rotation.from_quat(frame[1])
        origin = hip + root.apply([-0.093, -0.032, 0])
        # Local ankle position as the root travels over the lip. The heel first
        # bears weight on the platform and then passes behind the rising hips.
        target = np.array([
            -0.15,
            np.interp(t, [0.53, 0.66, 0.74, 0.86, 0.97], [-0.3, -0.42, -0.22, 0.09, 0.13]),
            np.interp(t, [0.53, 0.66, 0.74, 0.9], [0.25, 0.045, 0.025, 0.12]),
        ])
        upper, lower = 0.391, 0.409
        axis = unit(target - origin)
        pole = np.array([-0.34, -1, 0.4])
        bend = unit(pole - np.dot(axis, pole) * axis)
        distance = min(np.linalg.norm(target - origin), upper + lower - 0.002)
        along = (upper**2 - lower**2 + distance**2) / (2 * distance)
        knee = origin + axis * along + bend * math.sqrt(max(0, upper**2 - along**2))
        parent = root
        for i, wanted in [
            (13, orient(knee - origin, [0, 0, -1])),
            (14, orient(target - knee, [0, 1, 0])),
            (15, orient([0, -0.72, -0.65], [0, 0, -1])),
            (16, orient([0, -1, -0.18], [0, 0, 1])),
        ]:
            local = Rotation.from_quat(frame[i + 1])
            delta = local.inv() * parent.inv() * wanted
            frame[i + 1] = (local * Rotation.from_rotvec(delta.as_rotvec() * weight)).as_quat()
            parent = wanted
    return frames


def vault(fast):
    # The original bank stores cumulative forward distance in the first
    # channel. Restore the missing lift track, preserving the recorded stride.
    frames = np.fromfile(ROOT / "source/vault.bin", dtype="<f4").reshape(-1, 22, 4)
    distances = frames[:, 0, 0].copy()
    frames[:, 0, 0] = 0
    phase = (np.arange(len(frames)) - 9.5) / (31.0 - 9.5)
    heights = [0, 0.40, 0.88, 0.98, 0.93, 0.57, 0]
    if fast:
        # Faster vault: tuck both legs and tip the trunk farther over the hand.
        heights = [0, 0.46, 1.02, 1.14, 1.06, 0.60, 0]
        for pose, t in zip(frames, phase):
            w = math.sin(math.pi * np.clip(t, 0, 1)) ** 2
            for channel, angle in [(1, 0.17), (13, -0.29), (14, 0.36), (17, -0.20)]:
                q = Rotation.from_quat(pose[channel + 1])
                pose[channel + 1] = (q * Rotation.from_rotvec([angle*w, 0, 0])).as_quat()
    root = np.zeros((len(frames), 4))
    root[:, 1] = PchipInterpolator(
        [0, 0.125, 0.31, 0.51, 0.65, 0.82, 1], heights
    )(np.clip(phase, 0, 1))
    root[:, 2] = distances * (3.16 if fast else 2.85)
    return frames, root


def ledge(high):
    frames = mantle()
    t = np.linspace(0, 1, len(frames))
    root = np.zeros((len(frames), 4))
    height = 1.34 if high else 1.13
    root[:, 1] = PchipInterpolator(
        [0, 0.12, 0.27, 0.42, 0.61, 0.71, 0.87, 1],
        [0, 0.01, 0.09, 0.49*height, height+0.055, height+0.105, height+0.045, height]
    )(t)
    root[:, 2] = PchipInterpolator(
        [0, 0.12, 0.27, 0.49, 0.61, 0.74, 0.92, 1],
        [0, 0.59, 1.04, 1.085, 1.15, 1.52, 2.01, 2.11]
    )(t)
    if high:
        for pose, phase in zip(frames, t):
            extend = math.sin(math.pi * min(phase / 0.62, 1))
            pose[0, 3] += 0.065 * extend
            for channel, angle in [(2, 0.16), (6, -0.22), (10, 0.22), (13, -0.24)]:
                q = Rotation.from_quat(pose[channel + 1])
                pose[channel + 1] = (q * Rotation.from_rotvec([angle*extend, 0, 0])).as_quat()
    return frames, root


def write(name, frames, root=None):
    data = np.array(list(frames), dtype="<f4")
    assert np.all(np.isfinite(data)) and data.shape[1:] == (22, 4)
    assert np.allclose(np.linalg.norm(data[:, 1:], axis=2), 1, atol=1e-4)
    if root is not None:
        assert root.shape == (len(data), 4) and np.all(np.isfinite(root))
        data = np.concatenate((root[:, None].astype("<f4"), data), axis=1)
    data.tofile(ROOT / "traversal" / (name + ".bin"))


if __name__ == "__main__":
    write("slide", (slide(i / 23) for i in range(24)))
    write("dash", dash())
    write("vault", *vault(False))
    write("vault_fast", *vault(True))
    write("mantle", *ledge(False))
    write("mantle_high", *ledge(True))
