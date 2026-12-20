"""Articulated skeletal characters & 30 Hz MotionBanks for Kovir:
1. KelpieRider (26-joint sculpted warhorse + mounted Witcher with twin swords & flowing cloak; idle/trot/gallop).
2. Villager (13-joint Nordic villager/merchant matching humanoid 2-Bone IK naming; idle/walk).
"""

import json
import struct
from contextlib import contextmanager
from math import acos, atan2, cos, pi, sin, tau

import bpy
from mathutils import Quaternion, Vector

from geometry import Mesh

FPS = 30
SIDES = ((1, "_l"), (-1, "_r"))


class RigBuilder:
    def __init__(self, mesh_name, lib_name):
        self.mesh = Mesh(mesh_name)
        self.lib_name = lib_name
        self.joints = {}

    @contextmanager
    def joint(self, name, parent, position):
        start = len(self.mesh.verts)
        yield self.mesh
        self.joints[name] = (parent, position, range(start, len(self.mesh.verts)))

    def bind(self, lib, armature_name):
        lib.model(self.lib_name, self.mesh)
        shell = lib.objects[self.mesh.name]
        armature = bpy.data.armatures.new(armature_name)
        obj = bpy.data.objects.new(armature_name + "_Rig", armature)
        lib.collections[self.mesh.name].objects.link(obj)
        bpy.context.view_layer.objects.active = obj
        bpy.ops.object.mode_set(mode="EDIT")
        for name, (parent, position, _verts) in self.joints.items():
            b = armature.edit_bones.new(name)
            b.head = position
            b.tail = Vector(position) + Vector((0, 0, 0.08))
            if parent:
                b.parent = armature.edit_bones[parent]
            b.roll = 0.0
        bpy.ops.object.mode_set(mode="OBJECT")
        for name, (_, _, verts) in self.joints.items():
            shell.vertex_groups.new(name=name).add(list(verts), 1.0, "REPLACE")
        shell.parent = obj
        shell.modifiers.new("RigSkin", "ARMATURE").object = obj
        armature.pose_position = "REST"
        return obj


def _write_motion_bank(folder, names, clips_spec, sampler):
    """Write bank.json, character-profile.json, and poses.bin matching engine-uaf MotionBank."""
    folder.mkdir(parents=True, exist_ok=True)
    manifest = {"version": 1, "fps": FPS, "bones": list(names), "clips": []}
    profile = {"actions": {}, "clips": {}}
    with (folder / "poses.bin").open("wb") as data:
        for clip_name, style_tag, speed, period, loops in clips_spec:
            frames = period * loops
            manifest["clips"].append({"name": clip_name, "frames": frames, "looped": True})
            profile["clips"][clip_name] = style_tag
            for frame in range(frames):
                t = frame / period
                hip, angles, feet_p, feet_v = sampler(clip_name, t, period, speed)
                f = []
                # 3 trajectory future samples (x, z, dir_x, dir_z)
                for ahead in (0.2, 0.4, 0.6):
                    f.extend((0.0, speed * ahead, 0.0, 1.0))
                # 2 foot positions + 2 foot velocities (12 floats)
                for p in feet_p:
                    f.extend((p.x, p.y, p.z))
                for v in feet_v:
                    f.extend((v.x, v.y, v.z))
                # speed_pad + hip xyz (4 floats)
                f.extend((0.0, hip.x, hip.y, hip.z))
                # 4*N bone quaternions (x, y, z, w)
                for name in names:
                    q = angles.get(name, Quaternion())
                    f.extend((q.x, q.y, q.z, q.w))
                data.write(struct.pack("<" + "f" * len(f), *f))
    for fname, doc in (("bank.json", manifest), ("character-profile.json", profile)):
        (folder / fname).write_text(json.dumps(doc, indent=2) + "\n", encoding="utf-8", newline="\n")


