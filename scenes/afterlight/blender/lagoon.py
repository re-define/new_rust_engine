"""The tide garden. A live willow, lotus beds and an illuminated pedestrian crossing."""

from math import atan, cos, pi, sin, tau
from random import Random

from garden import Z, blade, bough, polar
from geometry import Mesh, frame
from mathutils import Vector


def willow(lib):
    rng = Random(810)
    m = Mesh("Salix", horizon=True, wind=True)

    def trunk(t):
        return Vector((0.48 * sin(t * 4), 0.32 * t - 0.11 * sin(t * 7), 4.88 * t))

    bough(
        m,
        [trunk(i / 34) for i in range(35)],
        [0.323 - 0.217 * t / 34 + 0.24 * (1 - t / 34) ** 8 for t in range(35)],
        42,
    )
    for k in range(11):
        axis = polar(k * 2.4)
        m.tube(
            "Bark",
            [
                axis * 0.965 - Z * 0.018,
                axis * 0.52 + Z * 0.137,
                trunk(0.119) + axis * 0.16,
                trunk(0.22),
            ],
            [0.027, 0.154, 0.19, 0.107],
            14,
        )
        origin = trunk(0.344 + 0.0577 * k)
        center = origin + axis * (2.1 - 0.073 * k) + Z * rng.uniform(1.029, 2.17)
        path = [
            origin.lerp(center, t / 11) + Z * sin(pi * t / 11) * 0.62 for t in range(12)
        ]
        bough(m, path, [0.163 - i * 0.01 for i in range(12)], 24)
        for b in range(4):
            a = k * 2.4 + (b - 1.5) * 0.627
            side = polar(a)
            lateral = Z.cross(side)
            start = path[6 + b]
            end = center + side * (1.85 - 0.067 * k) + Z * rng.uniform(0.61, 1.13)
            twig = [
                start.lerp(end, t / 13) + Z * sin(pi * t / 13) * 0.546
                for t in range(14)
            ]
            m.tube("Bark", twig, [0.072 - i * 0.0046 for i in range(14)], 9)
            for j in range(7):
                stem = twig[6 + j]
                lean = lateral * (
                    0.52 * (j % 2 - 0.5) + rng.uniform(-0.14, 0.14)
                ) + side * rng.uniform(0.17, 0.82)
                length = rng.uniform(1.1, min(stem.z - 0.4, 4.11))

                def strand(t, stem=stem, lean=lean, length=length, side=side):
                    return (
                        stem
                        + lean * (1 - (1 - t) ** 3)
                        + Z * (0.31 * sin(pi * t) - length * t * t)
                        + side * 0.087 * sin(t * 7.4)
                    )

                m.tube(
                    "Bark",
                    [strand(t / 11) for t in range(12)],
                    [0.018 - i * 0.00135 for i in range(12)],
                    6,
                )
                for i in range(21):
                    t = (i + rng.random()) / 21
                    d = polar(a + (-1 if i % 2 else 1) * rng.uniform(0.6, 1.85))
                    span = Z.cross(d) * rng.uniform(0.021, 0.047)
                    delta = d * rng.uniform(0.129, 0.237) - Z * rng.uniform(0.112, 0.28)
                    color = rng.choices(
                        ["Moss", "GoldLeaf", "Willow"], [0.29, 0.16 * t, 0.71]
                    )[0]
                    blade(m, color, strand(t), delta, span, 0.06, 0.035, 5, 0.51)
    lib.model("lagoon", m)


