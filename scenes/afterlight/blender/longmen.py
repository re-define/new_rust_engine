"""Longmen exchange. A winding illuminated sea dragon around a signal mast."""

from functools import lru_cache
from math import cos, pi, sin, sqrt, tau

from mathutils import Vector

from geometry import Mesh, frame

Z = Vector((0, 0, 1))
ROOF = 115.0
HEAD = -0.57


def point(t):
    a = HEAD + t * (9.82 - 0.62 * t)
    r = 17.81 + 3.05 * sin(10.0 * t) - 8.5 * t**4
    z = 40 - 68 * t + 6.47 * sin(10 * t) + 1.2 * sin(19 * t)
    return Vector((r * cos(a), r * sin(a), z))


@lru_cache(maxsize=32768)
def rib(t):
    p = point(t)
    axis = (point(t + 1e-4) - point(t - 1e-4)).normalized()
    top = (Z + Vector((p.x, p.y, 0)).normalized() * 0.51).normalized()
    side = axis.cross(top).normalized()
    return p, side.cross(axis), side, 3.27 - 0.38 * t - 2.57 * t**3


def skin(t, a, h=0):
    p, up, right, r = rib(t)
    return p + (up * cos(a) + right * sin(a)) * (r + h)


def spine(m):
    # Ring spacing follows the length of the conical helix. Orient the dorsal
    # keel towards the outer edge of a turn, like a banked train.
    loops, n = 216, 48
    start = m.push(skin(i / loops, j * tau / n) for i in range(loops + 1) for j in range(n))
    for i in range(loops):
        for j in range(n):
            a = start + i * n + j
            b = start + i * n + (j + 1) % n
            m.face("Velvet" if cos(j * tau / n) > -0.7 else "Brass", (a, b, b + n, a + n), True)
    m.face("Velvet", reversed(range(start, start + n)))
    m.face("Brass", range(start + loops * n, start + (loops + 1) * n))

    for side in [-1, 1]:
        for a, mat, r in [(2.29, "Gold", 0.086), (2.38, "Brass", 0.126), (0.31, "Ice", 0.052)]:
            m.tube(mat, [skin(0.008 + i / 242, side * a, 0.18) for i in range(234)], r, 8)
    for i in range(52):
        t = 0.03 + i * 0.01812
        w = (1 - 0.63 * t * t) * (0.76 + 0.24 * (i % 2))
        points = [
            skin(t + 0.0126 * f * f, 0, w * (3.3 * f - 0.2)) for f in [0, 0.21, 0.43, 0.68, 0.85, 1]
        ]
        m.tube(
            "Aquamarine", points, [w * q for q in (0.69, 0.77, 0.62, 0.38, 0.17, 0.015)], 12, caps=True
        )
        m.tube(
            "Gold",
            [
                skin(t + 0.0126 * f * f - 0.0031 * (1 - f), 0, w * (3.3 * f - 0.17))
                for f in [0.1, 0.4, 0.6, 0.86, 1]
            ],
            0.081 * w,
            6,
        )


