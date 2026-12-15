"""Port Meridian towers, service podiums and the observatory at the end of Line 7."""

from math import cos, pi, sin, tau
from random import Random

from mathutils import Vector

from geometry import Mesh, frame

Z = (0, 0, 1)


def rooftop(m, width, z, seed):
    rng = Random(seed)
    m.box("Iron", (0, 0, z + 1.12), (width * 0.84, width * 0.76, 2.24), 0.29, 2)
    for i in range(4):
        x = rng.uniform(-0.33, 0.33) * width
        y = rng.uniform(-0.32, 0.32) * width
        h = rng.uniform(2.42, 6.87)
        m.box("Steel", (x, y, z + h * 0.5), (2.67, 2.66, h), 0.17, 2)
        for j in range(4):
            m.box("Iron", (x, y - 1.33, z + h - 0.3 - j * 0.22), (2.25, 0.15, 0.12))
    for x, y, h in [(-0.23, 0.21, 9), (0.25, 0, 12), (-0.2, -0.25, 6)]:
        p = Vector((x * width, y * width, z))
        m.rod("Steel", p, p + Vector((0, 0, h)), 0.29, 12, 0.082)
        m.rod("Scarlet", p + Vector((0, 0, h)), p + Vector((0, 0, h + 0.31)), 0.125, 12)
        for j in range(3):
            m.box("Iron", p + Vector((0, 0, h * 0.8 - j * 0.64)), (0.22, 1.82, 0.13))


def habitat(lib):
    m = Mesh("LanternTerrace", horizon=True)
    rng = Random(824)
    for section in range(4):
        z = section * 16
        r = 13.2 - section * 0.71
        m.box("Enamel", (0, 0, z + 7.94), (r * 2, r * 2, 16.1), 0.32, 3)
        m.box("Steel", (0, 0, z + 15.7), (r * 2 + 1.33, r * 2 + 1.33, 0.63), 0.16, 3)
        for side in range(4):
            m.transform = frame((0, 0, 0), pi * 0.5 * side)
            for col in [-1, 1]:
                x = col * (r - 1.5)
                m.box("Paving", (x, -r - 0.38, z + 8), (1.84, 0.9, 15.34), 0.12, 2)
                m.box("Iron", (x, -r - 0.85, z + 7.95), (0.38, 0.07, 15))
                m.box("Gold", (x, -r - 0.9, z + 13.4), (0.10, 0.04, 2.76))
            for j in range(5):
                floor = z + 3.14 * j
                m.box("Iron", (0, -r - 0.46, floor + 0.12), (r * 2, 0.98, 0.34), 0.095, 2)
                m.box("Steel", (0, -r - 0.92, floor + 1.03), (r * 1.7, 0.052, 0.09))
                for k in range(8):
                    x = (k - 3.5) * (r - 2.54) / 4
                    w = (r - 2.54) / 4
                    color = rng.choices(
                        ["Shade", "Mirror", "Dusk", "Window", "Home"], [42, 21, 15, 9, 13]
                    )[0]
                    m.box(color, (x, -r - 0.042, floor + 1.64), (w - 0.29, 0.106, 2.31))
                    m.box("Enamel", (x + w * 0.10, -r - 0.116, floor + 1.66), (0.073, 0.053, 2.32))
                    m.box("Iron", (x, -r - 0.102, floor + 2.31), (w, 0.08, 0.085))
                    if k % 2 == 0:
                        m.box("Steel", (x, -r - 0.92, floor + 0.55), (0.074, 0.072, 1.0))
                    if rng.random() < 0.22:
                        m.box("Paving", (x, -r - 0.51, floor + 0.8), (1.05, 0.52, 0.86), 0.074)
                        for l in range(4):
                            m.box(
                                "Enamel", (x, -r - 0.79, floor + 0.58 + l * 0.12), (0.82, 0.054, 0.05)
                            )
            m.box("Gold", (0, -r - 0.692, z + 15.79), (r, 0.075, 0.101))
        m.transform = frame((0, 0, 0))
    rooftop(m, 21, 64, 21)
    lib.model("towers", m)