def lotus(lib):
    rng = Random(188)
    m = Mesh("LotusShoal")
    for i in range(23):
        d = polar(2.4 * i)
        p = d * (0.45 + 0.068 * i) + Z * rng.uniform(0.018, 0.05)
        r = rng.uniform(0.245, 0.445)
        # Radial vein fan, a raised lip and an actual cleft in each leaf.
        base = m.push([p])
        for j in range(33):
            a = i + j / 32 * 5.85
            v = polar(a)
            m.push(
                [
                    p
                    + v * (r * f)
                    + Z * ((0.024 + 0.009 * cos(7 * a)) * f**2 + 0.007 * (j % 2))
                    for f in [0.4, 0.85, 1]
                ]
            )
        for j in range(32):
            k = base + 1 + j * 3
            tone = "Lily" if i % 4 else "Moss"
            m.face(tone, (base, k, k + 3), True)
            for t in (0, 1):
                m.face(tone, (k + t, k + 1 + t, k + 4 + t, k + 3 + t), True)
    for j in range(4):
        u = polar(j * 2.4) * (0.19 + 0.34 * j)
        o = u + Z * rng.uniform(0.12, 0.36)
        m.rod("Emerald", u - Z * 0.11, o, 0.014, 10, 0.009)
        # Different openings around the same pool. The outer whorl catches
        # light along a rolled lip. The inner one rises around the seed head.
        opening = [0.94, 0.66, 1.11, 0.87][j]
        for k in range(23):
            f = k / 22
            d = polar(k * 2.4)
            side = Z.cross(d)
            root = o + d * 0.036
            width = 0.102 - 0.036 * f
            height = 0.156 + 0.098 * f + 0.065 * (1 - opening)
            start = len(m.verts)
            for a in range(13):
                t = a / 12
                curve = sin(pi * t)
                along = (0.265 - 0.216 * f) * opening * t + (0.025 + 0.05 * f) * curve
                rise = (
                    height * (0.83 * t + 0.17 * t * t)
                    - 0.095 * opening * (1 - f) * t**4
                )
                for b in range(9):
                    w = (b - 4) * 0.25
                    arch = curve * (0.031 * w**2 + 0.003 * cos(3 * pi * w))
                    p = root + d * (along - arch * f) + Z * (rise + arch * (1 - f))
                    p += side * w * width * (0.028 + curve**0.73) * (1 - 0.16 * t)
                    m.push([p])
            for a in range(12):
                for b in range(8):
                    q = start + a * 9 + b
                    mat = "Ivory" if a < 3 or (k % 3 == 0 and a < 9) else "Blossom"
                    if a >= 10 or (b in (0, 7) and a >= 7):
                        mat = "LotusGlow"
                    m.face(mat, (q, q + 9, q + 10, q + 1), True)
        heart = o + Z * 0.119
        m.profile(
            "Apricot", heart, Z, [(-0.11, 0.023), (-0.014, 0.051), (0.026, 0.054)], 24
        )
        for k in range(36):
            d = polar(k * 2.4)
            anther = (
                heart
                + d * (0.066 + 0.011 * sin(k))
                + Z * (0.026 + 0.019 * sin(4.27 * k))
            )
            m.rod(
                "Apricot",
                heart - Z * 0.076 + d * 0.028,
                anther,
                0.0023,
                5,
                0.0011,
                False,
            )
            m.ball("Gold", anther, (0.005, 0.005, 0.009), 7, 4)
        for k in range(13):
            v = polar(2.4 * k) * (0.012 * k**0.5) + Z * 0.027
            m.ball("GoldLeaf", heart + v, 0.0053, 6, 4)
    lib.model("lagoon", m)
    lib.group("FloatingLotus").add("LotusShoal").lamp(
        (0, 0, 0.532), "ffa790", 1.85, 2.46, 0.211
    )