def scales(m):
    # Staggered die-stamped plates. The illuminated edge follows the actual
    # curved lip, so it can occlude and foreshorten independently of the body.
    sections = 105
    for row in range(sections):
        u = 0.01 + row * 0.97 / sections
        n = 16 if u < 0.685 else 12 if u < 0.875 else 8
        for j in range(n):
            az = (j + 0.5 * (row % 2)) * tau / n
            q = cos(az)
            tint = 0.4 * cos(az) + 0.34 * sin(29 * u + az * 1.6) + 0.27 * sin(row * 0.25 - az * 3)
            mat = (
                "Frost"
                if tint > 0.51
                else "Aquamarine"
                if tint > 0.06
                else "Jewel"
                if tint > -0.34
                else "Petrol"
            )
            lip = "Brass" if (j + row) % 5 else "Aquamarine"
            if q < -0.71:
                mat = "Silk" if row % 3 else "Apricot"
                lip = "Gold" if row % 4 == 0 else "Brass"
            elif (j * 21 + row * 3) % 73 < 4:
                mat = "Ice"
            pts = []
            for i in range(5):
                f = i / 4
                for k in range(7):
                    v = k / 3 - 1
                    t = u + f * (0.00761 + 0.0066 * sqrt(max(0, 1 - abs(v) ** 1.65)))
                    h = (0.014 + 0.21 * f + 0.104 * sin(pi * f) * (1 - v * v)) * (1 - 0.73 * t**3)
                    pts.append(skin(t, az + pi * v / n, h))
            base = m.push(pts)
            for i in range(4):
                for k in range(6):
                    a = base + 7 * i + k
                    m.face(mat, (a, a + 1, a + 8, a + 7), True)
            m.tube(lip, pts[-7:], 0.051 * (1 - 0.71 * u**3), 6)


