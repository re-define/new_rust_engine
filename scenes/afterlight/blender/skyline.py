"""A rotated hotel, marine research stacks, heliport and a terraced gallery."""

from math import cos, pi, sin, tau
from random import Random

from mathutils import Vector

from architecture import rooftop
from geometry import Mesh, frame

UP = Vector((0, 0, 1))


def hotel(lib):
    # Offset each octagonal slab by 2.6 degrees. Four continuous ribs follow
    # the curtain wall up to a real open observation deck.
    rng = Random(331)
    m = Mesh("SpiralHotel", horizon=True)

    def turn(floor):
        return 0.045 * sin(0.2 * floor) + 0.046 * floor

    def size(floor):
        return 10.61 + 0.84 * cos(floor * 0.171) - 0.047 * floor

    for j in range(32):
        a = turn(j)
        w = size(j)
        z = 3.41 * j
        m.profile(
            "Shade",
            (0, 0, z - 0.08),
            UP,
            [(0, w * 1.082), (3.53, w * 1.082)],
            8,
            phase=a - pi / 8,
            smooth=False,
        )
        m.profile(
            "Steel",
            (0, 0, z - 0.13),
            UP,
            [(0, w * 1.125), (0.14, w * 1.153), (0.36, w * 1.153), (0.44, w * 1.087)],
            8,
            phase=a - pi / 8,
            smooth=False,
        )
        for s in range(8):
            m.transform = frame((0, 0, z), s * pi / 4 + a)
            for i in range(3):
                pitch = (w * 0.82) / 3
                x = (i - 1) * pitch
                mat = rng.choices(["Mirror", "Glass", "Lilac", "Dusk", "Window"], [33, 17, 15, 25, 10])[
                    0
                ]
                m.box(mat, (x, -w - 0.044, 1.79), (pitch - 0.138, 0.132, 2.63))
                m.box("Enamel", (x, -w - 0.14, 2.666), (pitch - 0.054, 0.205, 0.064))
                m.box("Steel", (x - pitch * 0.5, -w - 0.107, 1.77), (0.137, 0.211, 2.91))
            if (j + s) % 7 < 2:
                m.box("Steel", (0, -w - 0.46, 1.19), (w * 0.85, 0.086, 0.105))
                for k in range(4):
                    m.box("Enamel", (w * 0.27 * (k - 1.5), -w - 0.46, 0.713), (0.064, 0.092, 1.03))
            if j in (1, 6, 11, 16, 21, 26, 30, 31):
                m.box(
                    "Pink" if j % 5 != 1 else "Violet", (0, -w * 1.064, 0.124), (w * 0.87, 0.138, 0.103)
                )
        m.transform = frame((0, 0, 0))
    for k in range(4):
        path = []
        for i in range(133):
            f = i / 4
            a = turn(f) + k * pi / 2 - pi / 8
            path.append(Vector((cos(a), sin(a), 0)) * (size(f) * 1.132 + 0.28) + UP * (f * 3.41))
        m.tube("Enamel", path, 0.427, 12)
        m.tube("Pink", [v + Vector((v.x, v.y, 0)).normalized() * 0.39 for v in path], 0.093, 8)
        m.tube("Violet", [v + Vector((v.y, -v.x, 0)).normalized() * 0.412 for v in path], 0.053, 8)

    for k in range(16):
        a = k * tau / 16
        m.rod(
            "Steel",
            (8.36 * cos(a), 8.36 * sin(a), 107.4),
            (10.58 * cos(a), 10.58 * sin(a), 117.42),
            0.239,
            16,
            0.104,
        )
    for z, r in [(109.45, 10.02), (116.78, 11.12), (117.46, 10.63)]:
        m.profile("Steel", (0, 0, z), UP, [(0, r - 0.45), (0.16, r), (0.48, r), (0.56, r - 0.62)], 48)
        m.hoop("Pink", (0, 0, z + 0.26), UP, r, 0.107, 96, 8)
    m.rod("Shade", (0, 0, 108.9), (0, 0, 119), 5.6, 32)
    m.rod("Steel", (0, 0, 119), (0, 0, 126), 0.44, 18, 0.157)
    m.rod("Scarlet", (0, 0, 126), (0, 0, 127), 0.19, 12)
    lib.model("harbor", m)