def basin(lib):
    m = Mesh("ReflectionPool", horizon=True)
    m.profile(
        "Basalt",
        (0, 0, 0),
        Z,
        [(0, 19.81), (0.24, 19.81), (0.31, 19.6), (0.35, 18.83), (0.14, 18.78)],
        192,
        False,
    )
    for j in range(96):
        a = tau * j / 96
        m.transform = frame(polar(a) * 19.31, a)
        m.box("Cement", (0, 0, 0.351), (1.034, 1.256, 0.14), 0.038, 2)
        if j % 3 == 0:
            m.box("Ice", (0.519, 0, 0.26), (0.041, 0.963, 0.072))
            m.box("Dusk", (-0.546, 0, 0.269), (0.07, 0.91, 0.031))
    m.transform = frame((0, 0, 0))
    m.hoop("Brass", (0, 0, 0.392), Z, 18.821, 0.047, 192, 7)
    m.profile(
        "Cement",
        (0, 0, 0),
        Z,
        [(0, 5.83), (0.58, 6.08), (0.64, 6.14), (0.765, 6.11), (0.816, 6.01)],
        96,
    )
    m.hoop("Gold", (0, 0, 0.563), Z, 6.09, 0.052, 144, 9)
    m.rod("Paving", (0, 0, 0.807), (0, 0, 0.865), 5.942, 96)
    lib.model("lagoon", m)

    m = Mesh("Tide", horizon=True, cast=False, indexed=True)
    start = m.push([polar(tau * i / 192) * 18.93 + Z * 0.209 for i in range(192)])
    center = m.push([Z * 0.209])
    for i in range(192):
        m.face("Lagoon", (center, start + i, start + (i + 1) % 192), True)
    lib.model("lagoon", m)

    # A self-supporting timber moon bridge with curved copper handrails.
    m = Mesh("MoonBridge", horizon=True)

    def deck(t):
        return Vector((0, -21.62 + t * 15.84, 0.194 + 0.66 * t + 1.24 * sin(pi * t)))

    for i in range(72):
        t = (i + 0.5) / 72
        slope = atan((0.66 + 1.24 * pi * cos(pi * t)) / 15.84)
        m.box(
            "Timber",
            deck(t) - Z * 0.071,
            (3.28, 0.216, 0.14),
            0.015,
            2,
            rotation=(slope, 0, 0),
        )
        if i % 6 == 2:
            m.box(
                "Brass",
                deck(t) - Z * 0.093,
                (3.57, 0.146, 0.147),
                0.035,
                2,
                rotation=(slope, 0, 0),
            )
        for s in [-1, 1]:
            m.box(
                "Iron",
                deck(t) + Vector((s * 1.28, 0, -0.32)),
                (0.25, 0.33, 0.417),
                rotation=(slope, 0, 0),
            )
            if i % 4 == 2:
                m.rod(
                    "Brass",
                    deck(t) + Vector((s * 1.324, 0, -0.006)),
                    deck(t) + Vector((s * 1.324, 0, 0.006)),
                    0.038,
                    10,
                )
    for s in [-1, 1]:
        x = s * 1.54
        for j in range(13):
            p = deck(j / 12) + Vector((x, 0, -0.278))
            m.profile(
                "Red",
                p,
                Z,
                [
                    (0, 0.128),
                    (0.24, 0.118),
                    (0.29, 0.13),
                    (0.37, 0.11),
                    (0.44, 0.093),
                    (1.236, 0.09),
                    (1.37, 0.11),
                    (1.43, 0.11),
                ],
                20,
            )
            m.rod("Brass", p + Z * 1.39, p + Z * 1.493, 0.117, 18, 0.075)
            m.ball(
                "Gold" if j % 3 == 0 else "Brass",
                p + Z * 1.526,
                (0.094, 0.094, 0.133),
                16,
                8,
            )
        for h, r, material in [
            (0.077, 0.062, "Red"),
            (0.61, 0.037, "Brass"),
            (0.98, 0.087, "Red"),
            (1.032, 0.044, "Gold"),
        ]:
            m.tube(
                material,
                [deck(i / 72) + Vector((x, 0, h)) for i in range(73)],
                r,
                12,
                caps=True,
            )
    lib.model("lagoon", m)


