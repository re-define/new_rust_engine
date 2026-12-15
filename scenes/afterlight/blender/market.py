"""Vending bays, retro cabinets and shop windows along the pedestrian arcade."""

from random import Random

from geometry import Mesh

Z = (0, 0, 1)


def vending(lib):
    m = Mesh("VendingCabinet")
    m.box("Red", (0, 0, 1.08), (1.32, 0.842, 2.07), 0.079, 4)
    m.box("Iron", (0, 0, 0.07), (1.18, 0.74, 0.14), 0.022, 2)
    m.box("Night", (0, -0.444, 0.35), (0.78, 0.108, 0.25), 0.032, 2)
    m.box("Iron", (0, -0.504, 0.364), (0.678, 0.017, 0.126), 0.007)
    m.box("Bone", (-0.001, -0.446, 1.407), (1.192, 0.061, 1.08), 0.022, 2)
    m.box("Ink", (-0.001, -0.481, 1.407), (1.107, 0.064, 0.984), 0.019, 2)
    m.box("Home", (0, -0.519, 1.407), (1.065, 0.031, 0.934))
    m.box("Ink", (0.349, -0.458, 0.722), (0.289, 0.078, 0.261), 0.035, 2)
    m.box("Mint", (0.34, -0.498, 0.767), (0.197, 0.01, 0.074))
    m.box("Steel", (0.341, -0.498, 0.663), (0.211, 0.032, 0.041), 0.012)
    m.text("White", "SODA", (-0.25, -0.441, 0.68), 0.59, 0.205, depth=0.021)
    m.text("White", "24H", (0.0, -0.445, 2.016), 0.318, 0.104, depth=0.021, font="mono")
    rng = Random(32)
    for j in range(3):
        z = 0.983 + j * 0.306
        m.box("Steel", (0, -0.596, z), (1.11, 0.171, 0.055), 0.01)
        m.box("White", (0, -0.582, z + 0.254), (1.0, 0.083, 0.012))
        for i in range(8):
            x = (i - 3.5) * 0.128
            mat = rng.choice(["Cobalt", "Orange", "Petrol", "Red", "Velvet", "Satin", "AmberGlass"])
            m.profile(
                mat,
                (x, -0.599, z + 0.03),
                Z,
                [
                    (0, 0.043),
                    (0.014, 0.045),
                    (0.028, 0.049),
                    (0.173, 0.049),
                    (0.191, 0.042),
                    (0.208, 0.043),
                ],
                14,
            )
            m.rod("Nickel", (x, -0.599, z + 0.234), (x, -0.599, z + 0.242), 0.043, 14)
            m.rod("Bone", (x, -0.599, z + 0.081), (x, -0.599, z + 0.131), 0.05, 14)
            m.box("Mint" if i != 2 else "Scarlet", (x, -0.687, z), (0.071, 0.013, 0.021), 0.004)
    lib.model("equipment", m)
    lib.group("Soda").add("VendingCabinet").lamp((0, -0.917, 1.5), "ffd6b2", 2.1, 2.3, 0.31)