def spine(lib):
    m = Mesh("Breakwater", horizon=True)
    rng = Random(921)
    for half in [-1, 1]:
        x = half * 6.76
        h = 90 + half * 8
        m.box("Enamel", (x, 0, h / 2), (12.89, 21, h), 0.87, 4)
        for s in range(2):
            m.transform = frame((x, 0, 0), pi * s)
            m.box("Steel", (0, -10.65, h - 0.1), (12.41, 1.24, 1.43), 0.28, 3)
            for k in range(4):
                m.box("Iron", (-5.64 + k * 3.76, -10.5, h * 0.5), (0.44, 0.91, h - 1), 0.12, 2)
            for k in range(3):
                for j in range(1, int(h / 3.52)):
                    tint = rng.choices(
                        ["Mirror", "Shade", "Dusk", "Window", "Home"], [41, 27, 12, 16, 4]
                    )[0]
                    m.box(tint, (-3.76 + k * 3.76, -10.53, j * 3.52 - 1.12), (3.47, 0.17, 2.76))
                    if j % 6 == 0:
                        m.box(
                            "Steel",
                            (-3.76 + k * 3.76, -10.78, j * 3.52 - 2.73),
                            (3.6, 0.52, 0.46),
                            0.091,
                        )
            m.box("Ice", (-5.64 * half * (-1) ** s, -11, h * 0.59), (0.153, 0.08, h * 0.73))
            for j in range(3):
                m.box("Ice", (0, -10.61, h - 1.55 - j * 0.45), (10.42, 0.125, 0.18))
        m.transform = frame((x + half * 6.5, 0, 0), pi * 0.5 * half)
        for k in range(7):
            x2 = (k - 3) * 2.85
            m.box("Steel", (x2, 0, h * 0.49), (0.56, 0.91, h * 0.976), 0.09, 2)
            m.box("Mirror", (x2 + 1.41, 0.145, h * 0.49), (2.44, 0.11, h * 0.95))
            if k % 3 == 0:
                m.box("Ocean", (x2, -0.47, h * 0.58), (0.21, 0.081, h * 0.81))
        for j in range(7):
            m.box("Enamel", (0, -0.32, j * 11.65 + 4.2), (20, 1.15, 0.68), 0.15, 3)
            m.box("Window", (0, -0.92, j * 11.65 + 4.2), (18.5, 0.07, 0.18))
        m.transform = frame((0, 0, 0))
    m.box("Cable", (0, 0, 39), (7.0, 18.0, 78), 0.4, 3)
    for j in range(5):
        m.box("Steel", (0, 0, 12 + 15 * j), (12, 22.4, 2.5), 0.57, 4)
        m.box("Ocean", (0, -11.18, 12 + 15 * j), (8, 0.14, 0.65))
    rooftop(m, 15, 81, 337)
    lib.model("towers", m)


def arcade(lib):
    m = Mesh("Exchange", horizon=True)
    m.box("Slate", (0, 0, 6), (57.4, 57.4, 12), 0.75, 4)
    m.box("Steel", (0, 0, 11.62), (58.1, 58.1, 0.9), 0.32, 2)
    for side in range(4):
        m.transform = frame((0, 0, 0), pi * 0.5 * side)
        for j in range(12):
            x = (j - 5.5) * 4.59
            m.box("Cement", (x, -28.6, 5.7), (0.95, 1.6, 11.36), 0.24, 3)
            m.box("Iron", (x, -29.45, 6.78), (0.27, 0.21, 8.49))
            if j < 11:
                m.box("Shade", (x + 2.29, -28.72, 4.9), (3.76, 0.17, 8.39))
                m.box(
                    "Window" if (side + j) % 5 == 0 else "Dusk",
                    (x + 2.29, -28.85, 8.16),
                    (3.53, 0.1, 1.82),
                )
                for k in range(2):
                    m.box("Steel", (x + 2.29, -28.99, 6.9 - k * 3.54), (3.65, 0.23, 0.18))
            if j % 3 == 0:
                m.box("Ice", (x, -29.58, 6.96), (0.18, 0.12, 7.25))
        m.box("Iron", (0, -29.31, 4.07), (56, 2.94, 0.44), 0.12, 2)
        m.box("Dusk", (0, -30.81, 4.06), (54, 0.085, 0.093))
    lib.model("towers", m)