def face(m):
    m.transform = frame(point(0), (0.15, 0, HEAD - 0.58))
    m.ball("Celadon", (0, -0.9, 0.4), (4.04, 5.18, 3.94), 56, 34)
    m.ball("Opal", (0, -5.86, 0.19), (2.70, 4.28, 1.71), 48, 28)
    m.ball("Celadon", (0, -8.42, 0.513), (3.01, 2.5, 1.63), 48, 26)
    m.ball("Opal", (0, -5.24, -2.89), (2.46, 5.16, 0.88), 40, 24, (0.13, 0, 0))
    m.ball("Ink", (0, -6.23, -1.76), (2.18, 3.90, 0.57), 40, 24, (0.14, 0, 0))
    m.ball("Brass", (0, -5.76, 1.75), (0.44, 3.81, 0.36), 34, 20)
    m.hoop("Gold", (0, -5.20, 2.93), (0, -0.86, 0.5), 0.859, 0.165, 40, 10)
    m.ball("Scarlet", (0, -5.21, 2.94), 0.671, 36, 18)
    for s in [-1, 1]:

        def lash(mat, points, widths, n=14, s=s):
            m.tube(mat, [(s * x, y, z) for x, y, z in points], widths, n, caps=True)

        # Hinged brass cheeks, recessed eyes, outriggers and a floating jaw.
        m.ball("Celadon", (s * 2.67, -2.6, -0.61), (1.294, 2.83, 1.39), 36, 22, (0.2, 0, s * 0.16))
        p = Vector((s * 3.24, -3.19, 1.24))
        n = Vector((s * 0.71, -0.696, 0.18)).normalized()
        m.ball("Ink", p, 1.315, 36, 24)
        m.hoop("Brass", p + n * 0.56, n, 1.331, 0.20, 48, 10)
        m.hoop("Gold", p + n * 0.94, n, 0.964, 0.157, 44, 10)
        m.ball("Flame", p + n * 1.01, 0.813, 36, 24)
        m.ball("Ink", p + n * 1.662, (0.317, 0.327, 0.68), 36, 24)
        m.ball("Cream", p + n * 1.83 + 0.44 * Z, 0.19, 20, 12)
        lash(
            "Ice",
            [
                (2.18, -5, 1.72),
                (3.16, -4.26, 2.42),
                (4.18, -3.25, 3.12),
                (4.94, -2.12, 3.51),
                (5.85, 0.76, 3.44),
                (6.72, 1.95, 4.73),
            ],
            [0.24, 0.438, 0.58, 0.47, 0.29, 0.011],
        )
        lash(
            "Brass",
            [
                (1.81, -5.6, 1.49),
                (2.84, -4.85, 1.93),
                (4.44, -3.24, 2.84),
                (5.41, -1.84, 3.07),
                (6.23, 0.52, 3.01),
            ],
            [0.11, 0.19, 0.23, 0.19, 0.021],
        )
        m.ball("Ink", (s * 1.21, -10.48, 1.12), (0.71, 0.26, 0.473), 28, 14, (-0.44, 0, s * 0.28))
        m.hoop("Brass", (s * 1.21, -10.52, 1.14), (s * 0.38, -0.81, 0.37), 0.641, 0.14, 34, 8)
        lash(
            "Gold",
            [
                (0.05, -10.66, -0.21),
                (1.81, -10.09, -0.63),
                (2.473, -8.36, -0.392),
                (2.65, -6.41, -0.71),
                (2.48, -4.41, -1.35),
                (3.94, -2.45, -0.98),
                (4.11, -0.41, 0.23),
            ],
            0.142,
        )
        for k in range(6):
            y = -8.87 + k * 0.931
            h = 2.24 if k == 0 else 0.98
            m.rod(
                "Silk",
                (s * 2.008, y, -0.448),
                (s * 2.07, y + 0.23, -0.448 - h),
                0.41 if k == 0 else 0.302,
                16,
                0.015,
            )
        lash(
            "Frost",
            [
                (2.83, -0.38, -1.06),
                (2.87, -2.84, -2.16),
                (2.53, -5.17, -3.26),
                (1.93, -8.3, -3.54),
                (0.75, -10.27, -3.13),
                (0.02, -10.34, -2.96),
            ],
            [1.12, 0.844, 0.423, 0.416, 0.265, 0.175],
        )
        # Paired asymmetric branches, with gold sleeves and illuminated tips.
        lash(
            "Brass",
            [
                (2.1, -0.14, 2.5),
                (2.68, 1.54, 5.82),
                (3.26, 3.57, 7.06),
                (4.8, 5.96, 8.11),
                (5.47, 7.78, 8.02),
                (5.86, 10.25, 9.1),
            ],
            [0.91, 0.821, 0.63, 0.572, 0.431, 0.023],
            20,
        )
        for start, end in [
            ((2.71, 1.75, 5.9), (2.62, 1.12, 9.87)),
            ((4.02, 4.73, 7.72), (5.67, 4.95, 11.23)),
            ((5.45, 7.74, 8.12), (6.83, 8.01, 10.72)),
        ]:
            mid = Vector(start).lerp(Vector(end), 0.662)
            mid.y -= 0.491
            lash("Gold", [start, mid, end], [0.414, 0.256, 0.015])
        m.hoop("Gold", (s * 2.487, 0.87, 4.52), (s * 0.2, 0.47, 1), 0.917, 0.147, 42, 8)
        # Flames of the mane swept back over the end of the helix.
        for k in range(8):
            a = 0.6 - 0.307 * k
            d = Vector((cos(a), 0, sin(a)))
            c = Vector((2.12, -1.2, 0.21)) + 1.08 * d
            stem = c + 2.26 * d + Vector((0, 1.89, 0.25))
            tip = (
                stem
                + Vector((2.86 + 0.97 * cos(k * 1.3), 6.14 + 1.81 * sin(k * 2), 1.516 - 0.067 * k))
                + 1.13 * d
            )
            lash(
                ("Opal", "Aquamarine", "Ice", "Celadon")[k % 4],
                [c, stem, stem.lerp(tip, 0.32) + 0.34 * d, stem.lerp(tip, 0.643) - 0.67 * Z, tip],
                [1.231, 0.941, 0.763, 0.356, 0.016],
            )
            m.hoop("Brass", (s * stem.x, stem.y, stem.z), (s * d.x, 1, d.z), 0.948, 0.104, 30, 8)
        # The cheek vents and the spine rail carry power to the luminous edge.
        for k in range(5):
            y = -1.99 + 0.459 * k
            z = 0.115 + 0.217 * k
            lash(
                "Brass",
                [
                    (3.63, y - 0.26, z - 1.855),
                    (4.012, y - 0.16, z - 1.153),
                    (4.245, y + 0.18, z - 0.586),
                    (4.693, y + 0.433, z + 0.268),
                ],
                [0.047, 0.118, 0.131, 0.054],
            )
            lash(
                "Mint",
                [(3.77, y - 0.246, z - 1.72), (4.103, y - 0.11, z - 1.12), (4.461, y + 0.37, z - 0.46)],
                [0.052, 0.074, 0.045],
            )
        for k in range(4):
            y = -5.6 - k * 0.53
            lash(
                "Brass",
                [
                    (0.11, y, 1.827),
                    (0.64, y + 0.05, 1.895),
                    (1.44, y + 0.42, 1.51),
                    (2.46, y + 0.73, 0.716),
                ],
                0.072,
            )
        lash(
            "Gold",
            [
                (0.4, -3.64, 3.31),
                (1.16, -2.47, 3.993),
                (1.217, -1.025, 4.252),
                (1.53, 0.523, 3.921),
                (1.58, 1.462, 3.515),
            ],
            0.081,
        )
        # Fine, flexible luminous whiskers with a single recurved tip.
        path = []
        for i in range(65):
            f = i / 64
            path.append(
                (
                    2.5 + 9.7 * f + 1.93 * sin(f * pi),
                    -8.91 - 4.36 * sin(f * pi) + 11.8 * f**2,
                    -0.14 + 1.787 * sin(2.17 * pi * f) + f * 2.211,
                )
            )
        lash("Gold", path, [0.214 - 0.166 * i / 64 for i in range(65)], 12)
        for k in range(4):
            x = 0.23 + 0.49 * k
            lash(
                ("Gold", "Brass", "Silk", "Brass")[k],
                [
                    (x, -8.91, -3.51),
                    (x * 1.23, -8.32, -4.66),
                    (x * 1.62, -6.71, -6.63),
                    (x * 1.73, -5.68, -8.5 + k * 0.53),
                ],
                [0.389, 0.36, 0.251, 0.014],
            )