# ===========================================================================
# 1. KelpieRider — 26-joint Warhorse (Kelpie) + Mounted Witcher (Ciri-inspired)
# ===========================================================================
def build_kelpie_rider(lib):
    rig = RigBuilder("KelpieRider", "kelpie")

    # Horse body (facing -Y in Blender, standing with hooves at z = 0)
    with rig.joint("horse_pelvis", None, (0.0, 0.35, 1.38)) as m:
        # Muscular hindquarters / croup
        m.ball("KelpieCoat", (0.0, 0.46, 1.38), (0.34, 0.48, 0.36), 18, 12)
        m.ball("KelpieCoat", (0.0, 0.05, 1.34), (0.32, 0.46, 0.34), 18, 12)

    with rig.joint("horse_chest", "horse_pelvis", (0.0, -0.25, 1.40)) as m:
        # Deep warhorse chest & withers
        m.ball("KelpieCoat", (0.0, -0.44, 1.38), (0.35, 0.44, 0.38), 18, 12)
        m.ball("KelpieCoat", (0.0, -0.34, 1.54), (0.24, 0.30, 0.24), 14, 10)
        # Leather saddle, saddle blanket & twin saddlebags
        m.box("SaddleLeather", (0.0, 0.06, 1.66), (0.58, 0.62, 0.14))
        m.box("SaddleLeather", (0.0, -0.22, 1.76), (0.46, 0.14, 0.20))
        m.box("SaddleLeather", (0.0, 0.34, 1.78), (0.48, 0.14, 0.24))
        for s in (-1, 1):
            m.box("SaddleLeather", (s * 0.34, 0.30, 1.46), (0.14, 0.32, 0.28), rotation=(0, s * 0.15, 0))
            m.box("WitcherLeather", (s * 0.32, 0.02, 1.38), (0.06, 0.34, 0.42))

    with rig.joint("horse_neck", "horse_chest", (0.0, -0.72, 1.54)) as m:
        m.tube(
            "KelpieCoat",
            [(0.0, -0.68, 1.50), (0.0, -0.92, 1.78), (0.0, -1.08, 2.04)],
            [0.24, 0.19, 0.14],
            14,
            caps=True,
        )
        # Sculpted dark mane crest along neck
        for k in range(7):
            u = k / 6.0
            m.box(
                "KelpieMane",
                (0.04, -0.60 - 0.46 * u, 1.68 + 0.44 * u),
                (0.11, 0.15, 0.22),
                rotation=(0.35, 0.12, 0),
            )

    with rig.joint("horse_head", "horse_neck", (0.0, -1.08, 2.04)) as m:
        # Equine skull & tapered muzzle
        m.ball("KelpieCoat", (0.0, -1.16, 2.04), (0.14, 0.20, 0.16), 14, 10)
        m.tube(
            "KelpieCoat",
            [(0.0, -1.20, 2.02), (0.0, -1.42, 1.88), (0.0, -1.56, 1.78)],
            [0.125, 0.10, 0.082],
            12,
            caps=True,
        )
        # Alert pointed ears
        for s in (-1, 1):
            m.rod("KelpieCoat", (s * 0.08, -1.10, 2.16), (s * 0.11, -1.14, 2.34), 0.042, 8, 0.012)
        # Leather bridle & brass bit rings
        m.box("SaddleLeather", (0.0, -1.48, 1.83), (0.19, 0.06, 0.18))
        for s in (-1, 1):
            m.ball("BrassTrim", (s * 0.095, -1.49, 1.80), 0.025, 8, 6)

    with rig.joint("horse_tail", "horse_pelvis", (0.0, 0.88, 1.44)) as m:
        m.tube(
            "KelpieMane",
            [(0.0, 0.88, 1.44), (0.0, 1.06, 1.18), (0.0, 1.16, 0.72), (0.0, 1.22, 0.36)],
            [0.09, 0.12, 0.10, 0.04],
            10,
            caps=True,
        )

    # 4 Articulated 3-segment Horse Legs (fl, fr, hl, hr)
    leg_defs = [
        ("fl", "horse_chest", 0.21, -0.58, 1.16),
        ("fr", "horse_chest", -0.21, -0.58, 1.16),
        ("hl", "horse_pelvis", 0.22, 0.56, 1.18),
        ("hr", "horse_pelvis", -0.22, 0.56, 1.18),
    ]
    for tag, parent, lx, ly, hip_z in leg_defs:
        knee_z = 0.62
        hoof_z = 0.14
        with rig.joint(f"leg_{tag}_upper", parent, (lx, ly, hip_z)) as m:
            m.rod("KelpieCoat", (lx, ly, hip_z + 0.10), (lx, ly, knee_z), 0.13 if tag[0] == "h" else 0.11, 10, 0.072)
            m.ball("KelpieCoat", (lx, ly, knee_z), 0.072, 10, 8)
        with rig.joint(f"leg_{tag}_lower", f"leg_{tag}_upper", (lx, ly, knee_z)) as m:
            m.rod("KelpieCoat", (lx, ly, knee_z), (lx, ly, hoof_z), 0.064, 10, 0.048)
            m.ball("KelpieCoat", (lx, ly, hoof_z + 0.03), 0.056, 8, 6)
        with rig.joint(f"leg_{tag}_hoof", f"leg_{tag}_lower", (lx, ly, hoof_z)) as m:
            m.rod("KelpieHoof", (lx, ly - 0.02, hoof_z), (lx, ly - 0.04, 0.0), 0.058, 10, 0.074)

    # Mounted Witcher Rider (attached to horse_chest saddle)
    with rig.joint("rider_pelvis", "horse_chest", (0.0, 0.05, 1.72)) as m:
        m.ball("WitcherLeather", (0.0, 0.05, 1.76), (0.19, 0.16, 0.14), 12, 8)
        # Seated rider thighs/boots straddling saddle into stirrups
        for s in (-1, 1):
            m.rod("WitcherLeather", (s * 0.20, 0.04, 1.74), (s * 0.34, -0.18, 1.38), 0.095, 10, 0.074)
            m.rod("BootLeather", (s * 0.34, -0.18, 1.38), (s * 0.33, 0.02, 0.96), 0.072, 10, 0.058)
            m.box("BootLeather", (s * 0.33, -0.06, 0.93), (0.11, 0.24, 0.09))

    with rig.joint("rider_torso", "rider_pelvis", (0.0, 0.04, 1.88)) as m:
        # Fitted Witcher leather doublet + wolf-fur shoulder mantle
        m.tube("WitcherLeather", [(0, 0.04, 1.84), (0, 0.00, 2.08), (0, -0.02, 2.34)], [0.16, 0.19, 0.21], 12, caps=True)
        m.box("WitcherFur", (0.0, 0.02, 2.32), (0.50, 0.30, 0.16))
        m.box("BrassTrim", (0.0, -0.14, 2.26), (0.07, 0.04, 0.07))  # Medallion gleam
        # Twin Witcher swords (steel & gleaming silver) slung diagonally across back
        for offset, blade_mat in ((-0.07, "SilverBlade"), (0.07, "SteelBlade")):
            p0 = Vector((-0.16 + offset, 0.19, 1.76))
            p1 = Vector((0.24 + offset, 0.18, 2.66))
            m.rod("SaddleLeather", p0, p0.lerp(p1, 0.74), 0.028, 8, 0.024)
            m.rod(blade_mat, p0.lerp(p1, 0.74), p1, 0.018, 8, 0.015)
            # Crossguard & pommel
            guard = p0.lerp(p1, 0.76)
            m.box("BrassTrim", guard, (0.18, 0.03, 0.03), rotation=(0, -0.42, 0))
            m.ball("BrassTrim", p1, 0.028, 8, 6)

    with rig.joint("rider_head", "rider_torso", (0.0, -0.03, 2.40)) as m:
        m.rod("SkinWarm", (0, -0.02, 2.36), (0, -0.03, 2.46), 0.055, 8)
        m.ball("SkinWarm", (0.0, -0.04, 2.55), (0.105, 0.115, 0.13), 14, 10)
        # Signature ashen-white hair swept back by northern wind
        m.ball("AshHair", (0.0, 0.01, 2.58), (0.118, 0.135, 0.135), 14, 10)
        m.tube("AshHair", [(0, 0.08, 2.54), (0, 0.19, 2.42), (0, 0.25, 2.26)], [0.10, 0.09, 0.05], 10, caps=True)

    for s, side in SIDES:
        with rig.joint("rider_arm" + side, "rider_torso", (s * 0.23, -0.02, 2.28)) as m:
            m.rod("WitcherLeather", (s * 0.23, -0.02, 2.28), (s * 0.26, -0.24, 2.02), 0.062, 8, 0.050)
            m.rod("BootLeather", (s * 0.26, -0.24, 2.02), (s * 0.16, -0.52, 1.92), 0.048, 8, 0.040)
            # Reins connecting gloved hands toward horse neck/bridle
            m.rod("SaddleLeather", (s * 0.16, -0.52, 1.92), (s * 0.10, -1.06, 1.92), 0.012, 6)

    # Articulated flowing traveler's cloak trailing behind saddle (2 cascading joints)
    with rig.joint("rider_cloak_upper", "rider_torso", (0.0, 0.15, 2.30)) as m:
        m.quad(
            "WitcherCloak",
            (-0.26, 0.14, 2.30),
            (0.26, 0.14, 2.30),
            (0.36, 0.42, 1.76),
            (-0.36, 0.42, 1.76),
            smooth=True,
        )
        m.quad(
            "WitcherCloak",
            (-0.36, 0.42, 1.76),
            (0.36, 0.42, 1.76),
            (0.26, 0.14, 2.30),
            (-0.26, 0.14, 2.30),
            smooth=True,
        )

    with rig.joint("rider_cloak_lower", "rider_cloak_upper", (0.0, 0.42, 1.76)) as m:
        m.quad(
            "WitcherCloak",
            (-0.36, 0.42, 1.76),
            (0.36, 0.42, 1.76),
            (0.46, 0.88, 1.38),
            (-0.46, 0.88, 1.38),
            smooth=True,
        )
        m.quad(
            "WitcherCloak",
            (-0.46, 0.88, 1.38),
            (0.46, 0.88, 1.38),
            (0.36, 0.42, 1.76),
            (-0.36, 0.42, 1.76),
            smooth=True,
        )

    arm_obj = rig.bind(lib, "KelpieRider_Armature")

    # Quadruped + mounted rider animation generator (idle / trot / gallop)
    def sample_kelpie(clip_name, t, _period, _speed):
        ph = t * tau
        if clip_name.startswith("idle"):
            bob = 0.015 * sin(ph)
            hip = Vector((0.0, bob, 0.0))
            ang = {
                "horse_pelvis": Quaternion((1, 0, 0), 0.01 * sin(ph)),
                "horse_chest": Quaternion((1, 0, 0), 0.015 * cos(ph)),
                "horse_neck": Quaternion((1, 0, 0), 0.07 * sin(ph * 0.5)) @ Quaternion((0, 1, 0), 0.06 * sin(ph)),
                "horse_head": Quaternion((1, 0, 0), -0.05 * sin(ph * 0.5)),
                "horse_tail": Quaternion((0, 0, 1), 0.14 * sin(ph * 2.0)),
                "rider_torso": Quaternion((1, 0, 0), 0.02 * sin(ph)),
                "rider_head": Quaternion((0, 1, 0), 0.10 * sin(ph * 0.5)),
                "rider_cloak_upper": Quaternion((1, 0, 0), 0.05 * sin(ph * 1.5)),
                "rider_cloak_lower": Quaternion((1, 0, 0), 0.10 * sin(ph * 1.5 - 0.6)),
            }
            feet_p = [Vector((0.21, 0.0, -0.58)), Vector((-0.21, 0.0, -0.58))]
            feet_v = [Vector((0, 0, 0)), Vector((0, 0, 0))]
            return hip, ang, feet_p, feet_v

        is_gallop = clip_name.startswith("gallop")
        amp = 1.0 if is_gallop else 0.62
        # Asymmetric 3-beat canter/gallop phase offsets vs diagonal 2-beat trot
        leg_phases = (
            {"hr": 0.00, "hl": 0.22, "fr": 0.34, "fl": 0.58}
            if is_gallop
            else {"fl": 0.0, "hr": 0.0, "fr": 0.5, "hl": 0.5}
        )
        pitch = (0.11 if is_gallop else 0.035) * sin(ph)
        bob = (0.11 if is_gallop else 0.055) * cos(ph * (1.0 if is_gallop else 2.0))
        hip = Vector((0.0, bob - 0.04, 0.0))
        ang = {
            "horse_pelvis": Quaternion((1, 0, 0), pitch),
            "horse_chest": Quaternion((1, 0, 0), -pitch * 0.65),
            "horse_neck": Quaternion((1, 0, 0), 0.16 * amp * sin(ph - 0.55) + 0.08 * amp),
            "horse_head": Quaternion((1, 0, 0), -0.14 * amp * sin(ph - 0.75)),
            "horse_tail": Quaternion((1, 0, 0), 0.28 * amp + 0.15 * sin(ph * 2.0)),
            "rider_pelvis": Quaternion((1, 0, 0), -pitch * 0.45),
            "rider_torso": Quaternion((1, 0, 0), 0.14 * amp - 0.08 * amp * sin(ph - 0.3)),
            "rider_head": Quaternion((1, 0, 0), -0.06 * amp) @ Quaternion((0, 1, 0), 0.04 * sin(ph)),
            "rider_arm_l": Quaternion((1, 0, 0), -0.12 * amp * sin(ph - 0.4)),
            "rider_arm_r": Quaternion((1, 0, 0), -0.12 * amp * sin(ph - 0.4)),
            "rider_cloak_upper": Quaternion((1, 0, 0), 0.32 * amp + 0.14 * sin(ph * 2.0 - 0.5)),
            "rider_cloak_lower": Quaternion((1, 0, 0), 0.42 * amp + 0.22 * sin(ph * 2.0 - 1.1)),
        }
        for tag, off in leg_phases.items():
            lp = (t + off) % 1.0 * tau
            front = tag[0] == "f"
            swing = sin(lp)
            lift = max(0.0, cos(lp))
            upper_a = (0.58 if front else 0.52) * amp * swing + (0.08 if front else -0.06)
            lower_a = (-0.88 if front else 0.72) * amp * lift
            hoof_a = (0.35 if front else -0.28) * amp * lift
            ang[f"leg_{tag}_upper"] = Quaternion((1, 0, 0), upper_a)
            ang[f"leg_{tag}_lower"] = Quaternion((1, 0, 0), lower_a)
            ang[f"leg_{tag}_hoof"] = Quaternion((1, 0, 0), hoof_a)

        feet_p = [
            Vector((0.21, 0.16 * max(0.0, cos(ph)), 0.45 * sin(ph))),
            Vector((-0.21, 0.16 * max(0.0, cos(ph + 1.5)), 0.45 * sin(ph + 1.5))),
        ]
        feet_v = [Vector((0, 0, _speed)), Vector((0, 0, _speed))]
        return hip, ang, feet_p, feet_v

    _write_motion_bank(
        lib.folder / "kelpie",
        list(rig.joints.keys()),
        [
            ("idle_01", "idle", 0.0, 60, 2),
            ("trot_01", "steady", 3.2, 22, 6),
            ("gallop_01", "steady", 6.2, 16, 8),
        ],
        sample_kelpie,
    )
    return arm_obj