def arcade(lib):
    m = Mesh("ArcadeUnit")
    m.box("Ink", (0, 0, 0.77), (1.12, 0.88, 1.54), 0.092, 4)
    m.box("Enamel", (0, 0, 1.58), (1.14, 0.88, 0.97), 0.109, 3)
    m.box("Night", (0, -0.473, 1.57), (1.08, 0.182, 0.81), 0.066, 3)
    m.box("Glass", (0, -0.574, 1.57), (0.907, 0.082, 0.653), 0.04, 2)
    m.box("Violet", (0, -0.48, 1.994), (1.1, 0.246, 0.046))
    m.text("Ice", "VOID", (0.0, -0.642, 1.69), 0.658, 0.188, depth=0.028)
    for j, w in enumerate([0.377, 0.296, 0.318, 0.244]):
        m.box("Rose" if j == 0 else "LED", (0, -0.62, 1.471 - 0.053 * j), (w, 0.012, 0.022))
    m.box("Violet", (0, -0.543, 1.059), (1.22, 0.563, 0.174), 0.056, 3)
    m.box("Iron", (0, -0.558, 1.14), (1.194, 0.521, 0.043), 0.018, 2)
    for j in [-1, 1]:
        m.box("Rose", (j * 0.554, -0.417, 0.66), (0.031, 0.09, 0.78))
        x = j * 0.256 - 0.08
        m.rod("Steel", (x, -0.621, 1.16), (x, -0.621, 1.276), 0.015, 12)
        m.ball("Red", (x, -0.621, 1.298), 0.046, 18, 10)
        for i in range(3):
            h = x + 0.104 + 0.079 * i
            m.rod("Ice", (h, -0.578, 1.161), (h, -0.578, 1.187), 0.031, 18)
    m.box("Steel", (0, -0.451, 0.685), (0.204, 0.129, 0.369), 0.026, 2)
    for x in [-0.044, 0.044]:
        m.box("Scarlet", (x, -0.515, 0.756), (0.058, 0.02, 0.089))
        m.box("Ink", (x, -0.533, 0.758), (0.011, 0.025, 0.062))
    lib.model("equipment", m)
    room = lib.group("ArcadeHall")
    for i in range(5):
        for s in [-1, 1]:
            room.add("ArcadeUnit", (4.51 * s, 1.2 + 1.37 * i, 0.063), -s * 90)
            room.add("TurnerStool", (3.294 * s, 1.187 + 1.37 * i, 0.063), -s * 90, 0.875)
        room.add("ArcadeUnit", ((i - 2) * 1.53, 7.62, 0.063))
    for x in [-4.12, 4.12]:
        room.lamp((x, 3.9, 2.24), "3e87ff" if x > 0 else "ff257b", 9.3, 6, 0.29, (x, 5, 2.24), length=6)
    room.lamp((0, 6.21, 2.76), "5930ff", 14, 6, 0.51)
    room.lamp((0, 0.65, 3.21), "ff2191", 15, 7, 0.27, (1, 0.65, 3.21), length=8.75)
    m = Mesh("Portal")
    for sign in [-1, 1]:
        m.box("Enamel", (sign * 4.11, 0.15, 1.85), (2.94, 0.62, 3.68), 0.174, 3)
        m.box("Iron", (sign * 4.11, -0.18, 1.853), (2.49, 0.21, 3.16), 0.091, 2)
        m.box("Ice", (sign * 3.99, -0.288, 1.852), (1.84, 0.067, 0.045))
        for k in range(3):
            z = 0.946 + k * 0.874
            m.box(
                "Pink", (sign * 4.12, -0.299, z), (0.899, 0.058, 0.089), rotation=(0, sign * 0.738, 0)
            )
        m.text("Pink", "HALO", (sign * 4.132, -0.379, 2.92), 1.98, 0.471, font="mono")
        m.text("Ice", "01", (sign * 4.121, -0.352, 0.568), 0.68, 0.527, font="mono")
    for j in range(7):
        y = 0.34 + j * 1.14
        col = "Pink" if j % 2 == 0 else "Violet"
        m.box(col, (0, y, 3.35), (5.33, 0.078, 0.083), 0.025)
        for side in [-1, 1]:
            x = side * 2.61
            m.box(col, (x, y, 1.77), (0.083, 0.078, 3.16), 0.019)
        m.box(col, (0, y, 0.079), (5.29, 0.071, 0.021))
    lib.model("equipment", m)
    room.add("Portal").add("Soda", (-4.14, -0.862, 0))


