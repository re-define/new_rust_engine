"""Hanging gardens, helical service rails and a photovoltaic flower over the nursery."""

from math import cos, pi, sin, tau
from random import Random

from garden import Z, blade, polar
from geometry import Mesh, frame

BAYS = 28
PITCH = 15.6
TIERS = 7
ROOF = TIERS * PITCH


def drum(m):
    rng = Random(9211)
    # Individual recessed panes follow the taper of the building. A catwalk
    # and its three continuous handrails separate each pair of nursery floors.
    for level in range(TIERS):
        z = PITCH * level
        radius = 8.35 + 0.451 * sin(level * 1.83)
        m.profile(
            "Petrol",
            Z * z,
            Z,
            [
                (0, 10.5),
                (0.55, 11.64),
                (0.81, 11.66),
                (1.4, 11.22),
                (1.68, 10.17),
                (1.76, radius),
                (PITCH, radius),
            ],
            112,
        )
        m.profile("Bamboo", Z * z, Z, [(0.52, 11.72), (0.72, 11.76), (0.96, 11.67)], 112, cap=False)
        m.hoop("Mint", Z * (z + 0.47), Z, 11.63, 0.109, 144, 10)
        for h in [1.61, 2.07, 2.55]:
            m.hoop("Copper" if h < 2.54 else "Brass", Z * (z + h), Z, 10.63, 0.048, 112, 8)
        for bay in range(BAYS):
            yaw = tau * (bay + level * 0.31) / BAYS
            m.transform = frame((0, 0, z), yaw)
            m.rod("Brass", (0, -10.63, 1.26), (0, -10.63, 2.58), 0.059, 12)
            m.box("Steel", (0, -radius - 0.103, 8.6), (0.16, 0.32, 13.8), 0.048, 2)
            for floor in range(4):
                h = 3.49 + floor * 3.403
                color = rng.choices(["Shade", "Mirror", "Home", "Dusk", "Window"], [13, 10, 6, 7, 3])[0]
                pane = 1.68 + (radius - 8.35) * 0.22
                m.transform = frame((0, 0, z), yaw + pi / BAYS)
                m.box("Iron", (0, -radius - 0.097, h), (pane + 0.126, 0.306, 3.186), 0.119, 1)
                m.box(color, (0, -radius - 0.26, h + 0.146), (pane - 0.151, 0.091, 2.41))
                m.box("Copper", (0, -radius - 0.327, h - 0.037), (pane, 0.059, 0.131))
                if (floor + bay * 2 + level) % 5 == 2:
                    for x in [-0.52, -0.25, 0.02, 0.29, 0.56]:
                        m.box(
                            "Slate",
                            (x, -radius - 0.415, h + 0.72),
                            (0.072, 0.357, 1.239),
                            rotation=0.33,
                        )
        m.transform = frame((0, 0, 0))
        for k in range(5):
            h = z + 1.741 + k * 3.411
            m.hoop("Brass" if k == 4 else "Enamel", Z * h, Z, radius + 0.178, 0.153, 112, 8)


def pendant_gardens(m):
    # Each root is physically anchored in a planter. Leaves curve down along
    # the face of the balcony and turn outwards at the ends of the shoots.
    rng = Random(710519)
    for level in range(TIERS):
        for bay in range(BAYS):
            a = tau * (bay + level * 0.31) / BAYS
            d, tangent = polar(a), polar(a + pi / 2)
            soil = d * 10.958 + Z * (PITCH * level + 1.43)
            for i in range(7):
                root = soil + tangent * ((i - 3) * 0.335)
                v = d * rng.uniform(0.581, 1.087) + tangent * rng.uniform(-0.23, 0.23)
                drop = rng.uniform(0.9, 3.28) * (0.04 if level == 0 else 1.0)
                lift = rng.uniform(0.92, 2.05)
                curve = [
                    root + v * (2 * t - t * t) + Z * (lift * t * (1 - t) - drop * t * t)
                    for t in (k / 8 for k in range(9))
                ]
                m.tube("Moss", curve, 0.021, 6)
                for j, p in enumerate(curve):
                    tilt = rng.uniform(0.37, 0.75)
                    side = (1 - 2 * (j % 2)) * tangent
                    axis = side * tilt + d * 0.25 + Z * (0.565 - 0.097 * j)
                    leaf = rng.choice(["Jade", "Moss", "Emerald", "Tip" if j == 8 else "Jade"])
                    blade(m, leaf, p, axis, d * 0.137 - side * 0.09, 0.29, 0.25, 6, 0.43)


