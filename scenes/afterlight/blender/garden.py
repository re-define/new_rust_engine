"""Botanical meshes. Leaf blades have folded midribs, curved edges and no alpha cards."""

from itertools import pairwise
from math import cos, pi, sin, tau
from random import Random

from geometry import Mesh, frame
from mathutils import Vector

Z = Vector((0, 0, 1))


def polar(a):
    return Vector((cos(a), sin(a), 0))


def blade(m, mat, root, delta, span, bow, droop, steps, fold=0.27, flutes=0):
    """Tapered quads curl about the central vein and terminate at a single tip."""
    width = span.length
    ridge = delta.cross(span).normalized()
    if ridge.z < 0:
        span = -span
        ridge = -ridge
    points = []
    for i in range(steps):
        t = i / steps
        center = root + t * delta + Z * (bow * t * (1 - t) - droop * t**3)
        profile = max(0.052, sin(pi * t) ** 0.68) * (1 - 0.16 * t)
        if flutes:
            profile *= 1.0 - flutes * 0.18 * (i % 3 == 1)
        left = span * profile
        bend = ridge * (fold * profile * width)
        points.extend((center - left + bend, center, center + left + bend))
    points.append(root + delta - Z * droop)
    first = m.push(points)
    for i in range(steps - 1):
        for j in [0, 1]:
            a = first + i * 3 + j
            m.face(mat, (a, a + 3, a + 4, a + 1), True)
    a = first + (steps - 1) * 3
    m.face(mat, (a, a + 3, a + 1), True)
    m.face(mat, (a + 1, a + 3, a + 2), True)


def palm(lib):
    rng = Random(884)
    m = Mesh("PhoenixCanariensis", wind=True, horizon=True)

    def trunk(t):
        return Vector((0.44 * t * t - 0.18 * t, 0.06 * sin(t * 4), 5.7 * t))

    path = []
    widths = []
    for j in range(54):
        for step, factor in [(0, 0.92), (0.26, 1.04), (0.64, 1)]:
            t = (j + step) / 54
            path.append(trunk(t))
            widths.append((0.16 + 0.08 * (1 - t) ** 5 + 0.025 * t) * factor)
    m.tube("Bark", path, widths, 32, caps=True)
    for j in range(6):
        for k in range(12):
            side = polar(tau * (k + j * 0.5) / 12)
            p = trunk(0.91 + j * 0.018)
            m.rod(
                "Bark", p + side * 0.146, p + side * 0.255 + Z * 0.17, 0.078, 10, 0.036
            )
    for b in range(25):
        t = b / 25
        angle = tau * b * 0.381966 + rng.uniform(-0.13, 0.13)
        along = polar(angle)
        side = Z.cross(along)
        p = trunk(0.98 + 0.07 * t)
        length = rng.uniform(2.75, 3.45) * (1 - 0.45 * t**4)
        up = 0.46 + t * 1.57
        curvature = 1.85 - 1.14 * t

        def frond(s, p=p, along=along, length=length, t=t, up=up, curvature=curvature):
            return (
                p
                + along * (length * (1.0 - 0.66 * t**4) * s)
                + Z * (up * s * 1.9 - curvature * s * s * 1.72)
            )

        path = [frond(j / 34) for j in range(35)]
        m.tube("Palm", path, [0.035 - 0.032 * j / 34 for j in range(35)], 7)
        for j in range(1, 53):
            s = 0.075 + j * 0.0174
            spread = (0.25 + 0.36 * sin(pi * s) ** 0.45) * (1 - s**4)
            for sign in [-1, 1]:
                start = frond(s + rng.uniform(-0.006, 0.006))
                d = (
                    (side * sign + along * (0.29 + 0.54 * s))
                    * spread
                    * rng.uniform(0.86, 1.14)
                )
                d += Z * rng.uniform(-0.12, 0.24)
                v = (along - side * sign * 0.42) * rng.uniform(0.028, 0.046)
                blade(
                    m,
                    "Frond" if rng.random() < 0.20 + t * 0.35 else "Palm",
                    start,
                    d,
                    v,
                    0.14,
                    rng.uniform(0.21, 0.73) * spread,
                    9,
                    0.55,
                )
    lib.model("botanics", m)


def bough(m, path, radii, sides):
    """Taper, twist and thin longitudinal flutes in the actual bark silhouette."""
    start = len(m.verts)
    m.tube("Bark", path, radii, sides, caps=True)
    for k, center in enumerate(path):
        h = k / (len(path) - 1)
        for i in range(sides):
            j = start + k * sides + i
            a = tau * i / sides + 0.43 * h
            flute = 0.05 * sin(6 * a + h) + 0.038 * cos(3 * a) + 0.022 * cos(11 * a)
            swell = 0.17 * (1.0 - h) ** 7 + 0.052 * sin(8 * h + 0.6 * sin(a))
            v = Vector(m.verts[j]) - center
            m.verts[j] = tuple(center + v * (1 + swell + flute))


