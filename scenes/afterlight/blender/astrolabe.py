"""Tide Observatory. An inhabited tower carrying a public astronomical clock."""

from math import cos, pi, sin, sqrt, tau
from random import Random

from mathutils import Vector

from garden import Z
from geometry import Mesh, frame


def radial(a, r, z):
    return Vector((r * sin(a), -r * cos(a), z))


def width(t):
    return 8.9 + 12 * (1 - t) ** 3 + 5.4 * t**5 + 0.21 * sin(t * pi * 12)


def shaft(lib):
    m = Mesh("Astrolabe", horizon=True)
    rng = Random(9286)
    levels = 39
    step = 3.5
    high = levels * step
    m.profile("Shade", (0, 0, -0.4), Z, [(i * step, width(i / levels)) for i in range(levels + 1)], 96)
    # Tidal terraces. The lower half is a hotel. The crown houses the transit authority.
    for i in range(levels):
        r, top = width(i / levels), width((i + 1) / levels)
        z = step * i
        m.profile(
            "Enamel",
            (0, 0, z),
            Z,
            [(0, r), (0.064, r + 0.79), (0.516, r + 0.84), (0.685, r + 0.55), (0.735, r - 0.23)],
            72,
            False,
        )
        if i in [0, 1, 3, 18, 19, 22, 32, 36, 37]:
            m.hoop("Mint" if i < 32 else "Gold", (0, 0, z + 0.331), Z, r + 0.859, 0.112, 96, 6)
        # Model the mullions and window reveals individually.
        cells = 60 if i < 8 else 40
        for k in range(cells):
            a = tau * (k + 0.5) / cells
            m.transform = frame((0, 0, 0), a)
            spacing = tau * 0.5 * (r + top) / cells
            tilt = -(r - top) / step
            axis = (tilt, 0, 0)
            ink = rng.choices(["Dusk", "Home", "Window", "Paper", "Glass"], [22, 10, 19, 6, 43])[0]
            m.box(
                ink,
                (0, -0.5 * (r + top) - 0.165, z + 1.967),
                (spacing * 0.861, 0.147, 2.28),
                rotation=axis,
            )
            m.box(
                "Nickel",
                (-0.5 * spacing, -0.5 * (r + top) - 0.203, z + 1.904),
                (0.118, 0.467, 3.41),
                rotation=axis,
            )
            if (k - i) % 4 == 0:
                m.box(
                    "Iron",
                    (0, -0.5 * (r + top) - 0.334, z + 2.349),
                    (spacing - 0.077, 0.204, 0.079),
                    rotation=axis,
                )
        m.transform = frame((0, 0, 0))
    for k in range(8):
        a = k * pi / 4
        for handed in [-1, 1]:

            def cable(u, r, delta=0, a=a, handed=handed):
                return radial(a + handed * (u * 0.875 - 0.243 + delta), width(u) + r, high * u)

            m.tube("Petrol", [cable(i / 80, 1.77) for i in range(81)], 0.76, 12, caps=True)
            m.tube("Ice" if k % 2 else "Ocean", [cable(i / 80, 2.519) for i in range(81)], 0.105, 8)
            m.tube("Steel", [cable(i / 80, 2.18, 0.051) for i in range(81)], 0.194, 8)
            for i in range(18):
                u = (i + 0.5) / 18
                m.rod("Brass", cable(u, 0.12), cable(u, 1.8), 0.336, 10)
    # Broad public gallery below the clock.
    m.profile(
        "Iron",
        (0, 0, high - 0.91),
        Z,
        [
            (0, 14.0),
            (1.27, 19.0),
            (3.81, 23.6),
            (4.43, 23.7),
            (5.41, 21.22),
            (10.04, 21.22),
            (11.0, 23.08),
            (11.83, 23.2),
            (13.0, 18.0),
        ],
        128,
    )
    for i in range(96):
        a = i * tau / 96
        m.transform = frame((0, 0, high - 0.91), a)
        m.box("Home" if i % 4 else "Paper", (0, -21.266, 7.68), (1.165, 0.171, 4.39))
        m.box("Enamel", (0.688, -21.376, 7.777), (0.127, 0.438, 5.45))
        m.beam("Steel", (0, -15.07, -0.63), (0, -23.44, 3.438), 0.326, 0.468)
        m.beam("Brass", (0, -17.793, 13.8), (0, -22.884, 11.93), 0.26, 0.341)
        if i % 3 == 0:
            m.beam("Gold", (0, -15.18, -1.02), (0, -23.56, 3.25), 0.143, 0.151)
    m.transform = frame((0, 0, 0))
    for z, r, mat, size in [
        (3.844, 23.69, "Flame", 0.143),
        (4.175, 23.69, "Gold", 0.135),
        (7.02, 21.647, "Iron", 0.175),
        (11.31, 23.159, "Ice", 0.211),
        (14.17, 14.45, "Nickel", 0.22),
    ]:
        m.hoop(mat, (0, 0, high - 0.91 + z), Z, r, size, 160, 8)
    for k in range(4):
        m.transform = frame((0, 0, 0), pi / 2 * k)
        m.box("Ink", (0, -14.406, 97.52), (7.3, 1.627, 34.27), 1.0, 4)
        for side in [-1, 1]:
            m.box("Ice", (3.23 * side, -15.268, 98.071), (0.185, 0.152, 30.07))
            for z in [85.66, 92.667, 103.274, 109.853]:
                m.box("Steel", (2.452 * side, -12.42, z), (0.526, 5.15, 0.677))
        for i, letter in enumerate("潮汐局"):
            m.text(
                "Cream", letter, (0, -15.329, 108.87 - i * 7.657), 5.616, 6.0, depth=0.188, font="han"
            )
        m.text("Mint", "T I D E", (0, -15.33, 86.358), 5.011, 1.454, depth=0.14)
    lib.model("observatory", m)