# ===========================================================================
# 2. Villager — 13-joint Medieval Nordic Villager / Merchant (Humanoid IK)
# ===========================================================================
V_HIP = 0.90
V_THIGH = 0.42
V_SHIN = 0.41
V_ANKLE = V_HIP - V_THIGH - V_SHIN
V_SPAN = 1.08
V_PERIOD = 28


def _villager_foot(t, span, side):
    u = (t + (0.5 if side < 0 else 0.0)) % 1.0
    lift = 0.0
    fwd = (0.25 - u) * span
    if u > 0.5:
        u = u * 2.0 - 1.0
        fwd += span * (3.0 - 2.0 * u) * u * u
        lift = 0.11 * sin(pi * u) ** 2 * (span / V_SPAN)
    return Vector((side * 0.11, V_ANKLE + lift, fwd))


def build_villager(lib, name="NordicVillager", tunic_mat="TunicWool", cloak_mat="TunicSlate"):
    rig = RigBuilder(name, "villagers")
    with rig.joint("pelvis", None, (0.0, 0.0, V_HIP)) as m:
        m.box(tunic_mat, (0.0, 0.0, V_HIP + 0.04), (0.34, 0.22, 0.22))
        m.box("SaddleLeather", (0.0, 0.0, V_HIP + 0.12), (0.36, 0.24, 0.06))
        m.box("BrassTrim", (0.0, -0.125, V_HIP + 0.12), (0.07, 0.03, 0.06))

    with rig.joint("spine", "pelvis", (0.0, 0.0, 1.06)) as m:
        m.tube(tunic_mat, [(0, 0, 1.02), (0, 0, 1.26), (0, 0, 1.46)], [0.16, 0.19, 0.18], 12, caps=True)
        # Nordic shoulder mantle / wool hood cloak
        m.box(cloak_mat, (0.0, 0.03, 1.44), (0.46, 0.28, 0.16))
        m.quad(
            cloak_mat,
            (-0.22, 0.13, 1.44),
            (0.22, 0.13, 1.44),
            (0.28, 0.19, 0.88),
            (-0.28, 0.19, 0.88),
            smooth=True,
        )
        m.quad(
            cloak_mat,
            (-0.28, 0.19, 0.88),
            (0.28, 0.19, 0.88),
            (0.22, 0.13, 1.44),
            (-0.22, 0.13, 1.44),
            smooth=True,
        )

    with rig.joint("head", "spine", (0.0, 0.0, 1.52)) as m:
        m.rod("SkinWarm", (0, 0, 1.48), (0, 0, 1.57), 0.055, 8)
        m.ball("SkinWarm", (0.0, -0.01, 1.66), (0.105, 0.115, 0.13), 12, 10)
        # Fur-trimmed winter wool cap
        m.ball(cloak_mat, (0.0, 0.01, 1.72), (0.118, 0.128, 0.10), 12, 8)
        m.profile("WitcherFur", (0, 0, 1.67), (0, 0, 1), [(0, 0.122), (0.05, 0.126)], n=12, cap=False)

    for s, side in SIDES:
        x = 0.11 * s
        knee = V_HIP - V_THIGH
        with rig.joint("thigh" + side, "pelvis", (x, 0.0, V_HIP)) as m:
            m.rod(tunic_mat, (x, 0.0, V_HIP), (x, 0.0, knee), 0.088, 10, 0.070)
        with rig.joint("calf" + side, "thigh" + side, (x, 0.0, knee)) as m:
            m.rod("BootLeather", (x, 0.0, knee), (x, 0.0, V_ANKLE), 0.068, 10, 0.052)
        with rig.joint("foot" + side, "calf" + side, (x, 0.0, V_ANKLE)) as m:
            m.box("BootLeather", (x, -0.05, 0.04), (0.11, 0.25, 0.08))

        ax = 0.23 * s
        with rig.joint("upperarm" + side, "spine", (ax, 0.0, 1.42)) as m:
            m.rod(tunic_mat, (ax, 0.0, 1.42), (ax, 0.0, 1.14), 0.062, 8, 0.052)
        with rig.joint("lowerarm" + side, "upperarm" + side, (ax, 0.0, 1.14)) as m:
            m.rod(tunic_mat, (ax, 0.0, 1.14), (ax, 0.0, 0.88), 0.050, 8, 0.042)
        with rig.joint("hand" + side, "lowerarm" + side, (ax, 0.0, 0.88)) as m:
            m.ball("SkinWarm", (ax, -0.01, 0.84), (0.042, 0.048, 0.055), 8, 6)

    arm_obj = rig.bind(lib, f"{name}_Armature")

    # Export shared humanoid MotionBank once on the primary Villager rig
    if name == "NordicVillager":
        def sample_villager(clip_name, t, period, _speed):
            span = 0.0 if clip_name.startswith("idle") else V_SPAN
            ph = t * tau
            moving = span / V_SPAN
            hip = Vector((0.0, -0.032 - 0.022 * cos(ph * 2.0) * moving, 0.0))
            ang = {
                "pelvis": Quaternion(),
                "spine": Quaternion((0, 1, 0), 0.08 * sin(ph) * moving)
                @ Quaternion((1, 0, 0), 0.04 + 0.02 * cos(ph * 2.0) * moving),
                "head": Quaternion((0, 1, 0), -0.09 * sin(ph + 0.1))
                @ Quaternion((1, 0, 0), -0.03 + 0.02 * sin(ph * 2.0)),
            }
            feet_p, feet_v = [], []
            for s, side in SIDES:
                pt = _villager_foot(t, span, s)
                delta = 0.5 / period
                vel = (_villager_foot(t + delta, span, s) - _villager_foot(t - delta, span, s)) * FPS
                feet_p.append(pt)
                feet_v.append(vel)
                drop = V_HIP + hip.y - pt.y
                r = min((V_THIGH + V_SHIN) * 0.996, (drop * drop + pt.z * pt.z) ** 0.5)
                cos_k = max(-1.0, min(1.0, (V_THIGH**2 + V_SHIN**2 - r**2) / (2.0 * V_THIGH * V_SHIN)))
                knee = pi - acos(cos_k)
                thigh = atan2(-pt.z, drop) - 0.5 * knee
                swing = cos(ph) * s * moving
                ang["thigh" + side] = Quaternion((1, 0, 0), thigh)
                ang["calf" + side] = Quaternion((1, 0, 0), knee)
                ang["foot" + side] = Quaternion((1, 0, 0), -knee - thigh)
                ang["upperarm" + side] = Quaternion((1, 0, 0), 0.12 + 0.42 * swing)
                ang["lowerarm" + side] = Quaternion((1, 0, 0), -0.28 + 0.10 * swing)
                ang["hand" + side] = Quaternion((1, 0, 0), -0.05)
            return hip, ang, feet_p, feet_v

        _write_motion_bank(
            lib.folder / "villager",
            list(rig.joints.keys()),
            [
                ("idle_01", "idle", 0.0, 90, 2),
                ("walk_01", "steady", V_SPAN * FPS / V_PERIOD, V_PERIOD, 8),
            ],
            sample_villager,
        )
    return arm_obj


def build(lib):
    build_kelpie_rider(lib)
    build_villager(lib, "NordicVillager", "TunicWool", "TunicSlate")
    build_villager(lib, "NordicMerchant", "TunicRusset", "WitcherCloak")
