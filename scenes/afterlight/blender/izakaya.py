"""Shio noodle bar. Counter, open kitchen, pendants, booths and table settings."""

from math import cos, pi, sin
from random import Random

from mathutils import Vector

import countertop
from geometry import Mesh, frame

Z = (0, 0, 1)


def seat(lib):
    m = Mesh("TurnerStool")
    m.profile(
        "Iron",
        (0, 0, 0),
        Z,
        [
            (0, 0.253),
            (0.02, 0.27),
            (0.036, 0.268),
            (0.052, 0.214),
            (0.082, 0.102),
            (0.116, 0.081),
            (0.16, 0.058),
            (0.61, 0.058),
            (0.628, 0.091),
            (0.663, 0.184),
        ],
        48,
    )
    m.hoop("Nickel", (0, 0, 0.044), Z, 0.243, 0.011, 48, 8)
    m.hoop("Chrome", (0, 0, 0.242), Z, 0.238, 0.017, 48, 10)
    for i in range(4):
        p = Vector((cos(pi * 0.5 * i), sin(pi * 0.5 * i), 0)) * 0.236
        m.rod("Nickel", (0, 0, 0.21), p + Vector((0, 0, 0.24)), 0.011, 12)
    m.rod("Brass", (0, 0, 0.651), (0, 0, 0.714), 0.246, 48)
    m.profile(
        "Satin",
        (0, 0, 0),
        Z,
        [
            (0.689, 0.232),
            (0.698, 0.251),
            (0.721, 0.258),
            (0.774, 0.252),
            (0.792, 0.239),
            (0.801, 0.208),
            (0.806, 0.11),
            (0.797, 0.05),
        ],
        64,
    )
    m.hoop("Red", (0, 0, 0.753), Z, 0.259, 0.005, 56, 6)
    for i in [-1, 1]:
        m.tube(
            "Brass",
            [
                (i * 0.158, 0.062, 0.67),
                (i * 0.212, -0.137, 0.674),
                (i * 0.214, -0.241, 0.687),
                (i * 0.212, -0.26, 0.724),
                (i * 0.194, -0.266, 1.02),
            ],
            0.017,
            12,
        )
    m.box("Satin", (0, -0.266, 0.982), (0.485, 0.099, 0.189), 0.041, 4, rotation=(0.124, 0, 0))
    lib.model("dining", m)

    m = Mesh("Banquette")
    m.box("Cedar", (0, 0, 0.17), (1.82, 0.69, 0.34), 0.078, 2)
    m.box("Velvet", (0, 0, 0.419), (1.81, 0.69, 0.18), 0.081, 3)
    m.box("Timber", (0, 0.305, 0.754), (1.87, 0.143, 1.01), 0.055, 2)
    for j in range(11):
        m.box(
            "Velvet",
            ((j - 5) * 0.16, 0.165, 0.809),
            (0.157, 0.18, 0.745),
            0.065,
            3,
            rotation=(-0.143, 0, 0),
        )
    m.box("Brass", (0, 0.301, 1.258), (1.88, 0.16, 0.042), 0.018)
    lib.model("dining", m)
    m = Mesh("DiningTable")
    m.box("Basalt", (0, 0, 0.047), (0.84, 0.55, 0.094), 0.025, 2)
    m.box("Iron", (0, 0, 0.374), (0.23, 0.19, 0.64), 0.063, 3)
    m.box("Brass", (0, 0, 0.701), (1.61, 0.93, 0.053), 0.021, 2)
    m.box("Timber", (0, 0, 0.757), (1.68, 0.96, 0.085), 0.037, 4)
    lib.model("dining", m)