def clock(lib):
    # A suspended sun surrounded by a tilted armillary sphere and twin crescents.
    m = Mesh("Armillary", horizon=True)
    m.profile(
        "Steel",
        (0, 0, 0),
        Z,
        [(0, 15.0), (2.14, 15.0), (2.67, 9.0), (3.15, 9.0), (3.738, 7.0), (5.36, 7.0)],
        96,
    )
    m.hoop("Gold", (0, 0, 3.82), Z, 7.093, 0.21, 96, 10)
    for side in [-1, 1]:
        for i in range(3):
            path = []
            for j in range(81):
                u = j / 80
                x = side * (13.5 + 9.726 * sin(u * pi * 1.25) + 1.17 * i)
                path.append(Vector((x, (i - 1) * 5.797 * (1 - u * 0.86), 1.0 + 56.32 * u - 4 * i)))
            m.tube(
                "Petrol" if i else "Iron",
                path,
                [1.51 - 0.92 * (j / 80) for j in range(81)],
                20,
                caps=True,
            )
            m.tube(
                "Mint" if i == 0 else "Gold",
                [p + Vector((side * (1.49 - 0.91 * j / 80), 0, 0)) for j, p in enumerate(path)],
                0.157,
                10,
            )
            m.ball("Scarlet", path[-1], 0.638, 20, 12)
            if not i:
                m.rod("Steel", path[-1], path[-1] + Z * 7.59, 0.336, 12, 0.077)
    center = Vector((0, 0, 27.34))
    for r, axis, mat, t in [
        (19.787, (0.034, 1, 0.135), "Gold", 0.693),
        (17.673, (0.446, 0.457, 0.647), "Ice", 0.518),
        (14.16, (-0.6, 0.29, 0.59), "Ocean", 0.383),
        (11.729, (0.16, 0.42, -0.156), "Cream", 0.342),
    ]:
        m.hoop("Brass", center, axis, r, t, 196, 16)
        m.hoop(mat, center, axis, r + t, 0.158, 196, 8)
        m.hoop(mat, center, axis, r - t, 0.124, 196, 8)
    for k in range(60):
        a = tau * k / 60
        m.transform = frame(center, (0, a, 0))
        m.box(
            "Gold" if k % 5 == 0 else "Nickel",
            (0, -0.492, 18.907),
            (0.34, 0.58, 2.81 if k % 5 == 0 else 1.227),
        )
        if k % 10 == 0:
            m.ball("Ice", (0, 0, 20.23), 0.801, 20, 12)
    m.transform = frame((0, 0, 0))
    m.ball("Tea", center, 6.116, 64, 36)
    for i in range(25):
        z = (i - 12) * 0.48
        m.hoop("Gold" if i % 4 else "Cream", center + Z * z, Z, sqrt(6.166**2 - z * z), 0.138, 96, 8)
    for a in [0, pi / 2, pi, 3 * pi / 2]:
        m.rod("Iron", center + radial(a, 19.68, 0), center + radial(a, 24.716, 0), 0.392, 24, 0.071)
    lib.model("observatory", m)


def build(lib):
    shaft(lib)
    clock(lib)
    g = lib.group("Observatory").add("Astrolabe").add("Armillary", (0, 0, 147.21))
    g.lamp((0, 0, 174.55), "ffae56", 1248.0, 38, 0.975)
    for i in range(8):
        a = i * tau / 8
        g.lamp(
            radial(a, 20.1, 122.15), "38cfff", 377.0, 22, 0.622, target=radial(a, 17.0, 140.0), cone=52
        )
