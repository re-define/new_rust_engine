"""Original sculpted counter props for Shio. All sizes are in metres."""

from math import cos, pi, sin, sqrt, tau
from random import Random

from mathutils import Vector

from garden import Z, polar
from geometry import Mesh

FRONT = Vector((0, -1, 0))


def ear(m, s):
    # Rounded triangular shells with a second, inset patch on the inside.
    for core in [False, True]:
        patches = 20
        start = len(m.verts)
        n = 36
        for j in range(patches + 1):
            t = j / patches
            z = 0.435 + 0.146 * t
            centre = 0.101 + 0.054 * t
            width = 0.094 * (1 - t) ** 0.64 + 0.006
            if core:
                width *= 0.557
                z = 0.453 + 0.103 * t
                centre = 0.103 + 0.048 * t
            anchor = Vector((s * centre, -0.050 if core else -0.011, z))
            depth = (0.027 if core else 0.042) * (1 - t) ** 0.3 + 0.012
            m.push(
                anchor
                + Vector(
                    (
                        width * cos(tau * i / n),
                        depth * sin(tau * i / n),
                        0.014 * (1 - t) * cos(tau * i / n) * s,
                    )
                )
                for i in range(n)
            )
        mat = "Blossom" if core else ("Bone" if s > 0 else "Postal")
        for j in range(patches):
            for i in range(n):
                a, b = start + j * n + i, start + j * n + (i + 1) % n
                m.face(mat, (a, b, b + n, a + n), True)
        m.face(mat, range(start + patches * n, start + (patches + 1) * n))
        m.face(mat, reversed(range(start, start + n)))


def smile(m):
    # A lacquered blue-black visor inset into the porcelain helmet.
    m.ball("Night", (0, -0.095, 0.411), (0.174, 0.096, 0.111), 68, 41)

    def face(x, z):
        y = -0.097 - 0.096 * sqrt(max(0.001, 1 - (x / 0.174) ** 2 - ((z - 0.411) / 0.111) ** 2))
        return Vector((x, y, z))

    for s in (-1, 1):
        # LED smile, cheek pixels and gold whiskers.
        brow = [
            face(s * (0.042 + 0.058 * t), 0.418 + 0.023 * sin(pi * t))
            for t in (i / 23 for i in range(24))
        ]
        m.tube("Mint", brow, 0.0071, 12, caps=True)
        for tip in [brow[0], brow[-1]]:
            m.ball("Mint", tip, 0.00715, 16, 10)
        for i in range(3):
            start = face(s * (0.096 + 0.012 * i), 0.383)
            m.rod("LotusGlow", start, start + Vector((s * 0.005, -0.001, 0.012)), 0.0032, 10)
        for i in range(3):
            p0 = Vector((s * 0.146, -0.11, 0.38 - i * 0.017))
            p1 = Vector((s * 0.227, -0.181, 0.401 - i * 0.04))
            m.tube("Brass", [p0, (p0 + p1) * 0.5 + Z * 0.009, p1], 0.0026, 8)
        m.tube(
            "Paper",
            [face(s * 0.037 * t, 0.398 - 0.012 * sin(pi * t)) for t in (i / 21 for i in range(22))],
            0.0036,
            10,
            caps=True,
        )
    m.ball("Rose", face(0, 0.402), (0.012, 0.005, 0.008), 20, 12)


def mascot(lib):
    m = Mesh("LuckyRelay")
    # Charging dock, stitched cushion and a coin slot.
    m.box("Ink", (0, 0, 0.025), (0.493, 0.397, 0.05), 0.019, 4)
    m.box("Satin", (0, 0, 0.066), (0.471, 0.387, 0.051), 0.023, 4)
    m.box("Brass", (0, -0.201, 0.024), (0.256, 0.011, 0.029), 0.003, 2)
    m.box("Mint", (0, -0.207, 0.024), (0.179, 0.004, 0.006))
    m.ball("Bone", (0, 0.009, 0.216), (0.166, 0.139, 0.151), 52, 30)
    m.ball("Bone", (0, 0, 0.412), (0.193, 0.15, 0.137), 72, 41)
    smile(m)
    for s in [-1, 1]:
        ear(m, s)
        m.ball("Bone", (s * 0.103, -0.048, 0.124), (0.081, 0.107, 0.054), 32, 17)
        for t in [-1, 0, 1]:
            m.ball("Postal", (s * 0.103 + t * 0.029, -0.148, 0.124), (0.013, 0.013, 0.014), 16, 10)
        m.ball("Brass", (0.158 * s, 0.007, 0.275), 0.059, 28, 15)
    # Enamel bell, scarlet collar and a brushed brass good-luck coin.
    m.hoop("Satin", (0, 0, 0.312), Z, 0.135, 0.023, 68, 14)
    m.hoop("Gold", (0, 0, 0.312), Z, 0.155, 0.0033, 68, 8)
    m.ball("Brass", (0, -0.159, 0.295), 0.036, 28, 16)
    m.rod("Brass", (0, -0.128, 0.196), (0, -0.179, 0.196), 0.082, 48)
    m.hoop("Gold", (0, -0.181, 0.196), FRONT, 0.076, 0.0032, 54, 8)
    m.text("Red", "福", (0, -0.184, 0.196), 0.106, 0.11, font="han", depth=0.004)
    m.ball("Postal", (-0.159, -0.077, 0.228), (0.062, 0.085, 0.07), 28, 18)
    m.ball("Bone", (-0.122, -0.127, 0.202), (0.067, 0.055, 0.053), 36, 20)
    # The raised paw is joined by a rotary bearing and wears an illuminated cuff.
    m.rod("Copper", (0.167, 0, 0.278), (0.252, -0.048, 0.362), 0.042, 28)
    m.ball("Postal", (0.249, -0.048, 0.343), (0.059, 0.058, 0.093), 32, 24, (0, 0.258, 0))
    m.hoop("Satin", (0.263, -0.048, 0.382), Z, 0.052, 0.012, 48, 10)
    m.hoop("Mint", (0.263, -0.048, 0.39), Z, 0.054, 0.0044, 48, 8)
    m.ball("Bone", (0.27, -0.059, 0.444), (0.071, 0.053, 0.077), 44, 28)
    m.ball("Blossom", (0.27, -0.111, 0.431), (0.033, 0.015, 0.028), 22, 16)
    for i in [-1, 0, 1]:
        m.ball(
            "Blossom", (0.27 + 0.027 * i, -0.104, 0.475 - 0.008 * abs(i)), (0.012, 0.012, 0.015), 18, 12
        )
    path = [
        Vector((-0.093 - 0.177 * sin(t * pi * 0.66), 0.08 + 0.044 * sin(t * pi), 0.151 + t * t * 0.226))
        for t in (i / 47 for i in range(48))
    ]
    m.tube("Postal", path, 0.034, 20)
    m.ball("Bone", path[-1], 0.043, 24, 16)
    for i in [16, 24, 32, 40]:
        m.hoop("Night", path[i], path[i + 1] - path[i - 1], 0.032, 0.007, 28, 8)
    lib.model("dining", m)


