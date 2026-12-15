"""Pico • a district parcel runner. Rigid links on a continuous skin palette.

The .blend contains the armature, single-weight groups, a playable walk cycle
and the same bind pose sent to the GLB importer. Each link is built in meters
in Blender space, with the toes facing -Y.
"""

import json
import struct
from contextlib import contextmanager
from math import acos, atan2, cos, pi, sin, tau

import bpy
from mathutils import Quaternion, Vector

from district import PARKS
from geometry import Mesh

# X, depth and height in the mechanical rest pose. Both shin and thigh
# lengths are 292 mm. The ankle is 66 mm above the sole.
SIDES = ((1, "_l"), (-1, "_r"))
FPS = 30
PERIOD = 24
SPAN = 0.80
HIP = 0.65
SHIN = 0.292
ANKLE = HIP - SHIN * 2


class Linkage:
    def __init__(self):
        self.mesh = Mesh("Pico")
        self.joints = {}

    @contextmanager
    def joint(self, name, parent, position):
        start = len(self.mesh.verts)
        yield self.mesh
        self.joints[name] = (parent, position, range(start, len(self.mesh.verts)))

    def bind(self, lib):
        lib.model("dispatch", self.mesh)
        shell = lib.objects[self.mesh.name]
        armature = bpy.data.armatures.new("Pico / Joints")
        obj = bpy.data.objects.new("Pico / Rig", armature)
        lib.collections[self.mesh.name].objects.link(obj)
        bpy.context.view_layer.objects.active = obj
        bpy.ops.object.mode_set(mode="EDIT")
        for name, (parent, position, vertices) in self.joints.items():
            b = armature.edit_bones.new(name)
            b.head = position
            b.tail = Vector(position) + Vector((0, 0, 0.06))
            if parent:
                b.parent = armature.edit_bones[parent]
            b.roll = 0
        bpy.ops.object.mode_set(mode="OBJECT")
        for name, (_, _, vertices) in self.joints.items():
            shell.vertex_groups.new(name=name).add(list(vertices), 1.0, "REPLACE")
        shell.parent = obj
        shell.modifiers.new("Articulated panels", "ARMATURE").object = obj
        return obj


def hinge(m, x, y, z, sign, radius=0.052, depth=0.066, led=False):
    # Joint bearing, inset locking nut and a thin inspection ring.
    origin = (x, y, z)
    axis = (sign, 0, 0)
    m.profile(
        "Night",
        origin,
        axis,
        [
            (-depth, radius * 0.8),
            (-depth * 0.85, radius),
            (depth * 0.88, radius),
            (depth, radius * 0.86),
        ],
        32,
    )
    center = (x + sign * depth, y, z)
    m.profile("Nickel", center, axis, [(0, radius * 0.75), (0.003, radius * 0.7)], 32)
    m.hoop("Ice" if led else "Postal", center, axis, radius * 0.66, 0.0034, 32, 8)
    m.rod("Night", center, (center[0] + sign * 0.006, y, z), radius * 0.39, 6)