def palmate(m, color, pivot, d, side, r, turn):
    """Seven lobes. Shoulders and sinus valleys fold around raised veins."""
    normal = d.cross(side).normalized()
    hub = m.push([pivot])

    def point(fan, reach, lift):
        a = fan * 0.67
        span = r * reach * (1 - 0.049 * fan * fan)
        camber = (lift + 0.073 * turn * fan) * span - 0.27 * span**2 / r
        return pivot + (d * cos(a) + side * sin(a)) * span + normal * camber

    prev = m.push([point(-3.5, 0.37, -0.045)])
    for k in range(-3, 4):
        mid = m.push(
            [
                point(k, 0.49, 0.176),
                point(k - 0.225, 0.62, 0.018),
                point(k, 1.0, 0.098),
                point(k + 0.225, 0.64, 0.018),
                point(k + 0.5, 0.37, -0.045),
            ]
        )
        edge = [hub, prev, mid + 1, mid + 2, mid + 3, mid + 4, hub]
        for a, b in pairwise(edge):
            m.face(color, (mid, a, b), True)
        prev = mid + 4


def maple(lib):
    rng = Random(41018)
    m = Mesh("AcerPalmatum", wind=True, horizon=True)

    def spray(origin, a, size):
        # One woody spur supports six lobed leaves.
        d = polar(a)
        tip = origin + (d + Z * rng.uniform(-0.25, 0.55)) * 0.28 * size
        m.rod("Bark", origin, tip, 0.009 * size, 6, 0.0022 * size, False)
        for i in range(6):
            center = origin.lerp(tip, 0.18 + i * 0.16)
            theta = a + (-1 if i % 2 else 1) * rng.uniform(0.35, 1.7)
            axis = polar(theta)
            p = center + axis * 0.056 * size
            dir0 = axis + Z * rng.uniform(-0.9, 0.42)
            across = Z.cross(axis)
            col = rng.choices(
                ["Vermilion", "Maple", "Tip"], weights=[0.47, 0.40, 0.13]
            )[0]
            r = rng.uniform(0.105, 0.164) * size
            m.rod(col, center, p, size * 0.0021, 4, size * 0.00113, False)
            palmate(m, col, p, dir0.normalized(), across, r, sin(i * 2.4 + a))

    def branch(a, b, r, r2):
        d = b - a
        mid = (
            a
            + 0.55 * d
            + Vector(
                (
                    rng.uniform(-0.09, 0.09),
                    rng.uniform(-0.09, 0.09),
                    rng.uniform(0.02, 0.16),
                )
            )
        )
        steps = 24 if r > 0.065 else 6
        path = []
        lateral = Z.cross(d).normalized()
        for i in range(steps + 1):
            t = i / steps
            curl = 0.58 * r * sin(2 * pi * t) * sin(pi * t)
            path.append(a.lerp(mid, t).lerp(mid.lerp(b, t), t) + lateral * curl)
        radii = [r + (r2 - r) * i / steps for i in range(steps + 1)]
        if r > 0.065:
            bough(m, path, radii, 36 if r > 0.2 else 20)
        else:
            m.tube("Bark", path, radii, 7)
        return path

    path = branch(Vector((0, 0, -0.12)), Vector((0.1, 0.16, 2.36)), 0.25, 0.115)
    for i in range(11):
        a = i * 2.399
        d = polar(a)
        branch(path[0] + d * 0.66, path[4], 0.032, 0.124)
        start = path[9 + (7 * i + 1) % 16]
        h = i / 11
        end = start + d * (1.24 - 0.78 * h) + Z * (0.44 + 1.55 * h)
        limb = branch(start, end, 0.115 - 0.04 * h, 0.045)
        for j in range(6):
            a1 = a + (j - 2.5) * 0.62
            end2 = (
                end + polar(a1) * rng.uniform(0.43, 1.42) + Z * rng.uniform(0.15, 0.97)
            )
            branch(limb[14 + 2 * j], end2, 0.042, 0.015)
            for k in range(5):
                a2 = a1 + rng.uniform(-1.65, 1.65)
                end3 = (
                    end2
                    + polar(a2) * rng.uniform(0.22, 0.64)
                    + Z * rng.uniform(-0.17, 0.49)
                )
                twigs = branch(end2, end3, 0.017, 0.005)
                for q in range(4):
                    spray(
                        twigs[2 + q],
                        a2 + (-1) ** q * rng.uniform(0.1, 1.55),
                        rng.uniform(0.74, 1.28),
                    )
    lib.model("botanics", m)