def steamer(lib):
    """A two-tier bamboo basket with pleated dumplings and a cup of chopsticks."""
    m = Mesh("FirstService")
    m.box("Night", (0, 0, 0.013), (0.708, 0.484, 0.026), 0.012, 3)
    for side in [-1, 1]:
        m.box("Brass", (0, side * 0.236, 0.027), (0.702, 0.007, 0.015), 0.003, 2)
    foot = Vector((-0.096, 0.008, 0.026))
    for i in range(2):
        o = foot + Z * i * 0.118
        m.profile(
            "Bamboo",
            o,
            Z,
            [
                (0, 0.181),
                (0.009, 0.201),
                (0.024, 0.205),
                (0.037, 0.198),
                (0.092, 0.199),
                (0.101, 0.205),
                (0.119, 0.206),
                (0.122, 0.191),
                (0.031, 0.188),
                (0.025, 0.024),
            ],
            64,
        )
        for h in [0.008, 0.034, 0.096, 0.118]:
            m.hoop("Timber", o + Z * h, Z, 0.203, 0.0036, 72, 8)
        for j in range(12):
            a = tau * j / 12
            m.rod(
                "Cedar", o + polar(a) * 0.195 + Z * 0.026, o + polar(a) * 0.207 + Z * 0.098, 0.0063, 8
            )
    # Each pleat follows the outside of the dumpling all the way to the knot.
    rng = Random(127)
    for index in range(7):
        root = foot + Z * 0.153 + (polar(index * tau / 6) * 0.119 if index else Z * 0)
        phase = rng.uniform(0, tau)
        segs = 72
        bands = 18
        base = len(m.verts)
        for j in range(bands + 1):
            t = j / bands
            r = 0.017 + 0.041 * sin(pi * (0.095 + t * 0.97))
            z = 0.101 * t
            for i in range(segs):
                a = tau * i / segs
                p = r * (1 + 0.107 * t * cos(12 * a))
                m.push(
                    [root + polar(a + phase + t * 0.36) * p + Z * (z + 0.003 * sin(a * 12 + phase) * t)]
                )
        for j in range(bands):
            for i in range(segs):
                p = base + j * segs + i
                q = base + j * segs + (i + 1) % segs
                m.face("Bone", (p, q, q + segs, p + segs), True)
        m.face("Bone", reversed(range(base, base + segs)))
        m.ball("Bamboo", root + Z * 0.099, (0.011, 0.011, 0.006), 16, 9)
        for j in range(3):
            m.hoop(
                "Willow", root + polar(phase + j * 1.74) * 0.017 + Z * 0.093, Z, 0.006, 0.0017, 12, 6
            )
    cup = Vector((0.216, 0.059, 0.027))
    m.profile(
        "Red",
        cup,
        Z,
        [(0, 0.063), (0.015, 0.077), (0.162, 0.09), (0.168, 0.079), (0.017, 0.069), (0.016, 0.012)],
        40,
    )
    for h, r in [(0.014, 0.077), (0.151, 0.089)]:
        m.hoop("Brass", cup + Z * h, Z, r, 0.0034, 48, 8)
    for j in range(20):
        a = tau * j / 20
        end = cup + polar(a) * rng.uniform(0.078, 0.117) + Z * rng.uniform(0.258, 0.318)
        m.rod(
            "Timber" if j % 4 < 2 else "Bamboo",
            cup + Z * 0.021 + polar(a) * 0.013,
            end,
            0.0034,
            10,
            top=0.0063,
        )
    cup = Vector((0.187, -0.135, 0.027))
    m.profile(
        "Bone", cup, Z, [(0, 0.066), (0.024, 0.081), (0.048, 0.094), (0.051, 0.086), (0.008, 0.057)], 36
    )
    m.rod("AmberGlass", cup + Z * 0.016, cup + Z * 0.032, 0.078, 36)
    lib.model("dining", m)