def pavilion(lib):
    m = Mesh("TeaPavilion", horizon=True)
    for j in range(8):
        ang = (j + 0.5) * pi / 4
        m.transform = frame(polar(ang) * 4.14, ang)
        m.profile(
            "Basalt",
            (0, 0, 0),
            Z,
            [(0, 0.416), (0.18, 0.416), (0.264, 0.371), (0.327, 0.271)],
            24,
        )
        m.profile(
            "Red",
            (0, 0, 0),
            Z,
            [(0.3, 0.221), (0.58, 0.217), (4.02, 0.167), (4.31, 0.23)],
            24,
        )
        for h, r in [(0.44, 0.225), (0.62, 0.214), (3.792, 0.193), (3.928, 0.211)]:
            m.hoop("Brass", (0, 0, h), Z, r, 0.031, 24, 8)
        for h in range(3):
            m.box(
                "Cedar",
                (0, 0, 4.046 + h * 0.192),
                (0.616 + h * 0.37, 0.564 + h * 0.318, 0.186),
                0.031,
                2,
            )
        m.beam("Red", (0, 0, 3.25), (0.85, 0, 4.471), 0.283, 0.213, 0.024, 2)
        for side in [-1, 1]:
            m.beam(
                "Cedar",
                (0, 0, 3.117),
                (-0.39, side * 1.2, 4.201),
                0.174,
                0.193,
                0.025,
                2,
            )
        m.transform = frame((0, 0, 0), ang + pi / 8)
        m.box("Cedar", (3.82, 0, 4.171), (0.263, 3.58, 0.386), 0.042, 2)
        m.box("Gold", (3.8, 0, 3.945), (0.304, 2.83, 0.063), 0.026, 1)
    m.transform = frame((0, 0, 0))
    # Octagonal swept roofs with turned-up corners and curved ceramic pantiles.
    for deck, (height, radius, depth, cap) in enumerate(
        [(4.42, 6.07, 2.048, 2.267), (7.48, 3.838, 2.138, 0.318)]
    ):

        def roof(u, t, height=height, radius=radius, depth=depth, cap=cap):
            span = radius * (1 - t) + cap * t
            return Vector(
                (
                    span,
                    span * 0.41421356 * u,
                    height
                    + depth * (0.51 * t + 0.49 * t * t)
                    + 0.698 * u * u * (1 - t) ** 2,
                )
            )

        for face in range(8):
            m.transform = frame((0, 0, 0), face * pi / 4)
            for k in range(17):
                path = [roof(-1 + k / 8, t / 16) for t in range(17)]
                m.tube(
                    "Brass" if k == 0 else "Petrol",
                    path,
                    0.128 if k == 0 else 0.081,
                    12 if k == 0 else 8,
                    caps=True,
                )
                if k == 16:
                    break
                width = 1 / 8
                for t in range(16):
                    v = roof(-1 + k / 8 + width, (t + 1) / 16)
                    w = roof(-1 + k / 8 + width, t / 16)
                    m.quad("Enamel", path[t], w, v, path[t + 1])
                    m.quad(
                        "Cedar",
                        path[t + 1] - Z * 0.102,
                        v - Z * 0.102,
                        w - Z * 0.102,
                        path[t] - Z * 0.102,
                    )
            for h, mat, r in [(0, "Cedar", 0.139), (-0.155, "Gold", 0.046)]:
                m.tube(mat, [roof(-1 + i / 24, 0) + Z * h for i in range(25)], r, 10)
        m.transform = frame((0, 0, 0))
        if not deck:
            m.profile(
                "Red",
                (0, 0, 6.336),
                Z,
                [(0, 2.376), (1.294, 2.376)],
                8,
                phase=pi / 8,
                smooth=False,
            )
            for k in range(8):
                m.transform = frame((0, 0, 0), k * pi / 4)
                m.box("Tea", (2.216, 0, 7.016), (0.063, 1.633, 0.776))
                for u in range(6):
                    m.box(
                        "Cedar",
                        (2.261, -0.682 + u * 0.275, 7.016),
                        (0.069, 0.044, 0.824),
                    )
            m.transform = frame((0, 0, 0))
    m.profile(
        "Brass",
        (0, 0, 9.574),
        Z,
        [
            (0, 0.416),
            (0.159, 0.486),
            (0.27, 0.372),
            (0.53, 0.186),
            (0.78, 0.264),
            (1.26, 0.101),
            (1.94, 0.028),
        ],
        32,
    )
    m.ball("Gold", (0, 0, 10.85), 0.198, 24, 12)
    lib.model("lagoon", m)
    g = lib.group("LanternCourt").add("TeaPavilion")
    for i in range(8):
        p = polar(i * pi / 4 + pi / 8) * 5.84 + Z * 3.97
        g.add("RibbedLamp", p, i * 45 + 112, 1.13)
        g.lamp(p - Z * 0.288, "ff812f", 8, 4.31, 0.316, shadows=True)
    g.lamp((0, 0, 3.326), "ffd278", 33, 8, 0.642, shadows=True)


