"""Street coordinates, repeatable district assemblies and the port skyline."""

from random import Random

PARKS = {(0, -2), (-3, 1), (2, 2), (-4, -3), (-7, 5), (6, -7), (7, 4)}


def boulevard(lib):
    g = lib.group("Boulevard")
    for side in [-1, 1]:
        yaw = 0 if side > 0 else 180
        for j in range(6):
            y = 18 - j * 12
            g.add("CurbRun", (side * 5.31, y, 0), yaw)
            g.add("AccessPort", (side * 1.56, y - 3.64, 0))
            if j % 2 == 0 or j == 1:
                # The long suspended arms must keep the projecting shop signs clear.
                dy = -12.6 if j == 2 else -5.56 if j == 1 else -4.36
                g.add("Streetlight", (side * 5.91, y + dy, 0.16), yaw)
            bay = (side * 10.5, y, 0.16)
            ident = (
                ["TeaHouse", "Clinic", "Shio", "Splice", "Transit", "Hotel"]
                if side == 1
                else ["Transit", "Docks", "Halo", "TeaHouse", "Clinic", "Shio"]
            )[j]
            g.add("Podium", bay, -side * 90).add(ident + "Marquee", bay, -side * 90)
            interior = {
                "Shio": "ShioDining",
                "TeaHouse": "TeaLounge",
                "Halo": "ArcadeHall",
                "Clinic": "StationDoors",
                "Transit": "StationDoors",
            }.get(ident, "RollUp")
            g.add(interior, bay, -side * 90)
            if ident in ("Docks", "Transit", "Hotel"):
                for k in range(2):
                    g.add("Soda", (side * 9.43, y - 4 + k * 1.43, 0.16), -side * 90)
                g.add("PotGreen", (side * 9.26, y + 4.11, 0.16), j * 33)
            if ident in ("TeaHouse", "Shio", "Docks"):
                g.add("FestivalRow", bay, -side * 90)
            height = [9.29, 9.38, 9.02, 9.68, 9.35, 10.5][j]
            center = (side * 7.86, y + 1.38 * side, height)
            g.add(ident + "Neon", center)
            g.add("MastBracket", (side * 7.86, center[1] + 0.22, height), yaw)
            if j % 2 == 1:
                g.add("MaintenanceCore", (side * 9.1, y + 5.54, 0.16), -side * 90)
            if j != 2:
                g.add(
                    "Phoenix" if (j + side) % 3 else "ScarletTree",
                    (side * 7.22, y + 2.4, 0.16),
                    yaw + j * 23,
                    0.86,
                )
            for i in range(5):
                g.add("GuidePost", (side * 5.62, y - 3 + i * 1.72, 0.16))
                g.lamp((side * 5.66, y - 3 + i * 1.72, 0.95), "afeaff", 1.85, 3.5, 0.163, shadows=False)
    g.add("NightCab", (-3.418, -1.847, 0.011), -3)
    g.add("NightCab", (3.483, 15.6, 0.011), 179)
    lib.root.add("Boulevard")


def district_edges(lib):
    # One corner per block, repeated with a different storefront on each side.
    # The row is centered on the building, faces south and is 96 m across.
    for index, (name, tree, hue) in enumerate(
        [
            ("Marina", "Phoenix", "4ae2ff"),
            ("Saffron", "ScarletTree", "ffa347"),
            ("Indigo", "Phoenix", "d15dff"),
            ("Arbor", "ScarletTree", "3affe1"),
        ]
    ):
        g = lib.group(name + "Walk")
        g.add(name + "Mall", (0, -31.12, 0.16))
        g.add("Streetlight", (-19.6, -41.61, 0.16), -90)
        g.add(tree, (11.71, -38.52, 0.16), index * 87, 1.06 + 0.15 * (index % 2))
        g.add("GuidePost", (-32.23, -41.71, 0.16))
        g.add("GuidePost", (-36.23, -41.71, 0.16))
        g.lamp((0, -32.27, 5.126), hue, 70.0, 13.65, 0.49, target=(1, -32.27, 5.126), length=18)
        g.lamp((-30.03, -30.22, 6.637), hue, 106, 10.5, 0.31, target=(-24.01, -28.68, 3.78), cone=44)
        g.add("AccessPort", (-28.7, -45.4, 0.0))


