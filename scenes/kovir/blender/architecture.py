"""Valdrest Nordic harbor architecture: stave longhouse, cottages, watchtower, forge, stalls, bridge, pier, boats."""

from math import cos, pi, sin, tau

from mathutils import Vector

from geometry import Mesh


def _gable_house(
    m,
    width,
    length,
    wall_h,
    roof_h,
    wall_mat="WeatheredLog",
    roof_mat="SlateRoof",
    chimney=True,
    porch=True,
):
    # Rugged stone foundation plinth
    m.box("StoneWall", (0, 0, 0.55), (width + 0.45, length + 0.45, 1.3))
    # Main timber hall body
    m.box(wall_mat, (0, 0, 1.2 + wall_h * 0.5), (width, length, wall_h))
    # Corner timber posts & horizontal tie beams
    for sx in (-1, 1):
        for sy in (-1, 1):
            m.box("DarkTimber", (sx * width * 0.5, sy * length * 0.5, 1.2 + wall_h * 0.5), (0.34, 0.34, wall_h + 0.1))
        m.box("DarkTimber", (sx * width * 0.51, 0, 1.2 + wall_h - 0.18), (0.22, length + 0.3, 0.28))
    # Steep Nordic slate gable roof with generous overhanging eaves
    m.prism_roof(roof_mat, (0, 0, 1.15 + wall_h), width + 1.5, length + 1.4, roof_h)
    # Dark ridge beam & crossed dragon-style Nordic gable finials at both ends
    ridge_z = 1.15 + wall_h + roof_h
    m.box("DarkTimber", (0, 0, ridge_z + 0.08), (0.28, length + 1.8, 0.28))
    for sy in (-1, 1):
        ey = sy * (length * 0.5 + 0.85)
        for sx in (-1, 1):
            m.rod(
                "DarkTimber",
                (sx * 0.75, ey, ridge_z - 0.95),
                (-sx * 0.55, ey, ridge_z + 0.78),
                0.08,
                6,
                0.05,
            )
    # Warm glowing leaded tavern/house windows along side walls
    n_win = max(2, int(length // 3.4))
    for i in range(n_win):
        wy = -length * 0.34 + length * 0.68 * (i / max(1, n_win - 1))
        for sx in (-1, 1):
            wx = sx * (width * 0.5 + 0.03)
            m.box("DarkTimber", (wx, wy, 2.45), (0.14, 1.15, 1.32))
            m.box("WindowWarm", (wx + sx * 0.03, wy, 2.45), (0.06, 0.88, 1.04))
            m.box("DarkTimber", (wx + sx * 0.05, wy, 2.45), (0.05, 0.92, 0.08))
            m.box("DarkTimber", (wx + sx * 0.05, wy, 2.45), (0.05, 0.08, 1.08))
    # Heavy oak front door & optional covered entry porch on -Y face
    fy = -length * 0.5
    m.box("DarkTimber", (0, fy - 0.06, 2.25), (1.55, 0.18, 2.35))
    m.box("ForgedIron", (0.48, fy - 0.16, 2.20), (0.12, 0.08, 0.26))
    if porch:
        m.box("StoneWall", (0, fy - 1.15, 0.55), (3.4, 2.3, 1.1))
        for sx in (-1, 1):
            m.box("DarkTimber", (sx * 1.45, fy - 2.05, 2.25), (0.24, 0.24, 2.55))
        m.prism_roof(roof_mat, (0, fy - 1.15, 3.45), 3.9, 2.5, 1.45)
    if chimney:
        m.box("StoneWall", (width * 0.24, length * 0.18, ridge_z - 0.4), (1.15, 1.15, 3.4))
        m.box("StoneWall", (width * 0.24, length * 0.18, ridge_z + 1.32), (1.38, 1.38, 0.26))


def build_buildings(lib):
    # 1. Jarl's Stave Longhouse / Valdrest Mead Hall
    lh = Mesh("NordicLonghouse", horizon=True)
    _gable_house(lh, width=9.2, length=16.5, wall_h=3.6, roof_h=4.6, roof_mat="SlateRoof")
    # Flanking side aisle roofs (authentic stave hall silhouette)
    for sx in (-1, 1):
        lh.box("WeatheredLog", (sx * 5.6, 0, 2.2), (2.2, 12.0, 2.4))
        lh.box("SlateRoof", (sx * 5.8, 0, 3.65), (2.9, 12.6, 0.26), rotation=(0, -sx * 0.42, 0))
    lib.model("town", lh)

    # 2. Nordic Timber & Stone Cottage (2 roof variants: slate & thatch)
    c1 = Mesh("NordicCottageSlate", horizon=True)
    _gable_house(c1, width=6.4, length=9.0, wall_h=2.9, roof_h=3.4, roof_mat="SlateRoof", porch=False)
    lib.model("town", c1)

    c2 = Mesh("NordicCottageThatch", horizon=True)
    _gable_house(c2, width=5.8, length=8.2, wall_h=2.7, roof_h=3.2, roof_mat="ThatchRoof", porch=False)
    lib.model("town", c2)

    # 3. Harbor Stone Watchtower & Fire Beacon
    tw = Mesh("HarborWatchtower", horizon=True)
    tw.profile(
        "StoneWall",
        (0, 0, -1.5),
        (0, 0, 1),
        [(0.0, 3.55), (2.0, 3.25), (9.5, 2.85), (10.2, 3.15), (11.2, 3.15)],
        n=20,
        smooth=False,
    )
    # Crenellations around top parapet
    for i in range(10):
        a = tau * i / 10
        tw.box("StoneWall", (cos(a) * 2.95, sin(a) * 2.95, 10.2), (0.85, 0.48, 0.95), rotation=a + pi * 0.5)
    # Iron signal beacon cauldron + glowing coals & flame core
    tw.profile("ForgedIron", (0, 0, 9.75), (0, 0, 1), [(0.0, 0.55), (0.45, 0.95), (1.05, 1.25)], n=12, smooth=False)
    tw.ball("BeaconFire", (0, 0, 10.95), (0.85, 0.85, 0.65), 14, 9)
    # Narrow slit windows
    for i in range(4):
        a = tau * i / 4 + 0.4
        tw.box("WindowWarm", (cos(a) * 2.95, sin(a) * 2.95, 5.8), (0.28, 0.28, 1.15), rotation=a)
    lib.model("town", tw)

    # 4. Blacksmith Forge (open awning + glowing hearth + anvil + weapon rack)
    fg = Mesh("BlacksmithForge", horizon=True)
    fg.box("StoneWall", (0, 0, 0.25), (7.6, 5.8, 0.55))
    # Stone furnace & chimney at back (+Y)
    fg.box("StoneWall", (-1.4, 1.6, 1.85), (2.8, 2.1, 2.8))
    fg.box("StoneWall", (-1.4, 1.9, 4.4), (1.45, 1.45, 2.8))
    fg.box("ForgeCoal", (-1.4, 0.72, 1.38), (1.35, 0.85, 0.35))
    fg.ball("TorchFlame", (-1.4, 0.78, 1.72), (0.45, 0.32, 0.38), 10, 8)
    # Timber pillars + pitched roof over smithy
    for sx in (-3.3, 0.0, 3.3):
        for sy in (-2.4, 2.4):
            fg.box("DarkTimber", (sx, sy, 1.95), (0.28, 0.28, 3.4))
    fg.prism_roof("SlateRoof", (0, 0, 3.55), 8.2, 6.4, 2.25)
    # Iron anvil on tree stump
    fg.rod("WeatheredLog", (0.85, -0.45, 0.45), (0.85, -0.45, 1.12), 0.34, 10)
    fg.box("ForgedIron", (0.85, -0.45, 1.28), (0.72, 0.28, 0.30))
    fg.rod("ForgedIron", (1.20, -0.45, 1.34), (1.58, -0.45, 1.36), 0.13, 8, 0.03)
    # Quench water barrel & forged steel blades
    fg.profile("WeatheredLog", (2.2, 0.6, 0.45), (0, 0, 1), [(0.0, 0.36), (0.45, 0.42), (0.92, 0.37)], n=12)
    for k in range(3):
        fg.box("SteelBlade", (2.4 + k * 0.24, -1.35, 1.38), (0.05, 0.03, 1.15), rotation=(0.15, 0, 0))
    lib.model("town", fg)


def build_market_and_harbor(lib):
    # 3 Market Stall color variants (with apples, barrels, pottery, cloth canopy)
    for cname, cloth_mat in [
        ("MarketStallCrimson", "AwningCrimson"),
        ("MarketStallOchre", "AwningOchre"),
        ("MarketStallIndigo", "AwningIndigo"),
    ]:
        st = Mesh(cname)
        # Counter & timber posts
        st.box("WeatheredLog", (0, 0.15, 0.48), (3.1, 1.15, 0.96))
        st.box("DarkTimber", (0, 0.15, 0.98), (3.25, 1.28, 0.09))
        for sx in (-1.45, 1.45):
            st.box("DarkTimber", (sx, -0.35, 1.32), (0.14, 0.14, 2.64))
            st.box("DarkTimber", (sx, 0.65, 1.12), (0.14, 0.14, 2.24))
        # Slanted woven cloth awning + scalloped front valance
        st.box(cloth_mat, (0, 0.15, 2.48), (3.45, 1.85, 0.07), rotation=(0.24, 0, 0))
        st.box(cloth_mat, (0, -0.74, 2.42), (3.45, 0.06, 0.28))
        # Goods on counter: apple crates & clay pots
        st.box("WeatheredLog", (-0.85, 0.15, 1.16), (0.82, 0.56, 0.28))
        for ax in (-1.08, -0.85, -0.62):
            for ay in (0.02, 0.26):
                st.ball("AppleRed", (ax, ay, 1.32), 0.085, 10, 7)
        st.profile("ClayPot", (0.55, 0.18, 1.02), (0, 0, 1), [(0, 0.12), (0.22, 0.22), (0.44, 0.16), (0.54, 0.11)], n=12)
        st.profile("ClayPot", (1.05, 0.08, 1.02), (0, 0, 1), [(0, 0.10), (0.18, 0.17), (0.36, 0.11)], n=10)
        # Side barrel
        st.profile("WeatheredLog", (-2.05, 0.25, 0.0), (0, 0, 1), [(0, 0.30), (0.42, 0.36), (0.84, 0.30)], n=12)
        st.profile("ForgedIron", (-2.05, 0.25, 0.18), (0, 0, 1), [(0, 0.34), (0.06, 0.34)], n=12, cap=False)
        st.profile("ForgedIron", (-2.05, 0.25, 0.62), (0, 0, 1), [(0, 0.34), (0.06, 0.34)], n=12, cap=False)
        lib.model("market", st)

    # Cobblestone harbor quay deck & rugged stone seawall segment (12m wide)
    quay = Mesh("StoneQuaySegment", horizon=True)
    quay.box("CobbleWet", (0, 0, -0.15), (12.0, 10.0, 0.30))
    quay.box("StoneWall", (0, -4.9, -1.65), (12.0, 1.25, 3.3))
    # Stone coping bollards along waterfront
    for bx in (-4.5, 0.0, 4.5):
        quay.rod("DarkTimber", (bx, -4.55, 0.0), (bx, -4.55, 0.72), 0.20, 10)
    lib.model("harbor", quay)

    # Timber fishing pier jutting out over fjord water (16m long x 5.2m wide)
    pier = Mesh("TimberPier", horizon=True)
    # Cross planks with subtle plank gaps
    for i in range(34):
        py = -i * 0.47
        pier.box("PierPlank", (0, py, -0.06), (5.2, 0.42, 0.12))
    # Longitudinal stringers + pilings driven down into seabed
    for sx in (-2.2, 0.0, 2.2):
        pier.box("DarkTimber", (sx, -7.8, -0.24), (0.28, 16.0, 0.24))
    for i in range(6):
        py = -i * 3.1
        for sx in (-2.3, 2.3):
            pier.rod("DarkTimber", (sx, py, -4.8), (sx, py, 0.85), 0.20, 10)
            pier.rod("RopeHemp", (sx, py, 0.35), (sx, py, 0.56), 0.23, 10)
    lib.model("harbor", pier)

    # Sculpted Nordic Viking clinker fishing longboat
    boat = Mesh("VikingLongboat")
    hull_len = 8.4
    segs = 14
    # Build sleek curved clinker hull via cross-section profiles
    ribs = []
    for i in range(segs + 1):
        u = i / segs
        y = (u - 0.5) * hull_len
        beam = 1.38 * sin(pi * u) ** 0.72
        keel_z = -0.58 + 0.42 * ((2 * u - 1) ** 4)
        gunwale_z = 0.46 + 0.62 * ((2 * u - 1) ** 4)
        ring = [
            Vector((0.0, y, keel_z)),
            Vector((beam * 0.68, y, keel_z * 0.35 + gunwale_z * 0.25)),
            Vector((beam, y, gunwale_z)),
            Vector((-beam, y, gunwale_z)),
            Vector((-beam * 0.68, y, keel_z * 0.35 + gunwale_z * 0.25)),
        ]
        ribs.append(ring)
    # Stitch hull planks smoothly
    for i in range(segs):
        r0, r1 = ribs[i], ribs[i + 1]
        for a, b in ((0, 1), (1, 2), (3, 4), (4, 0)):
            boat.quad("WeatheredLog", r0[a], r0[b], r1[b], r1[a], smooth=True)
            # Inner hull shell
            boat.quad("DarkTimber", r1[a], r1[b], r0[b], r0[a], smooth=True)
    # High curved dragon prow & sternpost + benches + furled mast/sail
    boat.tube("DarkTimber", [(0, -4.2, 0.55), (0, -4.65, 1.35), (0, -4.45, 1.95)], [0.11, 0.08, 0.05], 8, caps=True)
    boat.tube("DarkTimber", [(0, 4.2, 0.55), (0, 4.55, 1.25), (0, 4.35, 1.72)], [0.11, 0.08, 0.05], 8, caps=True)
    for by in (-2.0, -0.6, 0.8, 2.0):
        boat.box("PierPlank", (0, by, 0.16), (2.15, 0.36, 0.08))
    boat.rod("DarkTimber", (0, -0.3, -0.35), (0, -0.3, 5.4), 0.11, 10, 0.06)
    boat.rod("DarkTimber", (-1.9, -0.1, 4.35), (1.9, -0.1, 4.35), 0.06, 8)
    boat.rod("SailLinen", (-1.75, -0.12, 4.18), (1.75, -0.12, 4.18), 0.19, 10)
    lib.model("harbor", boat)

    # Arched timber-and-stone bridge spanning Kovir stream gorge (10.5m long x 5.4m wide)
    br = Mesh("TimberBridge", horizon=True)
    # Stone abutments at both ends
    for sy in (-5.0, 5.0):
        br.box("StoneWall", (0, sy, -1.65), (6.0, 2.2, 3.2))
    # Deck planks flush at z = 0.0 (placed at TOWN_Z = 1.60)
    for i in range(24):
        py = -4.8 + i * 0.42
        br.box("PierPlank", (0, py, -0.07), (5.4, 0.38, 0.14))
    # Timber arch beams underneath & side guardrails
    for sx in (-2.45, 2.45):
        arch = [Vector((sx, -4.8 + 9.6 * i / 10, -1.6 + 1.45 * sin(pi * i / 10))) for i in range(11)]
        br.tube("DarkTimber", arch, 0.24, 6, caps=True)
        br.box("DarkTimber", (sx, 0, 0.92), (0.18, 10.4, 0.16))
        br.box("DarkTimber", (sx, 0, 0.48), (0.12, 10.4, 0.10))
        for py in (-4.8, -2.4, 0.0, 2.4, 4.8):
            br.box("DarkTimber", (sx, py, 0.50), (0.24, 0.24, 1.15))
    lib.model("harbor", br)

    # Blazing iron fire brazier & roadside wooden lantern post
    braz = Mesh("TorchBrazier")
    for i in range(3):
        a = tau * i / 3
        braz.rod("ForgedIron", (cos(a) * 0.42, sin(a) * 0.42, 0.0), (cos(a) * 0.22, sin(a) * 0.22, 1.28), 0.04, 6)
    braz.profile("ForgedIron", (0, 0, 1.05), (0, 0, 1), [(0.0, 0.18), (0.25, 0.36), (0.52, 0.44)], n=10, smooth=False)
    braz.ball("ForgeCoal", (0, 0, 1.44), (0.32, 0.32, 0.14), 10, 6)
    braz.ball("TorchFlame", (0, 0, 1.68), (0.22, 0.22, 0.30), 10, 8)
    lib.model("props", braz)

    post = Mesh("LanternPost")
    post.box("DarkTimber", (0, 0, 1.65), (0.18, 0.18, 3.3))
    post.box("DarkTimber", (0, -0.42, 3.12), (0.14, 0.95, 0.14))
    post.rod("DarkTimber", (0, -0.05, 2.65), (0, -0.58, 3.10), 0.055, 6)
    post.rod("ForgedIron", (0, -0.82, 3.06), (0, -0.82, 2.78), 0.018, 6)
    post.box("ForgedIron", (0, -0.82, 2.74), (0.26, 0.26, 0.08))
    post.box("LanternAmber", (0, -0.82, 2.52), (0.20, 0.20, 0.34))
    post.box("ForgedIron", (0, -0.82, 2.32), (0.26, 0.26, 0.07))
    lib.model("props", post)

    # Harbor crate/barrel/fish-drying rack clusters
    crates = Mesh("CrateBarrelCluster")
    crates.box("WeatheredLog", (-0.55, 0.15, 0.38), (0.76, 0.76, 0.76), rotation=0.18)
    crates.box("WeatheredLog", (0.22, 0.35, 0.32), (0.64, 0.64, 0.64), rotation=-0.28)
    crates.box("WeatheredLog", (-0.25, 0.25, 1.02), (0.56, 0.56, 0.56), rotation=0.45)
    crates.profile("WeatheredLog", (0.72, -0.25, 0.0), (0, 0, 1), [(0, 0.28), (0.40, 0.34), (0.80, 0.28)], n=12)
    crates.profile("ForgedIron", (0.72, -0.25, 0.20), (0, 0, 1), [(0, 0.32), (0.05, 0.32)], n=12, cap=False)
    crates.profile("ForgedIron", (0.72, -0.25, 0.60), (0, 0, 1), [(0, 0.32), (0.05, 0.32)], n=12, cap=False)
    lib.model("props", crates)

    rack = Mesh("TimberFence")
    for sx in (-2.0, 0.0, 2.0):
        rack.rod("WeatheredLog", (sx, 0, 0), (sx, 0, 1.15), 0.08, 7)
    rack.rod("WeatheredLog", (-2.2, 0, 0.92), (2.2, 0, 0.92), 0.055, 7)
    rack.rod("WeatheredLog", (-2.2, 0, 0.48), (2.2, 0, 0.48), 0.055, 7)
    lib.model("props", rack)


def build(lib):
    build_buildings(lib)
    build_market_and_harbor(lib)