def garden(lib):
    rng = Random(2491)
    m = Mesh("BirdOfParadise", wind=True)
    for i in range(32):
        a = i * 2.399
        d = polar(a)
        root = d * rng.uniform(0.015, 0.29)
        upper = i / 32
        tip = (
            root
            + d * rng.uniform(0.22, 0.72) * (1 - 0.6 * upper)
            + Z * (0.15 + upper * 0.89)
        )
        m.rod("Moss", root, tip, 0.012, 9, 0.008)
        delta = d * rng.uniform(0.38, 0.74) + Z * (0.1 + 0.62 * upper)
        blade(
            m,
            rng.choice(["Emerald", "Palm", "Frond"]),
            tip,
            delta,
            Z.cross(d) * rng.uniform(0.10, 0.21),
            rng.uniform(0.1, 0.57),
            0.36,
            28,
            0.35,
            rng.choice([0, 1]),
        )
        if i % 5 == 0:
            sprout = tip + Z * 0.28
            m.rod("Palm", tip, sprout, 0.006, 7)
            for k in range(5):
                blade(
                    m,
                    "Tip" if k % 2 else "Vermilion",
                    sprout,
                    polar(a + k * 0.45) * 0.09 + Z * 0.13,
                    Z.cross(d) * 0.022,
                    0.014,
                    0.01,
                    8,
                )
    lib.model("botanics", m)
    m = Mesh("SwordFern", wind=True)
    for i in range(20):
        d = polar(i * 2.399)
        s = Z.cross(d)
        z = rng.uniform(0.42, 1.16)

        def arc(t, d=d, z=z):
            return d * t * 0.62 + Z * (z * t - 0.43 * t * t)

        m.tube("Emerald", [arc(i / 16) for i in range(17)], 0.005, 6)
        for j in range(16):
            t = 0.15 + j * 0.05
            for sign in [-1, 1]:
                k = 0.035 + sin(t * pi) * 0.10
                blade(
                    m,
                    "Frond" if i % 3 else "Moss",
                    arc(t),
                    (sign * s + 0.45 * d) * k + Z * 0.04,
                    d * 0.022,
                    0.07,
                    0.036,
                    5,
                )
    lib.model("botanics", m)
    m = Mesh("ReedBank", wind=True)
    for i in range(470):
        p = Vector((rng.uniform(-0.72, 0.72), rng.uniform(-0.32, 0.32), 0))
        a = rng.random() * tau
        d = polar(a)
        blade(
            m,
            rng.choice(["Moss", "Palm", "Frond"]),
            p,
            d * rng.uniform(0.015, 0.26) + Z * rng.uniform(0.07, 0.54),
            Z.cross(d) * 0.011,
            0.23,
            0.052,
            6,
        )
    lib.model("botanics", m)
    m = Mesh("FlutedTerrazzo")
    m.profile(
        "Paving",
        (0, 0, 0),
        Z,
        [
            (0, 0.36),
            (0.05, 0.38),
            (0.1, 0.36),
            (0.62, 0.46),
            (0.67, 0.48),
            (0.70, 0.477),
            (0.72, 0.447),
            (0.705, 0.418),
            (0.62, 0.418),
        ],
        64,
    )
    for i in range(48):
        d = polar(i * tau / 48)
        m.rod("Paving", d * 0.36 + Z * 0.10, d * 0.46 + Z * 0.62, 0.016, 10, 0.019)
    m.hoop("Brass", (0, 0, 0.08), Z, 0.365, 0.018, 64, 10)
    m.rod("Soil", (0, 0, 0.61), (0, 0, 0.67), 0.414, 64)
    lib.model("gardenware", m)
    m = Mesh("StreetPlanter", horizon=True)
    m.box("Cement", (0, 0, 0.36), (2.7, 2.7, 0.62), 0.12, 4)
    m.box("Basalt", (0, 0, 0.1), (2.42, 2.42, 0.2), 0.036, 2)
    m.box("Soil", (0, 0, 0.69), (2.44, 2.44, 0.085), 0.032, 2)
    for side in range(4):
        m.transform = frame((0, 0, 0), pi * 0.5 * side)
        m.box("Mint", (0, -1.354, 0.34), (1.8, 0.022, 0.026), 0.006, 2)
        for i in range(8):
            m.box(
                "Timber",
                (0, -1.13 - i * 0.035, 0.75),
                (2.25 + i * 0.07, 0.032, 0.095),
                0.012,
                2,
            )
    lib.model("gardenware", m)
    for name, plant in [("PotGreen", "BirdOfParadise"), ("PotFern", "SwordFern")]:
        lib.group(name).add("FlutedTerrazzo").add(plant, (0, 0, 0.64))
    for name, tree in [
        ("Phoenix", "PhoenixCanariensis"),
        ("ScarletTree", "AcerPalmatum"),
    ]:
        g = lib.group(name).add("StreetPlanter").add(tree, (0, 0, 0.65))
        for i in range(4):
            g.add("ReedBank", polar(i * pi / 2) * 0.78 + Z * 0.71, 90 * i + 90, 0.94)
        g.lamp(
            (0.6, 0.5, 0.93),
            "ffc186" if name == "ScarletTree" else "6cfbc3",
            13,
            6,
            0.2,
            target=(0, 0, 5),
            cone=39,
        )


def build(lib):
    palm(lib)
    maple(lib)
    garden(lib)