def exchange(lib):
    m = Mesh("ExchangeStack", horizon=True)
    # Faired octagonal roof bands flare outside the tower's curtain wall.
    # Narrow floors leave room for the ascending helix and the tail clamp.
    m.profile(
        "Shade",
        (0, 0, 0),
        Z,
        [
            (0, 21),
            (6, 21),
            (8, 18),
            (29, 18),
            (31, 15),
            (59, 15),
            (60, 10),
            (80, 10),
            (83, 6),
            (123, 6),
        ],
        48,
    )
    for z, r, n in [(1, 21, 2), (9, 18, 6), (32, 15, 8), (61, 10, 6), (84, 6, 10)]:
        for i in range(n):
            h = z + i * 3.5
            m.profile("Iron", (0, 0, h), Z, [(0, r + 0.39), (0.52, r + 0.39), (0.70, r)], 48, False)
            for j in range(24):
                if (j * 77 + i * 83 + z) % 17 > 7:
                    continue
                m.transform = frame((0, 0, 0), tau * j / 24)
                mat = "Home" if i % 4 == 0 else "Aquamarine" if j % 7 else "Window"
                m.box(mat, (0, -r - 0.016, h + 1.73), (r * 0.22, 0.051, 1.37))
            m.transform = frame((0, 0, 0))
        for k in range(12):
            a = k * tau / 12
            m.transform = frame((0, 0, 0), a)
            m.box("Steel", (0, -r - 0.391, z + 1.75 * n), (0.743, 0.627, 3.5 * n), 0.154, 2)
            m.box("Brass", (0, -r - 0.728, z + 1.75 * n), (0.378, 0.062, 3.5 * n))
        m.transform = frame((0, 0, 0))
    for z, r in [(7, 23), (30, 22), (59.9, 18), (81.6, 12.21), (121, 7.12)]:
        m.profile(
            "Enamel",
            (0, 0, z),
            Z,
            [
                (-2, r * 0.778),
                (-1, r),
                (-0.75, r + 0.15),
                (0, r * 1.049),
                (0.24, r * 1.03),
                (1.17, r * 0.72),
            ],
            96,
        )
        m.hoop("Gold", (0, 0, z), Z, r * 1.049, 0.123, 96, 8)
        m.hoop("Ice", (0, 0, z - 0.89), Z, r, 0.101, 96, 8)
    for i in range(4):
        m.transform = frame((0, 0, 0), pi * i / 2)
        m.box("Ink", (0, -16.843, 45.415), (8.871, 2.84, 26.81), 0.971, 4)
        m.box("Brass", (0, -16.286, 45.417), (9.21, 2.74, 27.07), 0.51, 3)
        for j, ch in enumerate("龍門"):
            m.text("Ice", ch, (0, -18.38, 52.416 - j * 9.04), 7.41, 7.816, depth=0.151, font="han")
        m.text("Gold", "EXCHANGE", (0, -18.38, 36.21), 7.572, 1.72, depth=0.125)
        for s in [-1, 1]:
            m.box("Mint", (4.23 * s, -18.11, 45.44), (0.132, 0.18, 24.14))
    m.transform = frame((0, 0, 0))
    # Crown and gimbal for the relay pearl.
    center = Vector((-4, -13, ROOF + 31.82))
    m.rod("Iron", (0, 0, 121), (0, 0, 135.92), 3.08, 40, 0.987)
    for i in range(8):
        a = tau * i / 8
        m.beam(
            "Brass",
            (5.344 * cos(a), 5.344 * sin(a), 121),
            (2.65 * cos(a), 2.65 * sin(a), 129.114),
            0.341,
        )
        m.rod(
            "Mint", (2.65 * cos(a), 2.65 * sin(a), 129), (2.65 * cos(a), 2.65 * sin(a), 131), 0.171, 14
        )
    for s in [-1, 1]:
        m.beam("Brass", (s * 2, 0, 127), center + Vector((s * 3.16, 0, -4.186)), 0.59, 0.681, 0.15, 2)
        m.hoop("Brass", center, (0, 1, s * 0.68), 5.282, 0.157, 96, 10)
        m.hoop("Gold", center, (0, 1, s * 0.68), 5.04, 0.081, 96, 10)
    m.ball("Persimmon", center, 3.717, 80, 40)
    for k in range(-8, 9):
        z = 0.424 * k
        m.hoop("Gold", center + Z * z, Z, sqrt(3.747**2 - z**2), 0.079, 80, 8)
    lib.model("longmen", m)


