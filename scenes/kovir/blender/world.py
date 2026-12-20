"""Assemble the Kovir fjord, pine forest valley, Valdrest harbor town, lights, horse trail & crowd routes."""

from math import atan2, cos, degrees, sin, sqrt
from random import Random

from nature import TOWN_Z, road_x, terrain_height


def _build_prefabs(lib):
    # Reusable lit torch brazier prefab (mesh + warm shadow-casting firelight)
    lit_brazier = lib.group("LitBrazier")
    lit_brazier.add("TorchBrazier")
    lit_brazier.lamp((0, 0, 1.92), "ff892c", power=14.0, reach=16.5, radius=0.22, shadows=True)

    # Reusable lit road lantern post prefab
    lit_post = lib.group("LitLanternPost")
    lit_post.add("LanternPost")
    lit_post.lamp((0, -0.82, 2.52), "ffbd62", power=9.5, reach=14.0, radius=0.18, shadows=True)

    # Lit market stall prefabs with warm hanging oil-lamp glow
    for cname in ("MarketStallCrimson", "MarketStallOchre", "MarketStallIndigo"):
        g = lib.group("Lit" + cname)
        g.add(cname)
        g.lamp((0, -0.42, 2.18), "ffc26e", power=7.5, reach=10.5, radius=0.16, shadows=False)

    # Lit Blacksmith Forge prefab (blazing hearth shadow light + warm fill)
    forge = lib.group("LitBlacksmithForge")
    forge.add("BlacksmithForge")
    forge.lamp((-1.35, 0.55, 1.85), "ff5e18", power=24.0, reach=20.0, radius=0.28, shadows=True)
    forge.lamp((0.85, -0.8, 2.65), "ffad58", power=7.0, reach=11.0, radius=0.20, shadows=False)

    # Lit Harbor Watchtower & Beacon prefab
    tower = lib.group("LitWatchtower")
    tower.add("HarborWatchtower")
    tower.lamp((0, 0, 11.45), "ff8026", power=75.0, reach=52.0, radius=0.55, shadows=True)

    # Lit Jarl's Longhouse prefab (warm doorway lantern + ambient window spillover)
    hall = lib.group("LitLonghouse")
    hall.add("NordicLonghouse")
    hall.lamp((0, -9.85, 3.05), "ffb85c", power=12.0, reach=15.0, radius=0.22, shadows=True)
    hall.lamp((-5.6, -2.5, 2.8), "ffaf52", power=7.0, reach=11.0, radius=0.20, shadows=False)
    hall.lamp((5.6, -2.5, 2.8), "ffaf52", power=7.0, reach=11.0, radius=0.20, shadows=False)