def legs(rig):
    for s, side in SIDES:
        x = 0.112 * s
        knee = HIP - SHIN
        with rig.joint("thigh" + side, "pelvis", (x, 0, HIP)) as m:
            m.ball("Night", (x, 0, HIP), (0.071, 0.076, 0.071), 24, 14)
            m.rod("Nickel", (x, 0, knee), (x, 0, HIP), 0.049, 24)
            m.box("Night", (x, 0, 0.504), (0.138, 0.15, 0.206), 0.056, 6)
            m.box("Pearl", (x, -0.019, 0.502), (0.143, 0.135, 0.166), 0.049, 6)
            m.box("Postal", (x, -0.086, 0.5), (0.018, 0.009, 0.128), 0.003, 2)
            for i in range(3):
                m.box("Night", (x + s * 0.071, -0.01, 0.515 + i * 0.016), (0.005, 0.048, 0.008), 0.002)
        with rig.joint("calf" + side, "thigh" + side, (x, 0, knee)) as m:
            hinge(m, x, 0, knee, s, 0.065, 0.074, True)
            m.rod("Nickel", (x, 0, ANKLE), (x, 0, knee), 0.042, 24)
            m.box("Night", (x, 0, 0.222), (0.13, 0.157, 0.198), 0.048, 5)
            m.box("Postal", (x, -0.031, 0.233), (0.135, 0.125, 0.182), 0.044, 6)
            m.box("Night", (x, -0.092, 0.231), (0.033, 0.012, 0.118), 0.004, 2)
            m.box("Ice", (x, -0.099, 0.245), (0.013, 0.006, 0.065), 0.002)
            for i in range(4):
                m.hoop("Night", (x, 0, 0.103 + i * 0.012), (0, 0, 1), 0.047, 0.006, 24, 6)
            for i in (-1, 1):
                m.rod("Nickel", (x + i * 0.033, 0.059, 0.121), (x + i * 0.033, 0.059, 0.309), 0.009, 12)
        with rig.joint("foot" + side, "calf" + side, (x, 0, ANKLE)) as m:
            m.box("Night", (x, -0.047, 0.029), (0.175, 0.277, 0.059), 0.024, 5)
            m.box("Pearl", (x, -0.051, 0.067), (0.165, 0.259, 0.087), 0.039, 5)
            m.box("Postal", (x, -0.138, 0.057), (0.168, 0.096, 0.077), 0.031, 4)
            m.box("Night", (x, -0.054, 0.089), (0.123, 0.118, 0.065), 0.028, 4)
            for j in range(4):
                m.box("Nickel", (x, -0.097 + j * 0.02, 0.12), (0.088, 0.008, 0.009), 0.003, 2)
            m.box("Rose", (x, 0.079, 0.057), (0.092, 0.009, 0.014), 0.003)
            for j in range(6):
                m.box("Night", (x, -0.155 + 0.042 * j, 0.0045), (0.144, 0.029, 0.009), 0.003)


def arms(rig):
    for s, side in SIDES:
        x = 0.257 * s
        with rig.joint("upperarm" + side, "spine", (x, 0, 0.983)) as m:
            m.ball("Night", (x, 0, 0.982), (0.092, 0.091, 0.088), 24, 14)
            m.box("Postal", (x + s * 0.007, 0, 0.99), (0.165, 0.216, 0.182), 0.073, 6)
            hinge(m, x + s * 0.037, -0.007, 0.986, s, 0.059, 0.06, True)
            m.rod("Night", (x, 0, 0.77), (x, 0, 0.976), 0.054, 24)
            m.profile(
                "Pearl",
                (x, 0, 0.807),
                (0, 0, 1),
                [(0, 0.053), (0.01, 0.066), (0.07, 0.072), (0.082, 0.055)],
                24,
            )
            for i in range(3):
                m.hoop("Nickel", (x, 0, 0.802 + 0.018 * i), (0, 0, 1), 0.061, 0.004, 24, 6)
        with rig.joint("lowerarm" + side, "upperarm" + side, (x, 0, 0.761)) as m:
            hinge(m, x, 0, 0.761, s, 0.056, 0.061)
            m.rod("Night", (x, 0, 0.548), (x, 0, 0.761), 0.046, 24)
            m.box("Pearl", (x, -0.007, 0.639), (0.134, 0.151, 0.169), 0.051, 6)
            m.box("Night", (x, -0.082, 0.639), (0.033, 0.01, 0.094), 0.004)
            for j in range(3):
                m.box("Frost", (x, -0.089, 0.615 + j * 0.026), (0.021, 0.008, 0.012), 0.003)
            m.hoop("Postal", (x, 0, 0.563), (0, 0, 1), 0.058, 0.011, 32, 8)
        with rig.joint("hand" + side, "lowerarm" + side, (x, 0, 0.547)) as m:
            m.box("Night", (x, 0, 0.517), (0.093, 0.124, 0.097), 0.037, 4)
            m.box("Postal", (x + s * 0.033, 0, 0.52), (0.049, 0.117, 0.079), 0.019, 4)
            for i in range(4):
                y = -0.046 + i * 0.031
                m.box("Night", (x + s * 0.008, y, 0.467), (0.051, 0.029, 0.063), 0.012, 3)
                m.box("Nickel", (x - s * 0.017, y, 0.445), (0.048, 0.027, 0.029), 0.011, 3)
            m.ball("Night", (x - s * 0.029, -0.054, 0.49), (0.026, 0.024, 0.045), 16, 9)


