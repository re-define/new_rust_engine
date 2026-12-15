"""The garden's illuminated koi. Riveted scales, silk fins and tension cables."""

from math import cos, pi, sin, sqrt, tau

from mathutils import Vector

from garden import Z
from geometry import Mesh, frame


def skin(u, a, extra=0.0):
    # An offset spine gives the bronze frame its diving pose.
    p = Vector((3.88 - 7.8 * u, 0.58 * sin(5.4 * u - 0.205) - 0.13, 0.35 * cos(6.24 * u + 0.36)))
    size = sin(pi * u) ** 0.57 * (1.68 - 1.32 * u) + 0.037 + 0.136 * u
    return p + Vector((0, cos(a) * (0.923 * size + extra), sin(a) * (1.188 * size + extra)))


def shell(m):
    samples = 64
    rings = 80
    base = m.push(skin(i / rings, j * tau / samples) for i in range(rings + 1) for j in range(samples))
    for i in range(rings):
        for j in range(samples):
            a = base + i * samples + j
            b = base + i * samples + (j + 1) % samples
            mat = "Enamel"
            if i > 73:
                mat = "Kohaku"
            if i < 19:
                mat = "Kohaku" if sin(tau * j / samples) > 0.136 else "Silk"
            m.face(mat, (a, a + samples, b + samples, b), True)
    m.face("Silk", range(base, base + samples))
    tail = base + rings * samples
    m.face("Copper", range(tail + samples - 1, tail - 1, -1))
    for u in [0.218, 0.231, 0.946, 0.958]:
        m.tube(
            "Gold" if u == 0.218 else "Brass",
            [skin(u, i * tau / 80, 0.046) for i in range(80)],
            0.042,
            9,
            True,
        )
    # Staggered convex plates with a separate lip along each exposed edge.
    for i in range(21):
        n = 20 if i < 14 else 16
        u = 0.216 + i * 0.0342
        for j in range(n):
            a = (j + 0.5 * (i % 2)) * tau / n

            def scale(row, k, u=u, a=a, n=n):
                v = k / 4 - 1.0
                f = row / 4.0
                h = (0.038 + 0.027 * sqrt(1.0 - v * v)) * f
                return skin(
                    u + h, a + v * pi / n, 0.041 + 0.064 * f + 0.049 * sin(pi * f) * (1 - v * v)
                )

            ink = sin(a) * 0.55 + sin(u * 22 + a * 1.92) * 0.316 + sin(0.41 * i) * 0.396
            mat = "Kohaku" if ink > 0.26 else "Persimmon" if ink > -0.12 else "Silk"
            if ink > 0.64 or (j * 7 + i * 13) % 11 < 2 and mat == "Kohaku":
                mat = "Lacquer"
            if mat == "Silk" and (sin(a) < -0.56 or (i - 2 * j) % 7 == 1):
                mat = "Apricot"
            base = m.push(scale(r, k) for r in range(5) for k in range(9))
            for r in range(4):
                for k in range(8):
                    a0 = base + r * 9 + k
                    m.face(mat, (a0, a0 + 9, a0 + 10, a0 + 1), True)
            m.tube("Brass" if (i + j) % 5 else "Gold", [scale(4, k) for k in range(9)], 0.0156, 5)


def head(m):
    for side in [-1, 1]:
        center = skin(0.104, 0.276 if side > 0 else pi - 0.276, 0.031)
        normal = Vector((0.316, side, 0.172)).normalized()
        m.ball("Ink", center, 0.265, 28, 14)
        m.hoop("Brass", center + normal * 0.086, normal, 0.283, 0.056, 36, 10)
        m.hoop("Gold", center + normal * 0.192, normal, 0.184, 0.031, 36, 8)
        m.ball("White", center + normal * 0.243 + Z * 0.084, 0.041, 16, 8)
        for i in range(2):
            path = []
            for j in range(37):
                f = j / 36
                a = 2.1 * f - 1.12
                path.append(
                    skin(0.143 + 0.063 * sin(f * pi) - 0.019 * i, a if side > 0 else pi - a, 0.047)
                )
            m.tube("Paper" if i else "Brass", path, 0.027 if i else 0.034, 8)
        # Whiskers curling back under the cheeks.
        for d in [1, 2]:
            path = []
            for j in range(41):
                t = j / 40
                p = (
                    4.162 + 0.24 * sin(t * 6.0) - t * t * (1.563 + d * 0.216),
                    -0.136 + side * (0.163 + t * (1.126 + 0.26 * d)),
                    0.156 - 0.287 * d * t - 0.236 * sin(t * 5.1),
                )
                path.append(p)
            m.tube(
                "Gold" if d == 1 else "Flame",
                path,
                [0.043 - 0.032 * i / 40 for i in range(41)],
                7,
                caps=True,
            )
    m.ball("Kohaku", (3.83, -0.165, 0.23), (0.17, 0.382, 0.291), 28, 16)
    m.ball("Night", (3.971, -0.165, 0.23), (0.112, 0.227, 0.116), 24, 12)
    m.hoop("Brass", (3.998, -0.165, 0.221), (1, 0, 0), 0.203, 0.054, 36, 8)