def helical_frame(m):
    for i in range(5):
        a = i * tau / 5
        for side in [-1, 1]:
            # Copper heat pipes straddle a steel backbone. The outside rail
            # is a much thinner luminous tube, with regular maintenance ties.
            def point(u, r, da=0, a=a, side=side):
                return polar(a + side * u * pi * 0.937 + da) * (r + 0.31 * cos(tau * u * TIERS)) + Z * (
                    ROOF * u
                )

            for mat, r, da, gauge, n in [
                ("Petrol", 12.51, -0.019, 0.292, 16),
                ("Copper", 12.62, 0.017, 0.171, 12),
                ("Mint" if side == 1 else "Gold", 12.864, -0.022, 0.084, 8),
            ]:
                m.tube(mat, [point(j / 182, r, da) for j in range(183)], gauge, n, caps=True)
            for j in range(47):
                u = (j + 0.5) / 47
                m.rod("Brass", point(u, 12.4, -0.038), point(u, 12.63, 0.035), 0.047, 8)
                if j % 3 == 0:
                    m.rod("Steel", point(u, 8.67), point(u, 12.48), 0.138, 12)
        # At the top the trusses turn inwards to carry the lantern.
        m.tube(
            "Petrol",
            [
                polar(a + pi) * (12.65 - 3.15 * t) + Z * (ROOF + t * 6.27)
                for t in (j / 12 for j in range(13))
            ],
            0.41,
            20,
            caps=True,
        )


def water_stations(m):
    """Pairs of pressure vessels mounted on each ring feed the overhead irrigation lines."""
    for level in range(TIERS):
        for bay in range(0, BAYS, 4):
            yaw = tau * (bay + level * 0.31) / BAYS
            m.transform = frame((0, 0, PITCH * level), yaw)
            # Raised floor, mounting rails and an access grate.
            m.box("Iron", (0, -9.37, 3.71), (3.14, 3.21, 0.35), 0.127, 2)
            for x in (-1.248, 1.248):
                m.beam("Steel", (x, -8.04, 1.75), (x, -10.49, 3.66), 0.216, 0.326, 0.036)
                m.rod("Copper", (x, -9.92, 3.802), (x, -9.92, 12.12), 0.078, 12)
            for k in range(17):
                m.box("Steel", ((k - 8) * 0.164, -10.31, 3.924), (0.091, 1.253, 0.084))
            for sign in (-1, 1):
                x = sign * 0.639
                base = polar(0) * x + polar(-pi / 2) * 9.871 + Z * 3.887
                m.profile(
                    "Petrol" if sign == 1 else "Pearl",
                    base,
                    Z,
                    [
                        (0, 0.286),
                        (0.24, 0.41),
                        (0.43, 0.493),
                        (0.49, 0.495),
                        (5.06, 0.495),
                        (5.21, 0.449),
                        (5.322, 0.327),
                        (5.379, 0.155),
                        (5.61, 0.149),
                    ],
                    28,
                )
                for h in [0.72, 2.48, 4.83]:
                    m.hoop("Brass", base + Z * h, Z, 0.501, 0.07, 28, 8)
                # Indicator strips, pressure gauge and the return pipe.
                m.box("Cable", (x, -10.361, 7.524), (0.227, 0.067, 1.735), 0.028)
                for k in range(9):
                    m.box(
                        "LED" if (k + level + sign) % 8 < 6 else "Night",
                        (x, -10.403, 6.852 + k * 0.161),
                        (0.142, 0.021, 0.093),
                    )
                m.profile(
                    "Copper",
                    base + Z * 1.6,
                    (0, -1, 0),
                    [(0.434, 0.28), (0.582, 0.264), (0.607, 0.24)],
                    24,
                )
                m.rod("Bone", (x, -10.458, 5.487), (x, -10.49, 5.487), 0.212, 24)
                m.beam("Satin", (x, -10.498, 5.487), (x + sign * 0.127, -10.498, 5.6), 0.035)
                m.tube(
                    "Copper",
                    [
                        (x, -9.871, 9.32),
                        (x, -9.871, 10.99),
                        (x, -9.79, 11.24),
                        (x, -9.503, 11.338),
                        (x, -7.921, 11.338),
                    ],
                    0.148,
                    16,
                )
            m.box("Iron", (0, -9.571, 12.69), (2.894, 3.356, 1.742), 0.153, 2)
            # Two outward-facing heat exchangers with curved blades and real wire guards.
            for x in [-0.677, 0.677]:
                pos = polar(0) * x + polar(-pi / 2) * 11.26 + Z * 12.69
                axis = polar(-pi / 2)
                m.rod("Night", pos - axis * 0.1, pos + axis * 0.027, 0.591, 36)
                for blade_index in range(7):
                    a = tau * blade_index / 7
                    blade_points = []
                    for k in range(6):
                        t = k / 5
                        for side in [-1, 1]:
                            theta = a + t * 0.75 + side * (0.36 - 0.173 * t)
                            radial = polar(0) * cos(theta) + Z * sin(theta)
                            blade_points.append(
                                pos + axis * (0.083 + side * 0.035) + radial * (0.099 + 0.434 * t)
                            )
                    base = m.push(blade_points)
                    for k in range(base, base + 10, 2):
                        m.face("Steel", (k, k + 2, k + 3, k + 1), True)
                m.rod("Brass", pos, pos + axis * 0.171, 0.155, 24)
                for radius in [0.345, 0.56]:
                    m.hoop("Steel", pos + axis * 0.155, axis, radius, 0.024, 32, 6)
                for a in [0, pi * 0.5]:
                    r = (polar(0) * cos(a) + Z * sin(a)) * 0.591
                    m.rod("Steel", pos + axis * 0.147 - r, pos + axis * 0.147 + r, 0.028, 8)
    m.transform = frame((0, 0, 0))


