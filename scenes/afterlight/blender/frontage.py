"""Stacked tenements, fire escapes, rain hoods and exposed mechanical systems."""

from math import cos, pi, sin, tau

from mathutils import Vector

from geometry import Mesh, frame


def extractor(lib):
    m = Mesh("Compressor")
    m.box("Steel", (0, 0, 0), (1.69, 0.77, 1.06), 0.075, 3)
    m.box("Enamel", (0.51, -0.396, 0), (0.47, 0.047, 0.84), 0.023, 2)
    m.rod("Cable", (-0.228, -0.41, 0), (-0.228, -0.38, 0), 0.442, 48)
    for k in range(8):
        a = tau * k / 8
        m.transform = frame((-0.228, -0.437, 0), (0, a, 0))
        m.box("Steel", (0.23, 0, 0), (0.353, 0.028, 0.118), 0.012, 2, rotation=(0.28, 0, 0))
    m.transform = frame((0, 0, 0))
    for j in range(8):
        m.hoop("Iron", (-0.228, -0.487, 0), (0, 1, 0), 0.09 + j * 0.049, 0.006, 44, 5)
    for j in range(4):
        a = pi * j / 4
        offset = Vector((cos(a), 0, sin(a))) * 0.434
        c = Vector((-0.228, -0.492, 0))
        m.rod("Iron", c - offset, c + offset, 0.008, 6)
    for j in range(13):
        m.box("Nickel", (0.51, -0.43, -0.313 + j * 0.042), (0.37, 0.023, 0.014), 0.004)
    m.box("Mint", (0.51, -0.44, 0.3), (0.12, 0.017, 0.031))
    for sign in [-1, 1]:
        m.box("Iron", (sign * 0.6, 0, -0.61), (0.13, 0.92, 0.14), 0.021)
        m.beam("Iron", (sign * 0.6, -0.31, -0.62), (sign * 0.6, 0.39, -1.21), 0.09, 0.09, 0.016)
    lib.model("frontage", m)


def home(lib):
    m = Mesh("PodiumBay", horizon=True)
    # Room extends behind the facade. The entry has no invisible collision wall.
    m.box("Basalt", (0, 4.29, 0.026), (11.99, 8.67, 0.071), 0.023)
    m.box("Slate", (0, 8.48, 2.047), (11.99, 0.28, 4.12))
    for s in [-1, 1]:
        m.box("Slate", (5.83 * s, 4.23, 2.05), (0.34, 8.47, 4.1))
        m.box("Iron", (5.75 * s, 0, 2.04), (0.53, 0.72, 4.2), 0.079, 3)
        m.box("Cement", (s * 5.75, -0.05, 0.46), (0.65, 0.73, 0.92), 0.059)
        for i in range(6):
            m.box("Steel", (s * 5.75, -0.39, 1.26 + 0.39 * i), (0.48, 0.044, 0.036))
    m.box("Enamel", (0, 3.95, 4.08), (11.99, 9.17, 0.44), 0.125, 3)
    m.box("Iron", (0, -0.89, 3.81), (11.99, 2.15, 0.23), 0.065, 2)
    for i in range(5):
        m.box("Steel", (0, -1.81 + i * 0.28, 3.682), (11.87, 0.063, 0.11), 0.021)
    for i in range(10):
        m.box("Slate", (-5.38 + i * 1.2, -0.82, 3.687), (0.065, 2.19, 0.22), 0.028, 2)
    m.box("Iron", (0, -2.01, 3.9), (11.99, 0.21, 0.42), 0.045, 3)
    m.box("Slate", (0, 4.42, 7.96), (11.99, 8.23, 7.58), 0.15, 2)
    for i in [-1, 1]:
        m.box("Paving", (i * 5.72, 0.175, 8.1), (0.52, 1.46, 7.47), 0.13, 3)
    m.box("Steel", (0, 4.17, 11.93), (11.99, 9.25, 0.43), 0.09, 2)
    for j in range(2):
        z = 5.97 + j * 3.25
        for i in range(4):
            x = -3.94 + i * 2.63
            mat = ["Mirror", "Dusk", "Home", "Shade", "Window", "Shade", "Mirror", "Home"][i + j * 4]
            m.box("Enamel", (x, 0.255, z), (2.37, 0.29, 2.38), 0.078, 2)
            m.box(mat, (x, 0.085, z), (2.07, 0.12, 2.14))
            m.box("Steel", (x, -0.008, z), (0.103, 0.102, 2.15))
            m.box("Steel", (x, -0.012, z + 0.58), (2.14, 0.116, 0.076))
            if (j + i) % 3 == 2:
                for s in range(12):
                    m.box(
                        "Iron",
                        (x, -0.002, z + 0.95 - s * 0.137),
                        (2.06, 0.09, 0.074),
                        rotation=(0.31, 0, 0),
                    )
        m.box("Iron", (0, -0.41, z - 1.32), (10.96, 1.64, 0.24), 0.068, 3)
        for h in [0, 0.52, 0.98]:
            m.rod("Steel", (-5.58, -1.14, z - 1.24 + h), (5.58, -1.14, z - 1.24 + h), 0.034, 10)
        for i in range(38):
            x = -5.32 + i * 0.287
            m.rod("Steel", (x, -1.14, z - 1.25), (x, -1.14, z - 0.248), 0.018, 7)
    # Downpipes dog-leg around the canopy. Split rings and service clips catch light.
    for k, (x, r, mat) in enumerate(
        [(-5.21, 0.11, "Copper"), (-4.91, 0.068, "Steel"), (5.23, 0.079, "Steel")]
    ):
        m.tube(
            mat,
            [
                (x, -0.59, 11.91),
                (x, -0.59, 5.64),
                (x, -0.62, 5.38),
                (x, -0.71, 5.19),
                (x, -0.89, 5.11),
                (x, -1.03, 4.98),
                (x, -1.09, 4.85),
                (x, -1.09, 4.04),
            ],
            r,
            20,
        )
        for h in range(6):
            m.hoop("Iron", (x, -0.59, 5.98 + h), (0, 0, 1), r + 0.012, 0.026, 24, 7)
    lib.model("frontage", m)
    lib.group("Podium").add("PodiumBay").add("Compressor", (-3.05, -0.47, 7.41)).add(
        "Compressor", (2.74, -0.49, 10.68)
    )