def livery(rig):
    with rig.joint("pelvis", None, (0, 0, HIP)) as m:
        m.box("Night", (0, 0, 0.685), (0.352, 0.237, 0.184), 0.077, 6)
        m.box("Postal", (0, -0.019, 0.658), (0.275, 0.208, 0.118), 0.044, 5)
        m.box("Night", (0, -0.128, 0.669), (0.108, 0.014, 0.061), 0.006)
        m.box("Frost", (0, -0.137, 0.669), (0.082, 0.006, 0.01), 0.002)
        for i in range(4):
            m.hoop("Nickel", (0, 0, 0.729 + 0.013 * i), (0, 0, 1), 0.118, 0.009, 36, 6)
    with rig.joint("spine", "pelvis", (0, 0, 0.747)) as m:
        # Ceramic chest with an enamel postal seal and two luggage clasps.
        m.box("Night", (0, 0, 0.91), (0.389, 0.263, 0.3), 0.091, 6)
        m.box("Pearl", (0, -0.028, 0.928), (0.39, 0.251, 0.257), 0.085, 7)
        m.box("Night", (0, -0.15, 0.914), (0.198, 0.026, 0.113), 0.012, 4)
        m.box("Postal", (0, -0.166, 0.912), (0.174, 0.012, 0.092), 0.004)
        m.text("Night", "〒", (0, -0.173, 0.91), 0.066, 0.071, depth=0.003, font="han")
        for s, _ in SIDES:
            m.box("Postal", (s * 0.132, -0.108, 0.936), (0.044, 0.086, 0.226), 0.021, 4)
            m.box("Night", (s * 0.132, -0.144, 0.978), (0.057, 0.025, 0.059), 0.009, 3)
            m.box("Nickel", (s * 0.132, -0.16, 0.978), (0.037, 0.015, 0.032), 0.006, 2)
        # Stacked parcel safe. Rounded ribs, lights, label, lock and rear grille.
        m.box("Night", (0, 0.204, 0.888), (0.394, 0.256, 0.413), 0.056, 6)
        m.box("Postal", (0, 0.235, 0.893), (0.401, 0.22, 0.349), 0.041, 6)
        m.box("Night", (0, 0.345, 0.884), (0.314, 0.02, 0.242), 0.009, 4)
        m.box("Pearl", (0, 0.359, 0.926), (0.284, 0.016, 0.133), 0.007, 4)
        m.text("Night", "速递", (0, 0.37, 0.949), 0.152, 0.067, depth=0.003, yaw=pi, font="han")
        for j in range(27):
            m.box(
                "Night", ((j - 13) * 0.0085, 0.368, 0.893), (0.003 + 0.0015 * (j * j % 3), 0.004, 0.025)
            )
        for s, _ in SIDES:
            m.box("Night", (s * 0.196, 0.234, 0.91), (0.021, 0.133, 0.18), 0.01, 3)
            m.box("Ice", (s * 0.211, 0.24, 0.94), (0.012, 0.019, 0.081), 0.005, 3)
            m.box("Nickel", (s * 0.117, 0.344, 1.04), (0.047, 0.027, 0.047), 0.009, 3)
            m.box("Rose", (s * 0.131, 0.358, 0.814), (0.029, 0.011, 0.042), 0.005, 3)
        for i in range(12):
            m.box("Nickel", ((i - 5.5) * 0.018, 0.358, 0.817), (0.008, 0.022, 0.044), 0.003, 2)
        m.rod("Night", (0, 0, 1.032), (0, 0, 1.154), 0.086, 36)
        m.hoop("Ice", (0, 0, 1.065), (0, 0, 1), 0.09, 0.009, 48, 8)
    with rig.joint("head", "spine", (0, 0, 1.097)) as m:
        m.box("Postal", (0, 0.004, 1.278), (0.491, 0.405, 0.399), 0.162, 10)
        m.box("Pearl", (0, -0.033, 1.265), (0.503, 0.379, 0.363), 0.16, 10)
        m.box("Night", (0, -0.12, 1.262), (0.459, 0.271, 0.294), 0.122, 10)
        # Pixel-like eyes on a continuous curved display; antennae echo the lucky cat.
        for s, _ in SIDES:
            hinge(m, s * 0.236, 0.005, 1.264, s, 0.107, 0.04, True)
            m.rod("Postal", (s * 0.282, 0.005, 1.264), (s * 0.288, 0.005, 1.264), 0.046, 36)
            m.box("Night", (s * 0.288, 0, 1.264), (0.004, 0.058, 0.014), 0.001, 2)
            for k in range(4):
                a = pi * 0.16 + k * 0.648
                m.rod(
                    "Night",
                    (s * 0.237, 0.04 + 0.128 * cos(a), 1.264 + 0.128 * sin(a)),
                    (s * 0.244, 0.04 + 0.128 * cos(a), 1.264 + 0.128 * sin(a)),
                    0.009,
                    12,
                )
            m.box(
                "Postal",
                (s * 0.161, 0.05, 1.489),
                (0.104, 0.113, 0.234),
                0.047,
                6,
                rotation=(-0.21, 0.33 * s, 0),
            )
            m.box(
                "Night",
                (s * 0.166, 0.001, 1.514),
                (0.06, 0.039, 0.154),
                0.017,
                4,
                rotation=(-0.21, 0.33 * s, 0),
            )
            m.box(
                "Ice",
                (s * 0.173, -0.018, 1.536),
                (0.023, 0.021, 0.074),
                0.009,
                4,
                rotation=(-0.21, 0.33 * s, 0),
            )
            m.box("Ice", (s * 0.085, -0.254, 1.281), (0.043, 0.022, 0.094), 0.01, 4)
            for j in range(3):
                x = 0.107 + 0.018 * j
                m.box(
                    "Rose",
                    (s * x, -0.254 + 0.004 * j, 1.228),
                    (0.008, 0.009, 0.016),
                    0.003,
                    3,
                    rotation=(0, 0.27, 0),
                )
            for i in range(5):
                m.box(
                    "Night",
                    (s * (0.058 + i * 0.017), 0.201 - i * 0.004, 1.272),
                    (0.009, 0.013, 0.06),
                    0.003,
                )
        m.tube(
            "Frost",
            [(0.031 * cos(a * pi / 16), -0.256, 1.222 - 0.015 * sin(a * pi / 16)) for a in range(17)],
            0.004,
            10,
            caps=True,
        )
        m.box("Night", (0, -0.117, 1.44), (0.163, 0.042, 0.059), 0.021, 5, rotation=(0.54, 0, 0))
        m.box("Frost", (0, -0.139, 1.433), (0.107, 0.012, 0.014), 0.005, 3, rotation=(0.54, 0, 0))
        m.hoop("Postal", (0, 0, 1.097), (0, 0, 1), 0.117, 0.017, 36, 8)