def galleries(lib):
    # Garden terraces are offset into the block and linked by outside stairs.
    m = Mesh("HangingGalerie", horizon=True)
    rng = Random(1161)
    for j in range(6):
        h = 8.95 * j
        x = sin(j * 1.91) * 2.43
        y = sin(j * 0.91) * 1.61
        m.box("Slate", (x, y, h + 4.47), (20.11, 19.47, 9.01), 0.35, 4)
        m.box("Paving", (x, y, h + 0.184), (22.19, 21.65, 0.577), 0.23, 3)
        m.box("Enamel", (x, y, h + 8.35), (21.45, 20.94, 0.86), 0.21, 3)
        for side in range(4):
            m.transform = frame((x, y, h), side * pi / 2)
            r = 9.75 if side % 2 == 0 else 10.07
            for k in range(6):
                x0 = (k - 2.5) * 3.057
                for row in range(2):
                    mat = rng.choices(
                        ["Shade", "Dusk", "Home", "Mirror", "Window"], [42, 12, 22, 14, 10]
                    )[0]
                    m.box(mat, (x0, -r, 2.47 + row * 3.6), (2.86, 0.128, 3.232))
                    m.box("Iron", (x0, -r - 0.109, 2.47 + row * 3.6), (0.078, 0.11, 3.232))
                if (k + side) % 3 == 1:
                    m.box("Petrol", (x0, -r - 0.457, 0.97), (2.57, 0.74, 1.124), 0.112, 2)
                    m.box("Moss", (x0, -r - 0.471, 1.64), (2.43, 0.64, 0.572), 0.213, 3)
                for row in range(2):
                    m.box("Paving", (x0 + 1.52, -r - 0.113, 2.3 + 3.73 * row), (0.24, 0.34, 3.81))
            for z in [4.18, 7.97]:
                m.box("Steel", (0, -r - 0.36, z), (20.24, 0.89, 0.275), 0.094)
                m.box("Mint" if z > 6 else "Dusk", (0, -r - 0.83, z), (18.73, 0.067, 0.091))
            for s in [-1, 1]:
                m.box("Petrol", (s * 9.66, -r - 0.251, 4.24), (0.68, 0.75, 7.947), 0.132, 3)
                m.box("Gold", (s * 9.66, -r - 0.634, 6.27), (0.24, 0.024, 2.21))
        m.transform = frame((0, 0, 0))
    rooftop(m, 15.25, 53.68, 9)
    lib.model("harbor", m)


