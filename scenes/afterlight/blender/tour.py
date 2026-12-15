"""Port Meridian camera. Convert the engine's Hermite keys to editable Bezier handles."""

import json
from math import atan2, hypot, pi, radians, tau
from pathlib import Path

import bpy


def _slope(h0, h1, d0, d1):
    if h0 <= 0 or h1 <= 0 or d0 * d1 <= 0:
        return 0
    a, b = 2 * h1 + h0, h1 + 2 * h0
    return (a + b) / (a * h0 / d0 + b * h1 / d1)


def _animate(cam, path, index, keys):
    action = cam.animation_data.action
    curve = action.fcurve_ensure_for_datablock(cam, path, index=index)
    points = curve.keyframe_points
    points.add(len(keys))
    # One third of the time span on either side makes frame time linear in u.
    for i, ((t, v), point) in enumerate(zip(keys, points)):
        a, old = keys[max(i - 1, 0)]
        b, new = keys[min(i + 1, len(keys) - 1)]
        tangent = _slope(t - a, b - t, v - old, new - v)
        point.co = (t, v)
        point.interpolation = "BEZIER"
        point.handle_left_type = "FREE"
        point.handle_right_type = "FREE"
        point.handle_left = (t - (t - a) / 3, v - tangent * (t - a) / 3)
        point.handle_right = (t + (b - t) / 3, v + tangent * (b - t) / 3)
    curve.update()


def train(scene, obj, run):
    action = bpy.data.actions.new(obj.name)
    obj.animation_data_create().action = action
    curve = action.fcurve_ensure_for_datablock(obj, "location", index=0)
    span = run["limit"]
    for stop in (-span, span):
        frame = 1 + (stop - run["pos"][0]) * scene.render.fps / run["speed"]
        curve.keyframe_points.insert(frame, stop).interpolation = "LINEAR"
    cycle = curve.modifiers.new("CYCLES")
    cycle.mode_before = cycle.mode_after = "MIRROR"


def camera(scene, cam, spec=None):
    if spec is None:
        spec = json.loads((Path(__file__).resolve().parents[1] / "scene.json").read_text())["camera"]
    frames = round(spec["tour_seconds"] * scene.render.fps)
    scene.frame_end = frames
    scene.render.resolution_x, scene.render.resolution_y = 1920, 1080
    cam.data.sensor_fit = "VERTICAL"
    cam.data.angle = radians(spec["fov_y_degrees"])
    cam.data.clip_start, cam.data.clip_end = spec["near"], 4000
    cam.animation_data_create().action = bpy.data.actions.new("Afterlight · Port Meridian")
    poses = []
    for key in spec["keys"]:
        x, y, z = key["eye"]
        dx, dy, dz = (a - b for a, b in zip(key["target"], key["eye"]))
        yaw = atan2(-dx, -dz)
        if poses:
            before = poses[-1][1][-1]
            yaw = before + (yaw - before + pi) % tau - pi
        pitch = pi / 2 + atan2(dy, hypot(dx, dz))
        poses.append((1 + key["t"] * frames, (x, -z, y, pitch, yaw)))
    for i, (path, axis) in enumerate(
        [
            ("location", 0),
            ("location", 1),
            ("location", 2),
            ("rotation_euler", 0),
            ("rotation_euler", 2),
        ]
    ):
        _animate(cam, path, axis, [(t, v[i]) for t, v in poses])
    scene.camera = cam
    scene.frame_set(1)