def plant(lib):
    rng = Random(8040)
    g = (
        lib.group("TidePark")
        .add("ReflectionPool")
        .add("Tide")
        .add("LanternCourt", (0, 0, 0.865))
    )
    for i in range(4):
        g.add("MoonBridge", (0, 0, 0), 90 * i)
        vec = polar(i * pi / 2 - pi / 2)
        for r in [8, 12, 16, 20]:
            g.lamp(vec * r + Z * 2.05, "ff8157", 3.34, 3.5, 0.19)
        for side in [-1, 1]:
            a = i * pi / 2 + pi / 4 + 0.336 * side
            g.add(
                "FloatingLotus",
                polar(a) * 9.94 + Z * 0.22,
                rng.uniform(-165.0, 165.0),
                1.117,
            )
            g.add("FloatingLotus", polar(a + 0.072) * 15.54 + Z * 0.214, i * 72, 1.67)
            # Low raking light on the blossom tips and on water below the bridge.
            g.lamp(
                polar(a - 0.08) * 12.56 + Z * 1.44,
                "fba285",
                5.47,
                5.8,
                0.316,
                target=polar(a + 0.039) * 11.0 + Z * 0.14,
                cone=68,
            )
        for k in range(3):
            a = i * pi / 2 + 0.287 + 0.516 * k
            pos = polar(a) * 22.14
            g.add("StreetPlanter", pos, i * 90 - 90, 1.5)
            sp = ["Salix", "AcerPalmatum", "PhoenixCanariensis"][(i + k) % 3]
            g.add(
                sp,
                pos + Z * 1.031,
                i * 124 + k * 87,
                1.418 if sp != "AcerPalmatum" else 1.822,
            )
            g.lamp(
                pos - polar(a) * 2.85 + Z * 2.191,
                "ff884f" if sp == "AcerPalmatum" else "1ef4cd",
                148.0,
                14.0,
                0.545,
                target=pos + Z * 5.98,
                cone=57,
            )
            g.lamp(
                pos + polar(a) * 2.91 + Z * 4.18,
                "ff47b8",
                37.0,
                9,
                0.45,
                target=pos + Z * 6.21,
                cone=50,
                shadows=False,
            )
            for i0 in range(3):
                g.add(
                    "SwordFern",
                    pos + polar(i0 * tau / 3) * 0.986 + Z * 1.083,
                    i0 * 129 + rng.randint(0, 33),
                    1.33,
                )
        for side in [-1, 1]:
            d = polar(i * pi / 2)
            x = Z.cross(d)
            g.add("Phoenix", d * 26.6 + x * (side * 17), i * 26, 1.49)
            for k in range(3):
                pos = d * 26.6 + x * (side * (4 + 3.5 * k))
                g.add("StreetPlanter", pos, i * 90)
                g.add("BirdOfParadise", pos + Z * 0.697, k * 38, 1.66)
                for j in [-1, 1]:
                    g.add("ReedBank", pos + x * j * 0.84 + Z * 0.71, i * 90)
            g.lamp(
                d * 25.2 + x * (side * 7) + Z * 1.23,
                "86d7ff",
                12,
                5.6,
                0.234,
                target=d * 25.2 + x * (side * 8) + Z * 1.23,
                length=8.714,
            )


def build(lib):
    willow(lib)
    lotus(lib)
    basin(lib)
    pavilion(lib)
    plant(lib)