def shipyard(lib):
    m = Mesh("CryogenicWorks", horizon=True)
    m.box("Basalt", (0, 0, 1.26), (55.0, 54.0, 2.48), 0.51, 5)
    for j in range(4):
        m.transform = frame((0, 0, 0), pi * j / 2)
        m.box("Iron", (0, -26.55, 3.03), (52.0, 2.38, 1.324), 0.19, 2)
        for i in range(7):
            x = (i - 3) * 7.23
            m.box("Postal" if i % 3 == 0 else "Steel", (x, -27.77, 2.18), (0.76, 0.287, 2.56))
            m.box("AmberGlass", (x + 2.26, -27.77, 2.46), (3.43, 0.133, 0.86))
            m.box("Gold", (x + 2.26, -27.88, 2.82), (3.45, 0.17, 0.141))
    m.transform = frame((0, 0, 0))
    for index, (x, y, h) in enumerate([(-14, -14, 21), (-14, 12, 31), (10, -14, 28), (10, 12, 43)]):
        z = 2.5
        m.profile(
            "Steel",
            (x, y, z),
            UP,
            [
                (-0.21, 8.1),
                (0.32, 8.63),
                (0.76, 8.64),
                (1.5, 8.23),
                (h - 3.2, 8.23),
                (h - 1.4, 7.41),
                (h, 5.31),
                (h + 0.21, 4.69),
            ],
            48,
        )
        m.profile(
            "Iron",
            (x, y, h + z),
            UP,
            [
                (0.12, 4.43),
                (0.45, 4.86),
                (1.02, 4.96),
                (1.33, 4.6),
                (1.45, 4.52),
                (1.45, 3.5),
                (1.14, 3.35),
                (0.22, 3.31),
            ],
            48,
            False,
        )
        for k in range(16):
            m.transform = frame((x, y, z), k * tau / 16)
            m.box("Enamel", (0, -8.21, h * 0.45), (0.72, 0.63, h * 0.912), 0.136, 2)
            m.box("Ocean", (0, -8.545, h * 0.73), (0.222, 0.067, h * 0.21))
            if k % 4 == 0:
                m.box("Postal", (0, -8.58, h * 0.31), (1.71, 0.17, 2.72))
                m.text(
                    "Ink", str(index + 1), (0, -8.71, h * 0.31), 1.12, 1.72, depth=0.045, font="mono"
                )
            m.transform = frame((0, 0, 0))
        for k in range(3):
            for t in [-1, 1]:
                m.hoop(
                    "Iron" if t > 0 else "Ocean",
                    (x, y, z + h * (k + 0.3) * 0.307 + t * 0.19),
                    UP,
                    8.54,
                    0.26 if t > 0 else 0.124,
                    48,
                    8,
                )
        m.hoop("Gold", (x, y, z + h + 1.31), UP, 4.6, 0.154, 48, 8)
        for k in range(4):
            u = x + (k - 1.5) * 1.02
            a = 1 if y > 0 else -1
            m.tube(
                "Copper",
                [
                    (u, y, h + z * 0.5),
                    (u, y, h + z + 2),
                    (u, y + a, h + z + 3),
                    (u, y + a * 9, h + z + 3),
                    (u, y + a * 10, h + z + 2),
                    (u, y + a * 10, 2),
                ],
                0.41,
                16,
            )
    lib.model("harbor", m)


def helipad(lib):
    m = Mesh("SkyRescue", horizon=True)
    m.profile(
        "Iron", (0, 0, 0), UP, [(0, 8), (0.18, 8.73), (1.06, 10.72), (1.35, 11.02)], 24, smooth=False
    )
    m.rod("Slate", (0, 0, 1.31), (0, 0, 1.381), 10.75, 64)
    for i in range(3):
        m.hoop("Ice" if i == 0 else "TarmacInk", (0, 0, 1.395), UP, 10.76 - i * 0.97, 0.082, 96, 8)
    for j in range(24):
        m.transform = frame((0, 0, 0), j * tau / 24)
        m.box("Yellow", (0, -9.31, 1.412), (0.351, 0.861, 0.061))
        m.rod("Iron", (0, -10.8, 1.23), (0, -10.8, 1.71), 0.13, 12)
        m.ball("Scarlet" if j % 4 == 0 else "Mint", (0, -10.81, 1.74), 0.148, 12, 7)
        if j % 6 < 2:
            m.box("Steel", (0, -11.0, 1.87), (2.95, 0.071, 0.112))
            m.box("Steel", (0, -11.0, 1.61), (0.127, 0.096, 0.61))
    m.transform = frame((0, 0, 0))
    for s in [-1, 1]:
        m.box("White", (s * 2.54, 0, 1.397), (1.12, 9.43, 0.04))
    m.box("White", (0, 0, 1.396), (3.98, 1.25, 0.04))
    lib.model("harbor", m)


def build(lib):
    hotel(lib)
    galleries(lib)
    shipyard(lib)
    helipad(lib)