def services(lib):
    m = Mesh("MaintenanceCore")
    for side in [-1, 1]:
        m.box("Iron", (side * 0.47, 0, 5.8), (0.097, 0.13, 11.6), 0.028, 2)
    for i in range(33):
        m.rod("Nickel", (-0.46, 0, 0.24 + i * 0.34), (0.46, 0, 0.24 + i * 0.34), 0.035, 10)
    for i in range(7):
        m.tube(
            "Steel",
            [(0.65 * cos(pi * j / 18), -0.83 * sin(pi * j / 18), 2.7 + i * 1.42) for j in range(19)],
            0.039,
            9,
        )
    for i in range(1, 6):
        x = 0.65 * cos(i * pi / 6)
        y = -0.83 * sin(i * pi / 6)
        m.rod("Iron", (x, y, 2.7), (x, y, 11.29), 0.026, 9)
    lib.model("frontage", m)


def build(lib):
    gallery(lib)
    extractor(lib)
    home(lib)
    services(lib)


def gallery(lib):
    """Illuminated canopies and projecting hotel marquees around the retail podium."""
    for name, ink, word, number in [
        ("Marina", "Ice", "水上航站", "07"),
        ("Saffron", "Gold", "东岸商会", "42"),
        ("Indigo", "Pink", "幻光百货", "83"),
        ("Arbor", "Mint", "星港花园", "09"),
    ]:
        m = Mesh(name + "Mall", horizon=True)
        m.box("Iron", (0, -0.182, 5.63), (36.0, 4.51, 0.492), 0.17, 2)
        m.box(ink, (0, -2.49, 5.515), (35.8, 0.13, 0.148))
        m.box(ink, (0, -1.393, 5.36), (34.63, 0.18, 0.103))
        for j in range(7):
            x = (j - 3) * 5.79
            m.box("Steel", (x, -1.829, 2.73), (0.353, 0.535, 5.46), 0.08, 2)
            m.box(ink, (x, -2.107, 3.37), (0.09, 0.08, 3.19))
            m.beam("Steel", (x, -1.83, 4.11), (x - 0.93, -1.83, 5.39), 0.12, 0.13)
            m.beam("Steel", (x, -1.83, 4.11), (x + 0.93, -1.83, 5.39), 0.12, 0.13)
        m.box("Ink", (0, -1.736, 6.878), (19.23, 0.72, 2.591), 0.27, 3)
        m.text(ink, word, (-3.726, -2.169, 6.865), 8.13, 1.801, depth=0.066, font="han")
        m.text("Home", name.upper(), (4.77, -2.147, 6.967), 6.51, 1.222, depth=0.051)
        m.box(ink, (4.79, -2.11, 6.071), (7.26, 0.118, 0.155))
        for s in [-1, 1]:
            m.box("Slate", (s * 22.564, 0.279, 6.053), (5.534, 3.86, 12.114), 0.48, 3)
            m.box("Iron", (s * 22.55, -1.737, 7.178), (4.99, 0.388, 9.43), 0.158, 2)
            m.text(ink, number, (s * 22.51, -2.0, 8.12), 4.33, 4.49, depth=0.119, font="mono")
            for j in range(3):
                m.box(ink, (s * 22.54, -1.963, 4.26 + j * 0.46), (3.56, 0.22, 0.18))
            m.box(ink, (s * 22.51, -1.953, 10.875), (3.55, 0.19, 0.267))
            for j in [-1, 1]:
                m.box("Steel", (s * 22.56 + j * 2.46, -1.701, 5.68), (0.432, 0.845, 11.26), 0.122, 2)
        lib.model("frontage", m)