def build(lib):
    exchange(lib)
    m = Mesh("DragonRelay", horizon=True)
    spine(m)
    scales(m)
    face(m)
    lib.model("longmen", m)
    g = lib.group("Longmen").add("ExchangeStack").add("DragonRelay", (0, 0, ROOF))
    g.lamp((-4, -13, ROOF + 31.82), "ff9148", 1167, 28, 2.14)
    g.lamp((18, -21, ROOF + 45), "ffcf94", 610, 23, 0.913, target=(12, -10, ROOF + 40), cone=45)
    g.lamp(
        (4, -21, ROOF + 42), "baffef", 332, 18, 1.3, target=(10, -13, ROOF + 39), cone=36, shadows=False
    )
    g.lamp(
        (10, -3, ROOF + 49),
        "36acff",
        520,
        25,
        1.045,
        target=(15, -9, ROOF + 41),
        cone=34,
        shadows=False,
    )
    g.lamp(
        (20, -14, ROOF + 29),
        "58deff",
        229,
        17,
        0.615,
        target=(13, -12, ROOF + 36),
        cone=32,
        shadows=False,
    )
    for k in range(7):
        t = (k + 1) / 8
        p = point(t) + Z * ROOF
        g.lamp((p.x * 1.39, p.y * 1.39, p.z + 6.83), "48ecff", 460, 21, 0.773, target=p, cone=53)