def tableware(lib):
    m = Mesh("RamenSet")
    m.profile(
        "Bone",
        (0, 0, 0),
        Z,
        [
            (0.001, 0.07),
            (0.009, 0.07),
            (0.018, 0.065),
            (0.028, 0.096),
            (0.047, 0.119),
            (0.075, 0.135),
            (0.116, 0.144),
            (0.119, 0.14),
            (0.115, 0.137),
            (0.068, 0.123),
            (0.044, 0.104),
            (0.036, 0.078),
        ],
        52,
    )
    m.hoop("Cobalt", (0, 0, 0.106), Z, 0.144, 0.004, 56, 6)
    m.rod("AmberGlass", (0, 0, 0.078), (0, 0, 0.093), 0.131, 44)
    rng = Random(630)
    for i in range(16):
        x = rng.uniform(-0.07, 0.03)
        y = rng.uniform(-0.06, 0.06)
        m.tube(
            "Bamboo",
            [
                (x + j * 0.007, y + 0.011 * cos(j * 0.85 + i), 0.094 + 0.008 * sin(j * 0.57 + i))
                for j in range(12)
            ],
            0.0026,
            6,
        )
    m.ball("Bone", (-0.032, -0.036, 0.104), (0.043, 0.033, 0.018))
    m.ball("Postal", (-0.034, -0.034, 0.121), (0.021, 0.02, 0.004))
    for i in range(9):
        m.hoop(
            "Frond",
            (rng.uniform(0.009, 0.073), rng.uniform(0.015, 0.068), 0.105),
            Z,
            0.008,
            0.002,
            14,
            4,
        )
    for dx in [-0.006, 0.006]:
        m.rod("Cedar", (0.178 + dx, -0.117, 0.018), (0.206 + dx, 0.147, 0.008), 0.003, 9, 0.005)
    m.box("Nickel", (0.181, -0.071, 0.01), (0.056, 0.014, 0.017), 0.006, 2)
    m.rod("Ink", (-0.193, 0.05, 0.001), (-0.193, 0.05, 0.121), 0.041, 24, 0.044)
    m.rod("AmberGlass", (-0.193, 0.05, 0.121), (-0.193, 0.05, 0.122), 0.038, 24)
    m.hoop("Brass", (-0.193, 0.05, 0.121), Z, 0.042, 0.003, 32, 6)
    lib.model("dining", m)

    m = Mesh("Carafes")
    rng = Random(71)
    for i in range(7):
        h = rng.uniform(0.28, 0.49)
        r = rng.uniform(0.041, 0.067)
        x = (i - 3) * 0.153
        mat = rng.choice(["Cobalt", "AmberGlass", "Bottle", "Bone"])
        m.profile(
            mat,
            (x, 0, 0),
            Z,
            [
                (0, r * 0.85),
                (0.012, r),
                (0.03, r * 1.03),
                (h * 0.65, r),
                (h * 0.71, r * 0.94),
                (h * 0.78, r * 0.51),
                (h * 0.84, r * 0.38),
                (h, r * 0.38),
            ],
            24,
        )
        m.rod("Brass", (x, 0, h - 0.02), (x, 0, h + 0.014), r * 0.45, 20)
        m.rod("Bone" if i % 2 else "Red", (x, 0, h * 0.19), (x, 0, h * 0.55), r * 1.033, 24)
        m.box("Ink", (x, -r * 1.043, h * 0.36), (0.018, 0.0025, h * 0.24))
    lib.model("dining", m)
    m = Mesh("Pendant", cast=False)
    m.rod("Cable", (0, 0, 0), (0, 0, 1.24), 0.015, 11)
    m.profile(
        "Copper",
        (0, 0, 0),
        Z,
        [
            (-0.14, 0.31),
            (-0.11, 0.32),
            (-0.06, 0.253),
            (0.12, 0.18),
            (0.152, 0.119),
            (0.168, 0.067),
            (0.295, 0.067),
        ],
        48,
        False,
    )
    m.hoop("Brass", (0, 0, -0.131), Z, 0.313, 0.012, 40, 10)
    m.ball("Cream", (0, 0, -0.086), (0.127, 0.127, 0.165), 32, 14)
    for j in range(16):
        m.transform = frame((0, 0, 0), j * pi / 8)
        m.tube(
            "Iron",
            [(0.293, 0, -0.12), (0.201, 0, -0.264), (0.16, 0, -0.289), (0.123, 0, -0.301)],
            0.006,
            7,
        )
    m.transform = frame((0, 0, 0))
    m.hoop("Copper", (0, 0, -0.3), Z, 0.126, 0.009, 40, 7)
    lib.model("dining", m)
    lib.group("WarmPendant").add("Pendant").lamp((0, 0, -0.36), "ffb15e", 4.3, 4, 0.18, shadows=True)


