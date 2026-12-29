"""Shop identities, projector brackets and strings of ribbed lanterns."""

from geometry import Mesh

SHOPS = [
    # Prefix, lettering, Latin subhead, rail color, type color, spill.
    ("Shio", "汐见食堂", "SHIO   /   NOODLE BAR", "Scarlet", "Cream", "ff4322"),
    ("Transit", "环港线", "PORT  LOOP    07", "Ocean", "Ice", "1dc5ff"),
    ("Halo", "幻光电玩", "HALO   ARCADE", "Pink", "Ice", "ff30b3"),
    ("TeaHouse", "夜航茶室", "NIGHT    TEA", "Mint", "Cream", "22ffbb"),
    ("Clinic", "白鹭医务", "EGRET   MEDICAL", "Ice", "White", "12e8ff"),
    ("Hotel", "霓港旅店", "MERIDIAN   INN", "Rose", "Cream", "ff2877"),
    ("Splice", "义体工坊", "SPLICE   LAB", "Violet", "Pink", "8d3dff"),
    ("Docks", "东港市场", "DOCKSIDE   24H", "Flame", "Gold", "ff8811"),
]


def blade(lib, name, word, sub, rail, ink, hue):
    height = 1.51 * len(word) + 1.53
    m = Mesh(name + "Blade", cast=False)
    m.box("Iron", (0, 0, 0), (1.88, 0.56, height), 0.126, 3)
    m.box("Ink", (0, -0.308, 0), (1.71, 0.088, height - 0.21), 0.039, 2)
    for sign in [-1, 1]:
        m.box(rail, (sign * 0.836, -0.369, 0), (0.052, 0.075, height - 0.34), 0.019, 2)
        m.box(rail, (0, -0.369, (height / 2 - 0.17) * sign), (1.66, 0.07, 0.056), 0.017, 2)
        m.box("Steel", (0, 0.25, sign * (height / 2 - 0.46)), (2.05, 0.24, 0.2), 0.046, 2)
    center = (height - 1.53) * 0.5
    for i, ch in enumerate(word):
        m.text(ink, ch, (0, -0.397, center - 0.30 - 1.51 * i), 1.26, 1.25, depth=0.062, font="han")
    m.box(rail, (0, -0.373, -height / 2 + 0.817), (1.45, 0.069, 0.039))
    m.text(rail, name.upper(), (0, -0.395, -height / 2 + 0.488), 1.28, 0.32, depth=0.059, font="mono")
    lib.model("signs", m)
    g = lib.group(name + "Neon").add(name + "Blade")
    g.lamp((0, -0.68, 0), hue, 13.6, 8, 0.23, target=(0, -0.68, 1), length=height * 0.83)


def lintel(lib, name, word, sub, rail, ink, hue):
    m = Mesh(name + "Fascia", cast=False)
    m.box("Ink", (0, 0, 0), (10.77, 0.35, 1.35), 0.091, 2)
    m.box("Steel", (0, 0.22, 0), (10.65, 0.24, 1.16), 0.077, 2)
    for step in [-1, 1]:
        m.box(rail, (0, -0.188, 0.573 * step), (10.58, 0.056, 0.047), 0.014, 2)
        m.box(rail, (5.25 * step, -0.188, 0), (0.043, 0.062, 1.18))
    m.text(ink, word, (-2.36, -0.235, 0.018), 4.21, 0.877, depth=0.061, font="han")
    m.text(rail, sub, (2.23, -0.224, 0.065), 4.42, 0.517, depth=0.035, font="mono")
    m.box("Steel", (-0.243, -0.209, 0.0), (0.026, 0.052, 0.81))
    for i in range(10):
        m.box(rail, (0.29 + i * 0.115, -0.218, -0.342), (0.064, 0.042, 0.104))
    m.box(ink, (3.05, -0.217, -0.336), (2.98, 0.032, 0.036))
    lib.model("signs", m)
    g = lib.group(name + "Marquee").add(name + "Fascia", (0, -2.084, 4.38))
    g.lamp((0, -2.38, 4.41), hue, 10.5, 6, 0.26, target=(1, -2.38, 4.41), length=9.1, shadows=True)
    g.lamp((0, -1.39, 3.26), hue, 7.3, 5, 0.18, target=(1, -1.39, 3.26), length=8.8, shadows=True)


def lantern(lib):
    m = Mesh("RibbedLamp", cast=False)
    pitch = 0.061
    m.props["coverage"] = {"detail": "Red", "backing": "Tea", "pitch": pitch}
    z = (0, 0, 1)
    m.profile(
        "Tea",
        (0, 0, 0),
        z,
        [
            (-0.387, 0.17),
            (-0.35, 0.228),
            (-0.282, 0.271),
            (-0.20, 0.29),
            (0.20, 0.29),
            (0.28, 0.265),
            (0.35, 0.232),
            (0.39, 0.176),
        ],
        32,
    )
    for i in range(11):
        h = (i - 5) * pitch
        w = 0.291 - max(0, abs(h) - 0.20) * 0.33
        m.hoop("Red", (0, 0, h), z, w, 0.0095, 32, 5)
    for side in [-1, 1]:
        m.rod("Iron", (0, 0, side * 0.371), (0, 0, side * 0.436), 0.183, 24)
        m.hoop("Brass", (0, 0, side * 0.415), z, 0.181, 0.021, 26, 6)
    m.rod("Cable", (0, 0, 0.43), (0, 0, 1.16), 0.018, 10)
    m.rod("Scarlet", (0, 0, -0.57), (0, 0, -0.425), 0.032, 9)
    m.text("Ink", "汐", (0, -0.312, 0), 0.30, 0.33, font="han", depth=0.018)
    lib.model("signs", m)
    row = lib.group("FestivalRow")
    for i in range(7):
        x = (i - 3) * 1.49
        row.add("RibbedLamp", (x, -0.94, 2.88), 0, 0.74)
        if i % 2 == 0:
            row.lamp((x, -0.94, 2.5), "ff5822", 3.7, 3.15, 0.21)


def build(lib):
    for entry in SHOPS:
        blade(lib, *entry)
        lintel(lib, *entry)
    lantern(lib)
    m = Mesh("MastBracket")
    for h in [-2.15, 2.15]:
        m.beam("Steel", (0, 0, h), (2.85, 0, h), 0.24, 0.22, 0.036, 2)
        m.beam("Iron", (1.76, 0, h), (2.86, 0, h + 0.86), 0.19, 0.18, 0.043)
        m.box("Iron", (2.72, 0, h + 0.42), (0.35, 0.91, 1.45), 0.06, 2)
    lib.model("signs", m)