def cylindrical(lib):
    rng = Random(2875)
    m = Mesh("KeelObservatory", horizon=True)
    m.profile(
        "Shade",
        (0, 0, -0.14),
        Z,
        [(0, 13), (7, 13), (14, 11), (36, 11), (52, 8.8), (69, 8.8), (73, 6.3), (82, 6.3)],
        64,
    )
    for j in range(20):
        r = 12.9 if j < 2 else 11.1 if j < 9 else 9.62 if j < 12 else 8.91
        z = 3.6 * j + 2.25
        m.profile(
            "Enamel",
            (0, 0, z - 0.44),
            Z,
            [(0, r), (0.08, r + 0.52), (0.5, r + 0.58), (0.67, r + 0.4), (0.76, r)],
            48,
            False,
        )
        if j in [3, 4, 9, 13, 17, 18]:
            m.hoop("Rose", (0, 0, z), Z, r + 0.59, 0.145, 80, 8)
        for k in range(36):
            a = k * tau / 36
            m.transform = frame((0, 0, 0), a)
            color = rng.choices(["Glass", "Mirror", "Dusk", "Lilac", "Home"], [24, 37, 16, 17, 6])[0]
            m.box(color, (0, -r - 0.04, z + 1.72), (r * 0.169, 0.14, 2.59))
            if k % 6 == 0:
                m.box("Steel", (0, -r - 0.29, z + 1.65), (0.38, 0.62, 3.77), 0.11)
        m.transform = frame((0, 0, 0))
    for k in range(3):
        m.rod("Iron", (0, 0, 72 + k * 3), (0, 0, 74 + k * 3), 8 - k * 0.6, 48)
        m.hoop("Gold", (0, 0, 73 + k * 3), Z, 8.1 - k * 0.6, 0.17, 64, 8)
    for k in range(32):
        a = tau * k / 32
        m.transform = frame((0, 0, 0), a)
        m.box("Steel", (0, -6.44, 77), (0.28, 0.49, 12.5), 0.074, 2)
    m.transform = frame((0, 0, 0))
    m.rod("Enamel", (0, 0, 80), (0, 0, 103), 2.7, 24, 0.38)
    m.rod("Scarlet", (0, 0, 103), (0, 0, 108), 0.32, 24, 0.13)
    lib.model("towers", m)

    # An open, edge-lit gyroscope. The negative space remains visible from either side.
    m = Mesh("MeridianGate", horizon=True)
    for s in [-1, 1]:
        m.box("Iron", (s * 11, 0, 15), (2.46, 5.28, 30), 0.57, 4)
        for y in [-3.1, 3.1]:
            m.beam("Steel", (s * 11, 0, 15), (s * 14, y, 29), 0.77, 0.77, 0.18, 2)
            m.beam("Iron", (s * 11, y, 0), (s * 11, y, 31), 0.83, 0.83, 0.14, 3)
        m.box("Scarlet", (s * 11, -3.55, 14), (0.24, 0.1, 26))
        m.box("Steel", (s * 12, 0, 28), (4.6, 7.6, 2.3), 0.42, 3)
    center = Vector((0, 0, 32))
    for y in [-2.2, 2.2]:
        for r, w, col in [
            (14, 0.52, "Iron"),
            (13.3, 0.14, "Scarlet"),
            (15.6, 0.37, "Steel"),
            (16.2, 0.19, "Flame"),
        ]:
            m.hoop(col, center + Vector((0, y, 0)), (0, 1, 0), r, w, 128, 12)
    for i in range(96):
        a = tau * i / 96
        d = Vector((cos(a), 0, sin(a)))
        m.transform = frame(center + d * 14.8, (0, -a, 0))
        m.box("Steel", (0, 0, 0), (1.66, 4.71, 0.16), 0.042)
        if i % 3 == 0:
            m.box("Gold", (0, -2.43, 0), (1.16, 0.26, 0.24))
    m.transform = frame((0, 0, 0))
    # A stylized sun cut into horizontal bands, supported by two radial struts.
    m.hoop("Gold", center, (0, 1, 0), 11.84, 0.136, 144, 10)
    for i in range(-12, 13):
        z = i * 0.78
        half = (10.08**2 - z * z) ** 0.5
        col = "Scarlet" if i < -4 else "Flame" if i < 4 else "Gold"
        m.box(col, (0, 0.05, 32 + z), (2 * half, 0.31, 0.61 + i * 0.009), 0.115, 2)
    m.box("Iron", (0, 1.02, 32), (2.24, 1.46, 28), 0.23, 2)
    lib.model("towers", m)


def build(lib):
    habitat(lib)
    spine(lib)
    arcade(lib)
    cylindrical(lib)