def skyline(lib, size=12):
    rng = Random(52041)
    district_edges(lib)
    for x in range(-size, size + 1):
        for y in range(-size, size + 1):
            lib.root.add("Quay", (x * 96, 36 + y * 96, 0))
    for i in range(-size, size):
        for j in range(-size, size):
            x, y = 48 + i * 96, 84 + j * 96
            mode = (i // 3 + j // 2) % 4
            if (i * 173 + j * 113) % 7 == 3 and x > 100 or (i * 73 + j * 17) % 9 == 3 and x < 0:
                lib.root.add("NightCab", (x + 21.723, y - 44.818, 0.013), 90)
            choices = ["Marina", "Saffron", "Indigo", "Arbor"]
            for side in range(4):
                if side in [1, 3] and ((i == -1 and side == 1) or (i == 0 and side == 3)) and j == -1:
                    continue
                neighborhood = choices[(mode + rng.choice([0, 0, 0, 1, -1])) % 4]
                lib.root.add(neighborhood + "Walk", (x, y, 0), side * 90)
            if (i, j) in PARKS:
                lib.root.add("TidePark", (x, y, 0.16), rng.choice([0, 90, 180, 270]))
                continue
            # Alternating low freight platforms and tall residential blocks give
            # the aerial path several genuinely different occlusion patterns.
            if ((i + j * 3) % 11 == 5 or i in [2, 3] and j % 5 == 0) and abs(x) + abs(y) > 155:
                lib.root.add("CryogenicWorks", (x, y, 0), rng.randrange(4) * 90)
                continue
            lib.root.add("Exchange", (x, y, 0))
            weight = [
                (26, 28, 16, 8, 22),
                (37, 13, 8, 4, 38),
                (14, 38, 15, 22, 11),
                (18, 12, 8, 3, 59),
            ][mode]
            skyline_parts = []
            for dx in [-1, 1]:
                for dy in [-1, 1]:
                    p = (x + dx * 14, y + dy * 14, 12)
                    tower = rng.choices(
                        [
                            "LanternTerrace",
                            "Breakwater",
                            "KeelObservatory",
                            "SpiralHotel",
                            "HangingGalerie",
                        ],
                        weight,
                    )[0]
                    h = rng.uniform(0.52, 1.47)
                    if abs(p[0]) < 48 and abs(p[1]) < 42:
                        h *= 0.77
                    if dx == dy and rng.random() < 0.09:
                        skyline_parts.append(("SkyRescue", p))
                        continue
                    if abs(p[0]) < 50 and j == 0:
                        tower = "SpiralHotel" if i == 0 and dy == 1 else "LanternTerrace"
                        h = 1.24 if tower == "SpiralHotel" else 0.76
                    # A rotating series of conservatories fixes the silhouette
                    # of the garden districts. Keep the market sightline clear.
                    gardens = (i * 11 + j * 5 + dx * 3 + dy) % 8 == 0 and abs(x) + abs(y) > 152
                    if gardens or p[:2] in {(-34, -122), (-62, -26), (62, 98)}:
                        # Vary the rooftop without disturbing the layout RNG.
                        station = (i * 37 + j * 53 + dx + dy * 7) % 5
                        tower = ("Nursery", "SeedBank", "WeatherStation", "SeedBank", "WeatherStation")[
                            station
                        ]
                        if p[:2] == (-34, -122):
                            tower = "Nursery"
                        h = 0.71 + 0.24 * h
                    skyline_parts.append((tower, p, rng.choice([0, 90, 180, 270]), (0.94, 0.94, h)))
            # Keep the procedural skyline stable around hand-placed landmarks.
            if (i, j) == (-2, -2):
                lib.root.add("Longmen", (x, y, 12.057), -38)
            elif (i, j) in {(-1, 0), (5, 5), (-4, -7), (7, -5), (-9, 4)}:
                lib.root.add("Observatory", (x, y, 12.057), 15.0 if i == -1 else 90.0 * mode)
            else:
                for part in skyline_parts:
                    lib.root.add(*part)
    lib.root.add("MeridianGate", (0, 55, 0))
    limit = size * 96 - 48
    for j in range(-(size // 2), size // 2 + 1):
        y = 32 + j * 192
        for i in range(-size, size):
            lib.root.add("LineSeven", (96 * i + 24, y, 0))
        if -1 <= j <= 1:
            start = -293.8 if j == 0 else -12 + j * 71
            lib.shuttles.append(
                {
                    "assembly": "HarborLocal",
                    "pos": [start, y, 0],
                    "speed": 9.5 + j * 1.2,
                    "limit": limit,
                }
            )


def build(lib):
    skyline(lib)
    boulevard(lib)