def sail(m, grid, sections, ribs, rims):
    # The flexible panels have different colors on their two faces.
    for j in range(ribs + 1):
        path = [grid(i / sections, j / ribs) for i in range(sections + 1)]
        m.tube(
            "Gold" if j in (0, ribs) else rims,
            path,
            [0.032 - 0.017 * i / sections for i in range(sections + 1)],
            8,
            caps=True,
        )
        if j == ribs:
            break
        for side in [-1, 1]:
            strip = []
            for i in range(sections + 1):
                a = path[i]
                b = grid(i / sections, (j + 1) / ribs)
                axis = (path[min(i + 1, sections)] - path[max(i - 1, 0)]).cross(b - a).normalized()
                delta = axis * (0.007 * side)
                strip.extend([a + delta, b + delta])
            base = m.push(strip)
            for i in range(sections):
                k = base + 2 * i
                quad = (k, k + 2, k + 3, k + 1)
                mat = "Kohaku" if j < ribs * 0.64 else "Persimmon"
                if i > sections * 0.75:
                    mat = "Silk" if j % 4 else "Tea"
                m.face(mat, quad if side > 0 else reversed(quad), True)


def fins(m):
    for side in [-1, 1]:
        # Tail lobes
        def caudal(u, v, side=side):
            base = skin(0.989, pi * 0.5 if side == 1 else -pi * 0.5)
            return base + Vector(
                (
                    -u * (1.956 + v * 2.233) - 0.13 * v,
                    u * 0.631 * sin(5.581 * u + 0.561 * v) - 0.728 * u,
                    side
                    * (u * (-0.205 + 2.886 * v) + 0.636 * sin(pi * u) - 0.082 + 0.129 * sin(9 * u) * v),
                )
            )

        sail(m, caudal, 32, 13, "Flame")

        def pectoral(u, v, side=side):
            angle = -0.316 - 0.376 * v
            base = skin(0.242 + 0.163 * v, angle if side > 0 else pi - angle)
            return base + Vector(
                (
                    -(1.394 + v * 0.978) * u,
                    side * (1.36 - 0.64 * v) * sin(u * 1.989),
                    -0.732 * u + 0.281 * sin(u * pi + 0.858 * v),
                )
            )

        sail(m, pectoral, 24, 10, "Paper")

    def dorsal(u, v):
        base = skin(0.208 + v * 0.529, pi * 0.5)
        return base + Vector(
            (
                -u * (1.667 - 0.565 * v),
                u * 0.255 * sin(v * 8.3),
                u * (0.622 + 0.716 * (1 - v) ** 2) + 0.111 * sin(v * 5.41),
            )
        )

    sail(m, dorsal, 17, 20, "Flame")


def build(lib):
    m = Mesh("KohakuKite", horizon=True)
    shell(m)
    head(m)
    fins(m)
    lib.model("festival", m)
    group = lib.group("KoiLantern").add("KohakuKite")
    group.lamp((0.82, 0, -1.51), "ff6530", 39.1, 10.82, 0.341, target=(1.82, 0, -1.51), length=6.15)
    # Fine rigging between the four festival poles in each court.
    m = Mesh("KiteRig")
    for s in [-1, 1]:
        for t in [-1, 1]:
            p = Vector((s * 18.114, t * 18.114, 0))
            m.profile(
                "Petrol",
                p,
                Z,
                [(0, 0.291), (0.68, 0.286), (0.74, 0.171), (13.12, 0.104), (13.41, 0.159)],
                20,
            )
            m.hoop("Brass", p + Z * 1.035, Z, 0.184, 0.038, 20, 8)
            m.ball("Gold", p + Z * 13.58, 0.204, 16, 8)
        for direction in [0, 1]:
            wires = []
            for i in range(51):
                u = i / 50
                fixed = s * 18.114
                x = 36.228 * (u - 0.5)
                y = 13.29 - 1.351 * sin(pi * u)
                wires.append(Vector((x, fixed, y) if direction else (fixed, x, y)))
            m.tube("Cable", wires, 0.021, 6)
            for i, p in enumerate(wires[3:-2:2]):
                m.rod("Iron", p, p - Z * 0.179, 0.036, 8)
                m.ball("Paper" if (i + s) % 3 else "Gold", p - Z * 0.233, 0.083, 12, 8)
    park = lib.groups["TidePark"]
    for pos, angle, size in [((12.14, 2.86, 9.14), 9.0, 1.04), ((-6.43, -11.97, 7.71), 158.0, 0.666)]:
        x, y, _z = pos
        u = (y if x > 0 else x) / 36.228 + 0.5
        q = 13.29 - 1.351 * sin(pi * u)
        anchor = (18.114, y, q) if x > 0 else (x, -18.114, q)
        mat = frame(pos, angle * pi / 180)
        for t in [0.222, 0.735]:
            m.rod("Cable", anchor, mat @ (skin(t, pi / 2) * size), 0.016, 7)
        park.add("KoiLantern", pos, angle, size)
    lib.model("festival", m)
    park.add("KiteRig")
