"""Transit paving, drainage and street furniture. Street junction pitch is 96 m."""

from math import cos, pi, sin

from geometry import Mesh, frame


def paving(lib):
    m = Mesh("Quay", horizon=True, indexed=True)
    m.quad("Asphalt", (-48, -48, 0), (48, -48, 0), (48, 48, 0), (-48, 48, 0))
    for side in range(4):
        m.transform = frame((0, 0, 0), side * pi / 2)
        m.box("Paving", (26.58, 26.58, 0.066), (42.84, 42.84, 0.19))
        m.box("Cement", (5.32, 26.73, 0.079), (0.34, 42.54, 0.187))
        m.box("Cement", (26.73, 5.32, 0.079), (42.54, 0.34, 0.187))
        m.box("Basalt", (5.63, 26.73, 0.162), (0.23, 42.54, 0.009))
        m.box("Basalt", (26.73, 5.63, 0.162), (42.54, 0.23, 0.009))
        # Pedestrian crossing, cat eyes and a center turn lane.
        for i in range(15):
            m.box("TarmacInk", ((i - 7) * 0.635, 7.22, 0.002), (0.33, 3.21, 0.002))
        m.box("TarmacInk", (-2.31, 9.74, 0.002), (4.21, 0.24, 0.002))
        for sign in [-1, 1]:
            m.box("TarmacInk", (4.49 * sign, 29.0, 0.003), (0.104, 38.0, 0.002))
            m.box("Yellow", (0.096 * sign, 29, 0.003), (0.078, 38, 0.002))
            m.box("Yellow", (4.95 * sign, 28.7, 0.003), (0.095, 38.58, 0.002))
        for i in range(7):
            y = 11.5 + i * 5.5
            m.box("TarmacInk", (-3.82, y, 0.003), (0.078, 2.4, 0.002))
            m.box("TarmacInk", (3.82, y, 0.003), (0.078, 2.4, 0.002))
            m.box("Steel", (0.0, y, 0.013), (0.102, 0.22, 0.026))
            m.box("Paper", (0, y - 0.11, 0.018), (0.081, 0.018, 0.024))
            m.box("Paper", (0, y + 0.11, 0.018), (0.081, 0.018, 0.024))
        for i in range(3):
            x, y = 2.16, 15 + 12 * i
            m.box("TarmacInk", (x, y, 0.004), (0.16, 2.53, 0.002))
            for sign in [-1, 1]:
                m.box(
                    "TarmacInk",
                    (x + 0.303 * sign, y + 1.04, 0.0045),
                    (0.18, 1.38, 0.001),
                    rotation=0.47 * sign,
                )
    lib.model("road", m)

    m = Mesh("CurbRun")
    for i in range(12):
        y = i - 5.5
        m.box("Cement", (0, y, 0.132), (0.29, 0.987, 0.11), 0.016, 2)
        if i % 3 == 0:
            m.box("Iron", (-0.32, y, 0.008), (0.285, 0.73, 0.016), 0.006)
            for j in range(14):
                m.box("Night", (-0.32, y - 0.32 + j * 0.049, 0.017), (0.228, 0.026, 0.007))
        m.box("Yellow", (0.74, y, 0.172), (0.346, 0.984, 0.016))
        for j in range(5):
            m.box("Yellow", (0.62 + j * 0.06, y, 0.186), (0.03, 0.858, 0.016), 0.006)
        if i % 4 == 1:
            m.box("LED", (-0.148, y, 0.139), (0.008, 0.21, 0.027))
    lib.model("road", m)

    m = Mesh("AccessPort")
    m.rod("Iron", (0, 0, -0.04), (0, 0, 0.015), 0.52, 64)
    for i in range(4):
        m.hoop("Steel", (0, 0, 0.014), (0, 0, 1), 0.46 - 0.029 * i, 0.009, 64, 8)
    for i in range(10):
        y = (i - 4.5) * 0.071
        w = (0.35**2 - y * y) ** 0.5
        m.box("Night", (0, y, 0.018), (w * 2, 0.042, 0.014), 0.005)
        for sign in [-1, 1]:
            m.box("Steel", (sign * 0.079, y, 0.024), (0.024, 0.062, 0.009))
    m.rod("Brass", (0, 0, 0.018), (0, 0, 0.039), 0.091, 32)
    lib.model("road", m)


def furniture(lib):
    m = Mesh("GuidePost")
    z = (0, 0, 1)
    m.profile(
        "Iron",
        (0, 0, 0),
        z,
        [
            (0, 0.21),
            (0.03, 0.21),
            (0.05, 0.17),
            (0.08, 0.156),
            (0.2, 0.133),
            (0.68, 0.113),
            (0.87, 0.125),
            (0.92, 0.127),
            (0.952, 0.115),
            (0.967, 0.085),
        ],
        36,
    )
    for i in range(4):
        a = i * pi / 2
        p = (0.161 * cos(a), 0.161 * sin(a), 0)
        m.rod("Nickel", p, (p[0], p[1], 0.068), 0.021, 6)
    for h in [0.27, 0.31, 0.35, 0.73, 0.855]:
        m.hoop("Postal", (0, 0, h), z, 0.124, 0.013, 36, 8)
    m.rod("Ice", (0, 0, 0.76), (0, 0, 0.82), 0.128, 36)
    lib.model("road", m)
    m = Mesh("BentLamp", horizon=True)
    m.profile(
        "Iron",
        (0, 0, 0),
        z,
        [
            (0, 0.22),
            (0.15, 0.2),
            (0.24, 0.16),
            (0.83, 0.154),
            (0.94, 0.117),
            (1, 0.11),
            (4.8, 0.081),
            (5.34, 0.09),
        ],
        24,
    )
    for h in [0.87, 1.03, 4.88, 5.1]:
        m.hoop("Nickel", (0, 0, h), z, 0.135 if h < 2 else 0.093, 0.012, 24, 8)
    m.box("Steel", (0, 0, 2.8), (0.17, 0.17, 3.2), 0.022, 3)
    m.box("Ice", (-0.086, 0, 2.8), (0.028, 0.045, 2.91), 0.012)
    m.tube(
        "Steel",
        [
            (0, 0, 5.15),
            (0, 0, 5.5),
            (-0.05, 0, 5.72),
            (-0.16, 0, 5.87),
            (-0.35, 0, 5.95),
            (-0.72, 0, 5.97),
            (-2.5, 0, 5.97),
        ],
        0.081,
        24,
    )
    m.beam("Iron", (0, 0, 4.98), (-1.5, 0, 5.96), 0.086, 0.112, 0.022, 2)
    m.box("Enamel", (-2.2, 0, 5.925), (1.46, 0.53, 0.26), 0.085, 4)
    m.box("White", (-2.23, 0, 5.782), (1.25, 0.43, 0.05), 0.02, 2)
    for i in range(9):
        m.box("Steel", (-2.76 + i * 0.135, 0, 6.056), (0.049, 0.39, 0.052), 0.012, 2)
    lib.model("road", m)
    lib.group("Streetlight").add("BentLamp").lamp(
        (-2.13, 0, 5.48), "ffdbaa", 74, 11, 0.67, target=(-2.8, 0, 0), cone=61
    )


def build(lib):
    paving(lib)
    furniture(lib)