def roof(m):
    # All three roof variants seat on the same trusses.
    c = Z * 0
    m.profile(
        "Brass",
        c,
        Z,
        [
            (0, 8.346),
            (0.53, 10.23),
            (1, 10.1),
            (1.21, 7.941),
            (3, 6.56),
            (6.2, 9.27),
            (6.75, 9.519),
            (7.243, 8.38),
        ],
        128,
    )
    for h, r in [(0.61, 10.15), (6.83, 9.49), (7.391, 8.433)]:
        m.hoop("Gold", c + Z * h, Z, r, 0.151, 144, 10)
    for i in range(72):
        a = tau * i / 72
        m.rod("Enamel", c + polar(a) * 7.928 + Z * 1.56, c + polar(a) * 9.259 + Z * 6.53, 0.264, 10)


def lotus(m):
    # Overlapping fluted solar collectors, a central seed cap and a beacon.
    c = Z * 0
    m.ball("AmberGlass", c + Z * 6.55, (7.03, 7.03, 4.1), 96, 29)
    for inner in [False, True]:
        for i in range(12):
            yaw = tau * i / 12 + (pi / 12 if inner else 0)

            def vertex(t, u, yaw=yaw, inner=inner):
                radius = (6.3 - 2.3 * t if inner else 8.42 + 4.31 * t) + 0.73 * sin(pi * t)
                angle = yaw + u * (0.22 * sin(pi * t) ** 0.64 + 0.017) + t * 0.38
                h = (
                    6.86
                    + (16.8 if inner else 11.753) * t
                    + 2.34 * t * (1 - t)
                    + 0.56 * u * u * sin(pi * t)
                )
                return c + polar(angle) * radius + Z * h

            # The ribs taper with the petal. Reverse the inside surface too,
            # since both faces are visible from the observation platform.
            points = [vertex(j / 28, k / 5) for j in range(29) for k in range(-5, 6)]
            start = m.push(points)
            back = m.push(p - Z * 0.131 for p in points)
            for j in range(28):
                for k in range(10):
                    a = j * 11 + k
                    face = (a, a + 1, a + 12, a + 11)
                    tint = "LotusGlow" if inner else "Petrol"
                    m.face(tint, (start + idx for idx in face), True)
                    m.face("Tea" if inner else "Copper", (back + idx for idx in reversed(face)), True)
            for rib in [-1, 0, 1]:
                mat = "Gold" if inner else ("Mint" if rib else "Bamboo")
                m.tube(
                    mat,
                    [vertex(k / 28, rib) for k in range(29)],
                    0.081 if rib else 0.138,
                    10,
                    caps=True,
                )
    m.profile("Enamel", c, Z, [(6.48, 2.38), (10.77, 2.11), (17.39, 0.991), (27.29, 0.14)], 48)
    m.ball("Flame", c + Z * 27.3, 0.333, 32, 16)