def foot(t, span, side):
    # A half-period stance moves exactly opposite the root. The cubic swing
    # meets it with matching position and velocity, without snapping the toe.
    u = (t + (0.5 if side < 0 else 0.0)) % 1
    lift = 0
    fwd = (0.25 - u) * span
    if u > 0.5:
        u = u * 2 - 1
        fwd += span * (3 - 2 * u) * u * u
        lift = 0.102 * sin(pi * u) ** 2 * span / SPAN
    return Vector((side * 0.112, ANKLE + lift, fwd))


def sample(t, span):
    phase = t * tau
    moving = span / SPAN
    hip = Vector((0, -0.041 - 0.017 * cos(phase * 2) * moving, 0))
    angles = {
        "pelvis": Quaternion(),
        "spine": Quaternion((0, 1, 0), 0.093 * sin(phase) * moving)
        @ Quaternion((1, 0, 0), 0.047 + 0.016 * cos(2 * phase) * moving),
        "head": Quaternion((0, 1, 0), -0.12 * sin(phase + 0.04))
        @ Quaternion((1, 0, 0), -0.061 + 0.022 * sin(phase * 2)),
    }
    for s, side in SIDES:
        point = foot(t, span, s)
        drop = HIP + hip.y - point.y
        radius = (drop * drop + point.z**2) ** 0.5
        if radius > SHIN * 2:
            raise ValueError(f"Pico cannot reach stance at {t}")
        knee = 2 * acos(radius / (SHIN * 2))
        thigh = atan2(-point.z, drop) - 0.5 * knee
        swing = cos(phase) * s * moving
        for joint, angle in [
            ("thigh", thigh),
            ("calf", knee),
            ("foot", -knee - thigh),
            ("upperarm", 0.19 + 0.39 * swing),
            ("lowerarm", -0.43 + 0.08 * swing),
            ("hand", -0.065 + 0.05 * swing),
        ]:
            angles[joint + side] = Quaternion((1, 0, 0), angle)
    return hip, angles