def kitchen(lib):
    m = Mesh("ShioKitchen")
    for side in [-1, 1]:
        m.box("Cedar", (5.6 * side, 4.12, 1.94), (0.075, 8.21, 3.79))
        for j in range(33):
            m.box("Timber", (5.54 * side, 0.16 + j * 0.244, 1.34), (0.098, 0.13, 2.57), 0.026)
        m.box("Gold", (5.498 * side, 4.16, 0.27), (0.046, 8.18, 0.044))
    for i in range(29):
        m.box("Timber", ((i - 14) * 0.371, 4.15, 3.69), (0.114, 8.36, 0.255), 0.035, 2)
    for j in range(3):
        m.box("Iron", (0, 0.896 + j * 3.56, 3.502), (11.31, 0.15, 0.163), 0.041, 2)
    for x in [-3.16, 0.31, 3.78]:
        m.box("Paper", (x, 4.29, 3.688), (0.059, 7.98, 0.096))
    m.box("Cedar", (-1.03, 4.68, 0.573), (7.72, 0.91, 1.02), 0.048, 2)
    m.box("Brass", (-1.03, 4.69, 1.083), (7.95, 1.08, 0.076), 0.033, 2)
    m.box("Timber", (-1.03, 4.65, 1.161), (8.02, 1.13, 0.096), 0.042, 4)
    m.box("Gold", (-1.03, 4.201, 1.048), (7.75, 0.042, 0.04))
    for i in range(56):
        m.box("Timber", (-4.82 + i * 0.138, 4.212, 0.603), (0.083, 0.093, 0.776), 0.026)
    m.rod("Brass", (-4.7, 3.94, 0.34), (2.6, 3.94, 0.34), 0.028, 20)
    for i in range(5):
        m.rod("Brass", (-4.45 + i * 1.68, 4.21, 0.32), (-4.45 + i * 1.68, 3.94, 0.34), 0.021, 14)
    m.box("Iron", (-0.39, 7.62, 0.576), (9.37, 1.39, 1.04), 0.06, 2)
    m.box("Steel", (-0.39, 7.58, 1.13), (9.52, 1.45, 0.068), 0.027, 3)
    for i in range(9):
        x = -4.51 + i * 1.02
        m.box("Nickel", (x, 6.928, 0.573), (0.957, 0.164, 0.9), 0.046, 2)
        m.rod("Iron", (x - 0.325, 6.81, 0.876), (x + 0.327, 6.81, 0.876), 0.024, 12)
    m.box("Petrol", (0, 8.261, 2.28), (11, 0.14, 2.78))
    for i in range(4):
        z = 1.37 + i * 0.598
        for x in [-3.29, 3.29]:
            m.box("Cedar", (x, 7.92, z), (3.39, 0.61, 0.074), 0.023, 2)
            m.box("Gold", (x, 8.127, z + 0.065), (3.27, 0.046, 0.082))
    for i in range(7):
        m.box("Iron", ((i - 3) * 0.468, 8.112, 1.76), (0.131, 0.264, 1.14), 0.048, 2)
    m.hoop("Scarlet", (0, 7.851, 2.257), (0, 1, 0), 1.04, 0.054, 80, 12)
    m.hoop("Gold", (0, 7.814, 2.257), (0, 1, 0), 0.942, 0.018, 80, 10)
    m.text("Cream", "汐", (0, 7.794, 2.257), 1.27, 1.39, depth=0.065, font="han")
    for i in range(7):
        x = -4.47 + i * 1.166
        m.box("Ink", (x, 4.89, 2.978), (1.091, 0.1, 0.682), 0.027, 2)
        m.text(
            "Paper",
            ["招牌", "豚骨", "味噌", "海老", "牛肉", "冷面", "乌龙"][i],
            (x, 4.825, 3.05),
            0.82,
            0.312,
            font="han",
        )
        m.text(
            "Gold", f"{[48, 42, 39, 49, 51, 38, 16][i]}  C", (x, 4.821, 2.792), 0.41, 0.109, font="mono"
        )
    m.box("Brass", (-0.973, 4.88, 3.348), (8.31, 0.241, 0.081))
    for x in [-4.44, 2.47]:
        m.rod("Iron", (x, 4.88, 3.31), (x, 4.88, 3.74), 0.023, 12)
    lib.model("dining", m)