def shutters(lib):
    m = Mesh("StationDoors")
    m.box("Enamel", (0, 0.48, 1.84), (11.45, 0.79, 3.64), 0.096, 3)
    for side in [-1, 1]:
        m.box("Steel", (side * 1.31, 0.03, 1.81), (2.6, 0.19, 3.21), 0.057, 2)
        m.box("Shade", (side * 1.31, -0.071, 1.92), (2.23, 0.06, 2.47), 0.026, 2)
        m.box("Window", (side * 1.31, -0.109, 2.879), (2.1, 0.035, 0.294))
        m.box("Yellow", (side * 1.31, -0.133, 1.209), (2.37, 0.042, 0.093))
        m.box("Nickel", (side * 0.26, -0.21, 1.57), (0.033, 0.093, 0.907), 0.012)
        m.box("Slate", (side * 4.42, -0.05, 1.8), (2.35, 0.33, 3.33), 0.095, 2)
        for j in range(20):
            m.box("Iron", (side * 4.42, -0.231, 0.337 + j * 0.147), (2.11, 0.068, 0.092), 0.019)
        m.box("Ice", (side * 2.842, -0.092, 1.786), (0.092, 0.164, 3.16))
        for j in range(6):
            m.box(
                "AmberGlass",
                (side * (3.82 + j * 0.24), -0.293, 2.34),
                (0.11, 0.052, 0.74),
                0.028,
                2,
                rotation=(0, 0.47, 0),
            )
    m.text("White", "07   >    EAST", (0.0, -0.16, 3.419), 4.81, 0.247, depth=0.068, font="mono")
    lib.model("equipment", m)
    m = Mesh("RollUp")
    m.box("Iron", (0, 0.41, 1.81), (11.32, 0.72, 3.6))
    for i in range(3):
        x = (i - 1) * 3.68
        for j in range(26):
            m.box("Steel", (x, 0.015, 0.19 + j * 0.125), (3.45, 0.13, 0.115), 0.024)
        m.box("Enamel", (x, -0.048, 0.183), (3.55, 0.177, 0.22), 0.042, 2)
        m.text("Ink", f"B / 0{i + 1}", (x, -0.082, 1.475), 2.21, 0.49, depth=0.02, font="mono")
        m.box("Postal", (x, -0.082, 1.816), (2.12, 0.027, 0.07))
        m.box("Home", (x, -0.048, 3.304), (3.42, 0.163, 0.18))
    lib.model("equipment", m)
    m = Mesh("Laneway")
    for s in [-1, 1]:
        m.box("Iron", (s * 4.33, 0.12, 1.81), (2.62, 0.48, 3.59), 0.076, 2)
        for i in range(11):
            m.box("Cedar", (s * 4.34 + (i - 5) * 0.218, -0.176, 1.826), (0.128, 0.143, 3.44), 0.043, 2)
        m.box("Window", (s * 4.33, -0.283, 1.819), (1.38, 0.064, 2.56))
        m.text("Ink", "茶", (s * 4.33, -0.351, 1.94), 0.93, 0.94, font="han")
    lib.model("equipment", m)
    g = lib.group("TeaLounge").add("Laneway")
    for sign in [-1, 1]:
        for y in [2.13, 5.22]:
            x = sign * 3.312
            g.add("DiningTable", (x, y, 0.062))
            g.add("Banquette", (x, y + 0.86, 0.062))
            g.add("Banquette", (x, y - 0.86, 0.062), 180)
            g.add("WarmPendant", (x, y, 2.44))
            g.add("Carafes", (x, y, 0.88))
        g.add("Screen", (sign * 2.13, 7.87, 0.066))
        g.add("PotGreen", (sign * 1.78, 6.787, 0.064))
        g.add("PotFern", (sign * 3.3, -0.66, 0))
    g.lamp((0, 6.89, 2.3), "ffcc72", 19, 7, 0.56)
    g.lamp((0, 1.31, 2.7), "44ffdb", 13, 6.31, 0.38, (1, 1.31, 2.7), length=6.88)


def build(lib):
    vending(lib)
    arcade(lib)
    shutters(lib)