def hydroponics(m):
    """The seed vaults have illuminated glass gores and a ring of slim intake stacks."""
    c = Z * 7.18
    for index in range(20):
        a = tau * index / 20

        def pane(t, u, a=a):
            theta = 1.52 * t
            return (
                c
                + polar(a + (tau / 20) * u + t * 0.451) * (7.93 * cos(theta))
                + Z * (8.89 * sin(theta))
            )

        for band in range(8):
            for u in range(4):
                p = m.push(
                    pane(v / 8, s / 4)
                    for v, s in [(band, u), (band, u + 1), (band + 1, u + 1), (band + 1, u)]
                )
                tint = ["Aquamarine", "Glass", "Aquamarine", "Window", "Glass"][
                    (index * 7 + band // 3) % 5
                ]
                m.face(tint, (p, p + 1, p + 2, p + 3), True)
        m.tube("Brass", [pane(k / 32, 0) for k in range(33)], 0.139, 12)
        if index % 5 == 2:
            m.tube("Mint", [pane(k / 32, 0.032) for k in range(33)], 0.112, 12)
        if index % 5 == 0:
            foot = polar(a) * 8.832 + Z * 6.38
            m.profile(
                "Petrol",
                foot,
                Z,
                [(0, 0.51), (0.51, 0.706), (1.19, 0.518), (3.667, 0.367), (4.253, 0.496), (4.6, 0.485)],
                28,
            )
            for h in (3.989, 4.38):
                m.hoop("Ice", foot + Z * h, Z, 0.506, 0.037, 32, 8)
    for k in (1, 3, 5, 7):
        f = 1.52 * k / 8
        m.hoop("Copper", c + Z * (8.89 * sin(f)), Z, 7.92 * cos(f), 0.119, 128, 10)
    m.profile("Brass", c, Z, [(8.623, 1.36), (9.166, 0.721), (9.429, 0.491), (17.115, 0.093)], 40)
    m.ball("Mint", c + Z * 17.1, 0.21, 20, 12)


def receiver(m):
    """The weather station is a gimballed dish, complete with feed horns and braces."""
    c = Z * 7.041
    m.profile("Steel", c, Z, [(0, 4.81), (0.687, 4.79), (2.18, 2.89), (3.71, 1.936), (5.43, 1.931)], 64)
    for i in range(24):
        a = i * tau / 24
        m.rod("Brass", c + polar(a) * 6.963, c + polar(a) * 2.083 + Z * 3.61, 0.146, 12)
    m.hoop("Apricot", c + Z * 0.69, Z, 4.741, 0.16, 64, 10)
    for x in (-2.955, 2.955):
        m.beam("Postal", (x, 0, 8.443), (x, 0, 13.227), 1.042, 2.4, 0.197, 3)
    m.rod("Steel", (-3.85, 0, 13.011), (3.85, 0, 13.011), 1.12, 48)
    m.transform = frame((0, 0, 13.011), (0.74, 0, 0))

    def dish(t):
        return 1.179 + 4.137 * t * t

    m.profile(
        "Nickel", Z * 0, Z, [(dish(t / 40), 0.167 + 10.129 * t / 40) for t in range(41)], 96, cap=False
    )
    m.profile(
        "Mirror",
        Z * 0,
        -Z,
        [(-dish(t / 40) - 0.091, 0.167 + 10.129 * t / 40) for t in range(41)],
        96,
        cap=False,
    )
    m.hoop("Rose", Z * dish(1), Z, 10.29, 0.137, 128, 12)
    for i in range(24):
        a = i * tau / 24
        m.tube(
            "Steel",
            [polar(a) * (0.167 + 10.129 * k / 32) + Z * (dish(k / 32) - 0.044) for k in range(33)],
            0.142,
            10,
        )
        if i % 6 == 0:
            m.rod("Copper", polar(a) * 8.91 + Z * 4.24, Z * 11.27, 0.126, 14)
    m.profile(
        "Petrol",
        Z * 0,
        Z,
        [
            (0.311, 1.052),
            (2.683, 0.698),
            (10.681, 0.167),
            (11.113, 1.091),
            (11.83, 0.945),
            (12.194, 0.368),
        ],
        40,
    )
    m.hoop("Cream", Z * 11.42, Z, 1.012, 0.072, 48, 10)
    m.ball("Scarlet", Z * 12.21, 0.312, 32, 16)
    m.transform = frame((0, 0, 0))


def build(lib):
    tower = Mesh("GlassOrchid", horizon=True)
    tower.props["voxel_surfaces"] = ["Jade", "Moss", "Emerald", "Tip"]
    drum(tower)
    pendant_gardens(tower)
    helical_frame(tower)
    water_stations(tower)
    tower_key = lib.model("conservatory", tower)
    local = lib.group("OrchidDrum").add(tower_key)
    for level in [1, 3, 5]:
        for sector in range(3):
            angle = tau * sector / 3 + level * 0.314
            d = polar(angle)
            center = d * 11.847 + Z * (PITCH * level + 4.93)
            local.lamp(
                center, "80ffac", 53, 10.97, 0.54, target=center - Z * 4.471, cone=54, shadows=False
            )
    for name, model, ornament, tint in [
        ("Nursery", "LotusCrown", lotus, "ff854b"),
        ("SeedBank", "JadeDome", hydroponics, "62ffda"),
        ("WeatherStation", "CloudRadar", receiver, "6ccaff"),
    ]:
        top = Mesh(model, horizon=True)
        roof(top)
        ornament(top)
        lib.model("conservatory", top)
        station = lib.group(name).add("OrchidDrum").add(model, (0, 0, ROOF))
        station.lamp((0, 0, ROOF + 18.0), tint, 266.0, 22.0, 1.349)