def screens(lib):
    m = Mesh("Screen")
    m.box("Cedar", (0, 0, 1.82), (2.77, 0.209, 3.64), 0.037, 2)
    m.box("Paper", (0, -0.117, 1.92), (2.48, 0.065, 2.76))
    for i in range(10):
        m.box("Timber", ((i - 4.5) * 0.27, -0.176, 1.92), (0.045, 0.09, 2.91), 0.008)
    for i in range(8):
        m.box("Timber", (0, -0.171, 0.53 + i * 0.396), (2.49, 0.083, 0.046), 0.009)
    for i in range(2):
        m.box("Iron", (0, -0.129, 0.14 + i * 0.23), (2.53, 0.069, 0.063), 0.016)
    lib.model("dining", m)
    m = Mesh("Noren")
    m.rod("Bamboo", (-2.84, 0, 3.16), (2.84, 0, 3.16), 0.032, 16)
    for j, ch in enumerate("汐见食堂"):
        x = (j - 1.5) * 1.26
        n = 23

        def p(k, t, x=x, n=n):
            return (
                x - 0.61 + 1.22 * k / n,
                0.05 * sin(k * 0.93 + t * 0.52),
                3.16 - t * 0.71 - 0.026 * sin(k * pi / n),
            )

        for i in range(n):
            m.quad("Red", p(i, 1), p(i + 1, 1), p(i + 1, 0), p(i, 0))
        m.text("Bone", ch, (x, -0.061, 2.797), 0.489, 0.487, font="han")
        m.box("Bone", (x, -0.066, 2.49), (1.199, 0.013, 0.018))
    lib.model("dining", m)


def build(lib):
    countertop.mascot(lib)
    countertop.steamer(lib)
    seat(lib)
    tableware(lib)
    kitchen(lib)
    screens(lib)
    g = lib.group("ShioDining").add("ShioKitchen").add("Noren", (0, 0.016, 0))
    for i in range(7):
        x = -4.099 + i * 1.039
        g.add("TurnerStool", (x, 3.47 + 0.105 * sin(i * 3.8), 0.067), sin(i * 2.51) * 13)
        if i % 3 != 2:
            g.add("RamenSet", (x, 4.477, 1.211), i * 5)
        if i % 2 == 0:
            g.add("WarmPendant", (x, 4.082, 2.537))
    for sign in [-1, 1]:
        g.add("Screen", (sign * 4.207, 0.04, 0.063))
        for i in range(3):
            for j in range(3):
                g.add("Carafes", (sign * 3.29 + (i - 1) * 1.077, 7.814, 1.41 + 0.598 * j))
        g.add("PotGreen", (sign * 4.3, -0.79, 0), sign * 33, 0.78)
        g.lamp(
            (sign * 3.25, 7.394, 2.164),
            "ff992d",
            6.4,
            3.48,
            0.17,
            target=(0, 7.394, 2.164),
            length=2.85,
        )
        g.lamp((sign * 3.41, 0.81, 1.83), "ff934b", 3.1, 3, 0.21)
    for y in [2.28, 5.619]:
        g.add("DiningTable", (4.275, y, 0.064))
        g.add("Banquette", (4.275, y - 0.89, 0.064), 180)
        g.add("Banquette", (4.275, y + 0.89, 0.064))
        for dx in [-0.373, 0.373]:
            g.add("RamenSet", (4.275 + dx, y - 0.182, 0.864))
            g.add("RamenSet", (4.275 + dx, y + 0.182, 0.864), 180)
        g.add("WarmPendant", (4.31, y, 2.37))
    for i in range(2):
        g.add("PotFern", (-4.86, 1.5 + i * 4.7, 0.067))
    g.add("Carafes", (-0.536, 4.969, 1.21))
    g.add("LuckyRelay", (-2.021, 4.586, 1.211), 9)
    g.add("FirstService", (1.177, 4.552, 1.211), -7)
    g.lamp((-2.317, 4.849, 1.641), "56ffd0", 0.58, 1.22, 0.099)
    g.lamp((1.271, 3.89, 2.405), "ffb767", 1.37, 1.91, 0.142, target=(1.098, 4.55, 1.287))
    g.lamp((0, 7.02, 2.128), "ff5422", 5, 4, 0.45)
    g.lamp(
        (-1.35, 5.93, 3.29), "ffbd90", 14, 6, 0.43, target=(-0.35, 5.93, 3.29), length=5.8, shadows=True
    )
    g.lamp((0.07, 1.57, 2.91), "ffa374", 8.1, 5.8, 0.42, target=(1, 1.57, 2.91), length=5.3)