def build(lib):
    _build_prefabs(lib)
    w = lib.root

    # 1. Terrain chunks & Fjord Water
    for gx in range(4):
        for gy in range(4):
            w.add(f"KovirTerrain_{gx}_{gy}")
    for gx in range(6):
        for gy in range(6):
            cx = -360.0 + (gx + 0.5) * 120.0
            cy = -360.0 + (gy + 0.5) * 120.0
            if abs(cx) < 155.0 and abs(cy) < 155.0:
                continue
            w.add(f"KovirPeak_{gx}_{gy}")
    w.add("FjordWaterPlane")

    # 2. Harbor Stone Quay Promenade (y = -5.5 covers [-10.5, -0.5] along waterfront)
    for qx in (-18.0, -6.0, 6.0, 18.0):
        w.add("StoneQuaySegment", (qx, -5.5, TOWN_Z))
        # Second cobblestone strip backing market square (y = 4.5, 13.5)
        w.add("StoneQuaySegment", (qx, 4.5, TOWN_Z), angle=180.0)
        w.add("StoneQuaySegment", (qx, 13.5, TOWN_Z), angle=180.0)

    # 3. Timber Fishing Pier jutting into fjord & 3 moored Viking Longboats
    w.add("TimberPier", (-4.0, -10.5, TOWN_Z - 0.12))
    w.add("TimberPier", (12.5, -10.5, TOWN_Z - 0.12), angle=6.0)
    w.add("VikingLongboat", (-9.4, -17.5, 0.22), angle=14.0)
    w.add("VikingLongboat", (1.6, -21.5, 0.22), angle=-18.0)
    w.add("VikingLongboat", (18.2, -18.5, 0.22), angle=22.0)
    # Cargo crates on pier & quay
    for px, py, ang in [
        (-5.6, -13.0, 12),
        (-2.6, -18.5, -24),
        (11.4, -14.8, 35),
        (-13.5, -8.2, 8),
        (7.5, -8.4, -15),
    ]:
        w.add("CrateBarrelCluster", (px, py, TOWN_Z - 0.08), angle=ang)

    # 4. Arched Timber Bridge over coastal stream gorge (y = 24.5, x = road_x(24.5))
    bx = road_x(24.5)
    w.add("TimberBridge", (bx, 24.5, TOWN_Z))

    # 5. Valdrest Nordic Architecture around Market Plaza
    # Jarl's Longhouse anchoring the northeast rise of town
    w.add("LitLonghouse", (17.5, 11.5, TOWN_Z), angle=-62.0)
    # Blacksmith Forge on the west side of the plaza (hero firelight focal point!)
    w.add("LitBlacksmithForge", (-17.5, 8.5, TOWN_Z), angle=78.0)
    # Cottages framing west, north-west, and east town lanes
    w.add("NordicCottageSlate", (-19.5, -2.0, TOWN_Z), angle=88.0)
    w.add("NordicCottageThatch", (-14.5, 18.0, TOWN_Z), angle=22.0)
    w.add("NordicCottageSlate", (14.5, 22.0, TOWN_Z), angle=-28.0)
    w.add("NordicCottageThatch", (23.0, -1.5, TOWN_Z), angle=-92.0)
    w.add("NordicCottageSlate", (-27.0, 14.5, terrain_height(-27.0, 14.5) - 0.2), angle=56.0)
    w.add("NordicCottageThatch", (27.0, 18.0, terrain_height(27.0, 18.0) - 0.2), angle=-48.0)
    # Harbor Watchtower & blazing beacon overlooking the fjord on eastern headland
    w.add("LitWatchtower", (32.0, -8.5, terrain_height(32.0, -8.5) - 0.35), angle=-20.0)

    # 6. Bustling Valdrest Market Stalls (2 facing aisles framing the main street!)
    stalls = [
        ("LitMarketStallCrimson", (-9.8, 1.8, TOWN_Z), 90.0),
        ("LitMarketStallOchre", (-9.8, 6.4, TOWN_Z), 90.0),
        ("LitMarketStallIndigo", (-9.8, 11.0, TOWN_Z), 90.0),
        ("LitMarketStallOchre", (9.2, 1.8, TOWN_Z), -90.0),
        ("LitMarketStallCrimson", (9.2, 6.4, TOWN_Z), -90.0),
        ("LitMarketStallIndigo", (9.2, 11.0, TOWN_Z), -90.0),
        ("LitMarketStallIndigo", (-11.0, -5.2, TOWN_Z), 176.0),
        ("LitMarketStallCrimson", (5.8, -5.2, TOWN_Z), 182.0),
        ("LitMarketStallOchre", (-6.2, 15.8, TOWN_Z), 8.0),
        ("LitMarketStallCrimson", (6.8, 15.8, TOWN_Z), -10.0),
    ]
    for sname, spos, sang in stalls:
        w.add(sname, spos, angle=sang)

    # 7. Torch Braziers & Road Lantern Posts lighting market, pier, bridge & pine forest trail
    braziers = [
        (-5.2, -7.8, TOWN_Z),
        (5.2, -7.8, TOWN_Z),
        (-5.2, 4.2, TOWN_Z),
        (5.2, 4.2, TOWN_Z),
        (-4.8, 14.5, TOWN_Z),
        (4.8, 14.5, TOWN_Z),
        (bx - 3.0, 19.2, TOWN_Z),
        (bx + 3.0, 19.2, TOWN_Z),
        (bx - 3.0, 29.8, TOWN_Z),
        (bx + 3.0, 29.8, TOWN_Z),
        (-4.0, -24.5, TOWN_Z - 0.12),
        (13.2, -24.5, TOWN_Z - 0.12),
    ]
    for pos in braziers:
        w.add("LitBrazier", pos)

    # Roadside lantern posts guiding Kelpie through the misty conifer woods
    for i, ly in enumerate(range(38, 106, 13)):
        side = -1 if i % 2 == 0 else 1
        lx = road_x(ly) + side * 4.4
        lz = terrain_height(lx, ly)
        w.add("LitLanternPost", (lx, ly, lz - 0.05), angle=(90.0 if side < 0 else -90.0))

    # Timber fencing along the town edge & road entrance
    for fx in (-12.5, -8.5, 8.5, 12.5):
        w.add("TimberFence", (fx, 18.8, TOWN_Z))

    # 8. Dense Kovir Ancient Pine & Spruce Forest + Underbrush + Glacial Boulders
    rng = Random(202506)
    tree_models = ("KovirSpruceTall", "KovirSpruceMid", "NordicPine")
    trees_placed = 0
    # Dense near/mid forest covering [-145, 145] x [-35, 155]
    for _ in range(950):
        tx = rng.uniform(-145.0, 145.0)
        ty = rng.uniform(-32.0, 152.0)
        tz = terrain_height(tx, ty)
        # Keep out of fjord water, alpine high-snow summits, town plaza, watchtower & road corridor
        if tz < 1.15 or tz > 34.0:
            continue
        if -26.0 < tx < 28.0 and -14.0 < ty < 22.0:
            continue
        if (tx - 32.0) ** 2 + (ty + 8.5) ** 2 < 11.0**2:
            continue
        if 14.0 <= ty <= 116.0 and abs(tx - road_x(ty)) < 6.4:
            continue
        # Avoid stream waterbed
        stream_y = 24.5 - 0.16 * max(0.0, -tx) + 2.0 * sin(tx * 0.09)
        if abs(ty - stream_y) < 4.5 and tx < 22.0:
            continue
        # Favor tall spruces in forest valley, gnarled pines near cliffs/shore
        if tz < 4.5 and rng.random() < 0.35:
            model = "NordicPine"
        else:
            model = tree_models[rng.choices((0, 1, 2), weights=(0.52, 0.32, 0.16))[0]]
        sc = rng.uniform(0.78, 1.28)
        w.add(model, (tx, ty, tz - 0.25), angle=rng.uniform(0, 360), scale=sc)
        trees_placed += 1
        if trees_placed >= 440:
            break

    # Hero framing spruce & pine trees right along the forest road shoulders (for dramatic god-rays!)
    for ry in range(32, 108, 7):
        rx = road_x(ry)
        for side in (-1, 1):
            tx = rx + side * rng.uniform(6.2, 10.5)
            ty = ry + rng.uniform(-2.0, 2.0)
            tz = terrain_height(tx, ty)
            if tz >= 1.1:
                mname = "KovirSpruceTall" if rng.random() < 0.65 else "KovirSpruceMid"
                w.add(mname, (tx, ty, tz - 0.25), angle=rng.uniform(0, 360), scale=rng.uniform(0.92, 1.25))

    # Forest floor ferns, mossy boulders & fallen logs along road, stream banks & harbor cliffs
    for _ in range(260):
        fx = rng.uniform(-75.0, 75.0)
        fy = rng.uniform(16.0, 118.0)
        fz = terrain_height(fx, fy)
        if fz < 0.9 or fz > 22.0:
            continue
        if abs(fx - road_x(fy)) < 3.6:
            continue
        w.add("AlpineFern", (fx, fy, fz - 0.04), angle=rng.uniform(0, 360), scale=rng.uniform(0.75, 1.45))

    for _ in range(95):
        rx = rng.uniform(-95.0, 95.0)
        ry = rng.uniform(-26.0, 128.0)
        rz = terrain_height(rx, ry)
        if rz < -0.6 or rz > 38.0:
            continue
        if -22.0 < rx < 22.0 and -10.0 < ry < 19.0:
            continue
        if 14.0 <= ry <= 114.0 and abs(rx - road_x(ry)) < 5.2:
            continue
        bname = rng.choices(("MossyBoulderA", "MossyBoulderB", "CliffOutcrop"), weights=(0.55, 0.30, 0.15))[0]
        w.add(bname, (rx, ry, rz - 0.35), angle=rng.uniform(0, 360), scale=rng.uniform(0.7, 1.4))

    for ly in (42.0, 58.0, 76.0, 91.0):
        side = 1 if int(ly) % 4 == 0 else -1
        lx = road_x(ly) + side * 6.8
        lz = terrain_height(lx, ly)
        w.add("FallenLog", (lx, ly, lz - 0.05), angle=rng.uniform(0, 180), scale=rng.uniform(0.9, 1.3))

    # 9. Hero KelpieRider Horse Trail: rides down Kovir forest trail, crosses TimberBridge into Valdrest market!
    ride_waypoints = []
    for wy in [96.0, 82.0, 68.0, 56.0, 44.0, 34.0, 24.5, 14.0, 4.0, -3.5]:
        wx = road_x(wy) if wy >= 20.0 else (0.0 if wy >= 4.0 else -1.0)
        ride_waypoints.append([round(wx, 3), round(wy, 3), TOWN_Z])
    lib.rides.append({"points": ride_waypoints, "speed": 5.2})

    # 10. 64 Bustling Valdrest Villager / Merchant Patrol Routes (all cleanly on flat TOWN_Z = 1.60)
    def add_walk(ax, ay, bx, by, merchant=False):
        lib.walks.append(
            {
                "a": [round(ax, 3), round(ay, 3), TOWN_Z],
                "b": [round(bx, 3), round(by, 3), TOWN_Z],
                "merchant": bool(merchant),
            }
        )

    # Central market lanes, waterfront promenade, forge lane, longhouse approach & piers
    core_lanes = [
        # Main central north-south market corridor (flanking sides so Kelpie has clear center lane)
        (-4.6, -2.0, -4.6, 13.5, False),
        (4.6, 13.5, 4.6, -2.0, True),
        (-6.2, -1.5, -6.2, 12.8, True),
        (6.2, 12.8, 6.2, -1.5, False),
        (-3.2, 0.5, -3.2, 12.0, False),
        (3.2, 12.0, 3.2, 0.5, True),
        # Waterfront cobblestone quay promenade (East-West)
        (-16.5, -7.2, 16.5, -7.2, False),
        (16.0, -8.5, -16.0, -8.5, True),
        (-14.0, -3.2, 14.0, -3.2, True),
        (14.0, -2.0, -14.0, -2.0, False),
        # Cross-plaza east-west lanes between stalls & buildings
        (-12.5, 0.2, 12.5, 0.2, False),
        (12.5, 4.0, -12.5, 4.0, True),
        (-12.5, 8.6, 12.5, 8.6, False),
        (12.5, 13.4, -12.5, 13.4, True),
        # Forge & Longhouse approach
        (-13.8, 2.5, -13.8, 12.5, True),
        (-12.2, 11.5, -12.2, 1.5, False),
        (12.2, 2.0, 12.2, 12.5, False),
        (13.6, 12.5, 13.6, 2.0, True),
        # Timber fishing piers
        (-4.0, -11.2, -4.0, -23.5, False),
        (-2.9, -23.0, -2.9, -11.5, True),
        (12.2, -11.2, 13.4, -23.2, False),
        (13.8, -23.0, 12.6, -11.5, True),
    ]
    for lane in core_lanes:
        add_walk(*lane)

    # Additional 42 staggered market & forest-road walkers (total 64 villager routes)
    for k in range(42):
        lane = core_lanes[k % len(core_lanes)]
        ax, ay, bx, by, merch = lane
        jitter = ((k * 7) % 5 - 2) * 0.35
        dx, dy = bx - ax, by - ay
        if abs(dx) > abs(dy):
            add_walk(ax + 1.0, ay + jitter, bx - 1.0, by + jitter, (k % 2 == 0))
        else:
            add_walk(ax + jitter, ay + 1.0, bx + jitter, by - 1.0, (k % 2 == 1))