def animate(lib, armature, names):
    # Bind and local bone frames in this rig agree with the glTF Y-up basis.
    # The engine consumes the same rotations and foot trajectory samples.
    root = lib.folder / "dispatch"
    root.mkdir(exist_ok=True)
    manifest = {"version": 1, "fps": FPS, "bones": list(names), "clips": []}
    profile = {"actions": {}, "clips": {}}
    with (root / "poses.bin").open("wb") as data:
        for style, span, period in [("idle", 0.0, 90), ("walk", SPAN, PERIOD)]:
            frames = period * (2 if span == 0 else 8)
            key = style + "_01"
            manifest["clips"].append({"name": key, "frames": frames, "looped": True})
            profile["clips"][key] = "idle" if span == 0 else "steady"
            speed = span * FPS / period
            for frame in range(frames):
                t = frame / period
                hip, angles = sample(t, span)
                f = []
                for ahead in [0.2, 0.4, 0.6]:
                    f.extend((0, speed * ahead, 0, 1))
                for s, _ in SIDES:
                    f.extend(foot(t, span, s))
                for s, _ in SIDES:
                    delta = 0.5 / period
                    f.extend((foot(t + delta, span, s) - foot(t - delta, span, s)) * FPS)
                f.extend((0, *hip))
                for name in names:
                    q = angles[name]
                    f.extend((q.x, q.y, q.z, q.w))
                data.write(struct.pack("<" + "f" * len(f), *f))
    for file, doc in [("bank.json", manifest), ("character-profile.json", profile)]:
        (root / file).write_text(json.dumps(doc, indent=2) + "\n", encoding="utf8", newline="\n")
    for i in range(PERIOD + 1):
        hip, angles = sample(i / PERIOD, SPAN)
        for name in names:
            b = armature.pose.bones[name]
            if name == "pelvis":
                b.location = hip
                b.keyframe_insert("location", frame=i + 1)
            b.rotation_quaternion = angles[name]
            b.keyframe_insert("rotation_quaternion", frame=i + 1)
    action = armature.animation_data.action
    action.name = "Pico | 1 m per second"
    # Scene time is 24 fps and the bank uses 30 samples per second.
    for layer in action.layers:
        for strip in layer.strips:
            for bag in strip.channelbags:
                for curve in bag.fcurves:
                    for point in curve.keyframe_points:
                        point.co.x = 1 + (point.co.x - 1) * 24 / FPS
                        point.interpolation = "LINEAR"
                    curve.update()
                    curve.modifiers.new("CYCLES")
    # Loop the authored stride on library inspection. Save in the rest pose
    # for GLB export. The collection can be switched to POSE in Blender.
    armature.data.pose_position = "REST"


def paths(lib):
    # Straight, unobstructed runs on the raised paving between street trees.
    # Reserve the SHIO entrance and its approach for the moving camera.
    def add(x, z0, z1):
        lib.walks.append({"a": [x, -z0, 0.161], "b": [x, -z1, 0.161]})

    for x, z0, z1 in [
        (-6.62, 1, 12.4),
        (8.12, -5.3, 1.9),
        (-8.14, 11.9, -5.3),
        (6.63, -17.5, -11.5),
        (8.12, 18.7, 23.3),
        (-6.61, 24.6, 20.5),
        (-8.17, -17.6, -12.6),
        (6.62, 30.9, 36.6),
        (-6.61, 36.7, 30.8),
        (8.23, 36.1, 30.5),
        (6.61, 24.4, 20.1),
        (-8.16, 19.7, 24.6),
        (8.15, -12, -17.6),
        (-6.63, -12.1, -17),
        (6.61, -4.9, 1.8),
        (-8.22, 36.5, 30.9),
    ]:
        add(x, z0, z1)

    # Continue outward from the market along the standard district sidewalks.
    # Route order is stable so increasing --npcs only appends agents.
    extra = []
    for i in range(-12, 12):
        for j in range(-12, 12):
            if j == -1 and i in (-1, 0):
                continue
            if (i, j) in PARKS:
                continue
            for side in (-1, 1):
                x = 48 + i * 96 + side * 40.2
                z = -84 - j * 96
                extra.append((x * x + (z - 12) ** 2, x, z - 23 * side, z + 23 * side))
    for _, x, a, b in sorted(extra):
        add(x, a, b)


def build(lib):
    rig = Linkage()
    livery(rig)
    legs(rig)
    arms(rig)
    obj = rig.bind(lib)
    animate(lib, obj, rig.joints)
    paths(lib)
