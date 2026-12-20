"""Kovir fjord terrain, alpine snow peaks, fjord water, 3D wind conifers, ferns, and boulders."""

from math import cos, exp, pi, sin, sqrt, tau
from random import Random

from mathutils import Vector

from geometry import Mesh

Z = Vector((0, 0, 1))
TOWN_Z = 1.60


def polar(a):
    return Vector((cos(a), sin(a), 0.0))


def smoothstep(edge0, edge1, x):
    t = max(0.0, min(1.0, (x - edge0) / max(1e-6, edge1 - edge0)))
    return t * t * (3.0 - 2.0 * t)


def road_x(y):
    """Winding forest road centerline in Blender X for y >= 18."""
    return 5.5 * sin((y - 20.0) * 0.052)


def _ridged(x, y):
    a = 1.0 - abs(sin(x * 0.017 + cos(y * 0.015) * 1.1))
    b = 1.0 - abs(cos(x * 0.031 - y * 0.027 + 0.7))
    c = 0.5 + 0.5 * sin(x * 0.068 + y * 0.059)
    return a * a * 0.58 + b * b * 0.30 + c * 0.12


def terrain_height(x, y):
    """Deterministic Kovir fjord + Valdrest harbor plateau + pine valley + alpine peak height."""
    # 1. Base fjord sea slope: south of y = -10 drops into fjord water (z = 0).
    sea_mask = smoothstep(-22.0, -7.0, y)
    base = -6.5 * (1.0 - sea_mask) + TOWN_Z * sea_mask

    # 2. Broad coastal valley hills & towering Kovir mountain ring (north/east/west).
    # Keep southern fjord channel open to the sea around x in [-42, 30], y < -10.
    fjord_open = (1.0 - smoothstep(-20.0, 28.0, y)) * (1.0 - smoothstep(26.0, 72.0, abs(x + 6.0)))
    r_town = sqrt((x * 0.85) ** 2 + ((y - 6.0) * 0.9) ** 2)
    hill_env = smoothstep(24.0, 78.0, r_town) * (1.0 - fjord_open)
    peak_env = smoothstep(58.0, 165.0, r_town) * (1.0 - fjord_open * 0.88)

    ridge = _ridged(x, y)
    rolling = 0.5 + 0.5 * sin(x * 0.042 + 0.5) * cos(y * 0.039 - 0.3)
    h = base + hill_env * (12.0 + 18.0 * rolling) + peak_env * (26.0 + 68.0 * ridge)

    # 3. Eastern watchtower rocky promontory (x ~ 32, y ~ -10, z = 3.2m).
    d_headland = sqrt(((x - 33.0) / 14.0) ** 2 + ((y + 8.0) / 13.0) ** 2)
    headland = 1.0 - smoothstep(0.45, 1.25, d_headland)
    h = h * (1.0 - headland) + max(h, 3.2) * headland

    # 4. Flatten Valdrest harbor & market plaza cleanly at TOWN_Z = 1.60 m.
    in_x = 1.0 - smoothstep(22.0, 32.0, abs(x - 1.0))
    in_y = smoothstep(-13.0, -8.5, y) * (1.0 - smoothstep(18.0, 25.0, y))
    town_mask = in_x * in_y
    h = h * (1.0 - town_mask) + TOWN_Z * town_mask

    # 5. Carve winding flat forest road corridor from town (y=18) deep into pine valley (y=108).
    if 14.0 <= y <= 118.0:
        rx = road_x(y)
        road_w = 1.0 - smoothstep(4.2, 11.5, abs(x - rx))
        road_end = smoothstep(14.0, 20.0, y) * (1.0 - smoothstep(106.0, 118.0, y))
        rmask = road_w * road_end
        h = h * (1.0 - rmask) + TOWN_Z * rmask

    # 6. Carve coastal rocky stream gorge crossing under timber bridge at y ~ 24.5, draining west.
    stream_y = 24.5 - 0.16 * max(0.0, -x) + 2.0 * sin(x * 0.09)
    stream_band = exp(-((y - stream_y) / 4.2) ** 2) * (1.0 - smoothstep(14.0, 46.0, x))
    h -= stream_band * 2.85

    # 7. Guarantee harbor sea channel directly south of quay wall (y < -10.5) stays submerged.
    if y < -10.5 and -26.0 < x < 24.0:
        sub = smoothstep(-10.5, -14.5, y) * (1.0 - smoothstep(18.0, 26.0, abs(x + 1.0)))
        h = h * (1.0 - sub) + min(h, -4.2) * sub

    return float(h)


def build_terrain_and_water(lib):
    # Inner detailed terrain split into 4x4 tiled chunks covering [-160, 160]^2
    step = 80.0
    divs = 48  # 1.67 m crisp resolution near town, forest road, and fjord shore
    for gx in range(-2, 2):
        for gy in range(-2, 2):
            x0, x1 = gx * step, (gx + 1) * step
            y0, y1 = gy * step, (gy + 1) * step
            xs = [x0 + (x1 - x0) * i / divs for i in range(divs + 1)]
            ys = [y0 + (y1 - y0) * j / divs for j in range(divs + 1)]
            name = f"KovirTerrain_{gx+2}_{gy+2}"
            m = Mesh(name, horizon=True, indexed=True)
            m.grid_surface("KovirTerrain", xs, ys, terrain_height, smooth=True)
            lib.model("terrain", m)

    # Outer alpine mountain ring covering [-360, 360]^2 (excluding inner [-160, 160]^2)
    outer_step = 120.0
    o_divs = 32
    for gx in range(-3, 3):
        for gy in range(-3, 3):
            x0, x1 = gx * outer_step, (gx + 1) * outer_step
            y0, y1 = gy * outer_step, (gy + 1) * outer_step
            cx, cy = 0.5 * (x0 + x1), 0.5 * (y0 + y1)
            if abs(cx) < 155.0 and abs(cy) < 155.0:
                continue
            xs = [x0 + (x1 - x0) * i / o_divs for i in range(o_divs + 1)]
            ys = [y0 + (y1 - y0) * j / o_divs for j in range(o_divs + 1)]
            name = f"KovirPeak_{gx+3}_{gy+3}"
            m = Mesh(name, horizon=True, indexed=True)
            m.grid_surface("KovirTerrain", xs, ys, terrain_height, smooth=True)
            lib.model("peaks", m)

    # Animated northern fjord water sheet at z = 0.0 (covers bay, stream channel & horizon sea)
    w = Mesh("FjordWaterPlane", horizon=True, cast=False)
    w_xs = [-340.0 + 680.0 * i / 36 for i in range(37)]
    w_ys = [-340.0 + 440.0 * j / 28 for j in range(29)]
    w.grid_surface("FjordWater", w_xs, w_ys, lambda _x, _y: 0.0, smooth=True)
    lib.model("water", w)


def _needle_spray(m, mat, origin, direction, side, length, width, droop=0.14):
    """Sculpted 3D V-folded conifer needle boughlet (zero alpha cards)."""
    d = direction.normalized()
    s = side.normalized()
    up = d.cross(s).normalized()
    if up.z < 0:
        up = -up
    # 4-segment tapered V-profile needle plume
    steps = 4
    pts = []
    for i in range(steps):
        t = i / steps
        c = origin + d * (length * t) - Z * (droop * length * t * t)
        w = width * max(0.18, sin(pi * (0.12 + 0.88 * t))) * (1.0 - 0.35 * t)
        lift = up * (w * 0.32)
        pts.extend((c - s * w + lift, c, c + s * w + lift))
    pts.append(origin + d * length - Z * (droop * length))
    base = m.push(pts)
    for i in range(steps - 1):
        for j in (0, 1):
            a = base + i * 3 + j
            m.face(mat, (a, a + 3, a + 4, a + 1), True)
    last = base + (steps - 1) * 3
    m.face(mat, (last, last + 3, last + 1), True)
    m.face(mat, (last + 1, last + 3, last + 2), True)


def build_spruce(lib, name="KovirSpruce", seed=701, height=15.5, base_r=0.34, tiers=11):
    """Tall Kovir Norway spruce with whorled drooping branches & 3D needle plumes."""
    rng = Random(seed)
    m = Mesh(
        name,
        wind=True,
        horizon=True,
        voxel_surfaces=["SpruceNeedle", "SpruceTip"],
    )
    # Slightly curved fluted trunk
    lean_x = rng.uniform(-0.35, 0.35)
    lean_y = rng.uniform(-0.35, 0.35)

    def trunk_pt(t):
        return Vector((lean_x * t * t, lean_y * t * t, height * t))

    t_pts = [trunk_pt(i / 18) for i in range(19)]
    t_rads = [base_r * (1.0 - 0.88 * (i / 18) ** 0.85) + 0.08 * (1.0 - i / 18) ** 5 for i in range(19)]
    m.tube("SpruceBark", t_pts, t_rads, sides=10, caps=True)

    # Buttress roots anchoring trunk firmly into slope
    for k in range(5):
        ang = tau * k / 5 + rng.uniform(-0.2, 0.2)
        d = polar(ang)
        m.rod("SpruceBark", Vector((0, 0, 0.75)) + d * (base_r * 0.4), d * (base_r * 2.5) - Z * 0.45, base_r * 0.48, 7, base_r * 0.16)

    # Whorled drooping lush conifer boughs from 10% height up to crown tip
    for tier in range(tiers):
        u = tier / max(1, tiers - 1)
        h_frac = 0.10 + 0.86 * u
        origin = trunk_pt(h_frac)
        n_branches = 8 if u < 0.65 else (6 if u < 0.88 else 4)
        reach = (4.35 - 3.35 * (u ** 0.88)) * (height / 15.5)
        for b in range(n_branches):
            ang = tau * (b + tier * 0.37) / n_branches + rng.uniform(-0.22, 0.22)
            out = polar(ang)
            side = Z.cross(out)
            b_len = reach * rng.uniform(0.86, 1.16)
            droop_z = -0.32 * (1.0 - u) + 0.24 * u
            tip = origin + out * b_len + Z * (b_len * droop_z)
            mid = origin.lerp(tip, 0.52) - Z * (0.18 * b_len * (1.0 - 0.6 * u))
            m.tube("SpruceBark", [origin, mid, tip], [0.062 * (1.0 - 0.6 * u), 0.036 * (1.0 - 0.5 * u), 0.014], sides=5)

            # Fan fuller 3D needle sprays along both sides and tip of each bough
            n_sprays = max(4, int(7 - 3 * u))
            for s_idx in range(n_sprays):
                sf = 0.16 + 0.80 * (s_idx / max(1, n_sprays - 1))
                sp = origin.lerp(mid, sf * 2.0) if sf < 0.5 else mid.lerp(tip, (sf - 0.5) * 2.0)
                spr_len = (1.18 - 0.42 * u) * (1.18 - 0.40 * sf)
                spr_w = spr_len * 0.52
                for sign in (-1.0, 1.0):
                    sdir = (out * 0.58 + side * (0.82 * sign) + Z * rng.uniform(-0.20, 0.16)).normalized()
                    sside = Z.cross(sdir)
                    mat_n = "SpruceTip" if (u > 0.58 or sf > 0.70) else "SpruceNeedle"
                    _needle_spray(m, mat_n, sp, sdir, sside, spr_len, spr_w, droop=0.22)
            _needle_spray(m, "SpruceTip", tip, (out + Z * 0.16).normalized(), side, 0.85 * (1.0 - 0.35 * u), 0.34, droop=0.14)

    # Crown spire tuft
    top = trunk_pt(0.96)
    for k in range(5):
        out = polar(tau * k / 5)
        _needle_spray(m, "SpruceTip", top, (out * 0.45 + Z * 0.90).normalized(), Z.cross(out), 0.95, 0.30, droop=0.05)

    lib.model("forest", m)


def build_pine(lib, name="NordicPine", seed=919):
    """Gnarled coastal Scots pine with bare lower trunk and layered wind-swept canopy."""
    rng = Random(seed)
    m = Mesh(name, wind=True, horizon=True, voxel_surfaces=["PineNeedle", "SpruceTip"])
    height = 12.2
    t_pts = [
        Vector((0.75 * sin(t * 2.1), 0.42 * (t**2), height * t))
        for t in (i / 14 for i in range(15))
    ]
    t_rads = [0.30 * (1.0 - 0.76 * (i / 14)) + 0.06 * (1.0 - i / 14) ** 4 for i in range(15)]
    m.tube("PineBark", t_pts, t_rads, sides=9, caps=True)

    for b in range(11):
        u = b / 10.0
        origin = t_pts[8 + int(u * 6)]
        ang = tau * b * 0.61803 + rng.uniform(-0.2, 0.2)
        out = polar(ang)
        side = Z.cross(out)
        reach = rng.uniform(2.0, 3.3) * (1.05 - 0.35 * u)
        mid = origin + out * (reach * 0.55) + Z * (0.45 + 0.35 * u)
        tip = origin + out * reach + Z * (0.65 + 0.55 * u)
        m.tube("PineBark", [origin, mid, tip], [0.09, 0.05, 0.02], sides=6)
        for p_idx, p in enumerate((mid, mid.lerp(tip, 0.55), tip)):
            for k in range(5):
                ca = ang + (k - 2) * 0.58 + rng.uniform(-0.15, 0.15)
                cd = (polar(ca) + Z * rng.uniform(-0.08, 0.32)).normalized()
                mat_n = "SpruceTip" if p_idx == 2 else "PineNeedle"
                _needle_spray(m, mat_n, p, cd, Z.cross(cd), rng.uniform(0.72, 1.05), 0.38, droop=0.14)
    lib.model("forest", m)


def build_underbrush_and_rocks(lib):
    # Alpine forest fern clump (3D curved fronds, wind=True)
    fern = Mesh("AlpineFern", wind=True, cast=True, voxel_surfaces=["FernLeaf"])
    rng = Random(313)
    for i in range(11):
        ang = tau * i / 11 + rng.uniform(-0.18, 0.18)
        d = polar(ang)
        s = Z.cross(d)
        length = rng.uniform(0.75, 1.25)
        lift = rng.uniform(0.32, 0.62)
        _needle_spray(fern, "FernLeaf", Vector((0, 0, 0.04)), (d + Z * lift).normalized(), s, length, 0.26, droop=0.38)
    for i in range(6):
        ang = tau * (i + 0.5) / 6
        d = polar(ang)
        _needle_spray(fern, "HeatherBloom", Vector((0, 0, 0.05)), (d + Z * 0.72).normalized(), Z.cross(d), 0.55, 0.16, droop=0.22)
    lib.model("forest", fern)

    # 3 distinct sculptural glacial mossy boulders
    for idx, (name, radii, mat, seed) in enumerate([
        ("MossyBoulderA", (1.65, 1.25, 1.15), "MossyRock", 17),
        ("MossyBoulderB", (2.80, 2.05, 1.85), "BasaltCliff", 43),
        ("CliffOutcrop", (5.60, 3.80, 4.40), "BasaltCliff", 89),
    ]):
        b = Mesh(name, horizon=(idx == 2))
        b.displaced_rock(mat, (0, 0, radii[2] * 0.35), radii, seed=seed, u_segs=18, v_segs=12)
        lib.model("geology", b)

    # Mossy fallen conifer log
    log = Mesh("FallenLog")
    pts = [Vector((-2.6 + 5.2 * i / 8, 0.18 * sin(i * 0.8), 0.28 + 0.04 * cos(i))) for i in range(9)]
    rads = [0.34 - 0.10 * (i / 8) for i in range(9)]
    log.tube("SpruceBark", pts, rads, sides=10, caps=True)
    for k in range(3):
        p = pts[2 + k * 2]
        log.rod("SpruceBark", p, p + Vector((0.3, 0.45 * (1 if k % 2 else -1), 0.42)), 0.08, 6, 0.025)
    lib.model("geology", log)


def build(lib):
    build_terrain_and_water(lib)
    build_spruce(lib, "KovirSpruceTall", seed=701, height=16.5, base_r=0.36, tiers=11)
    build_spruce(lib, "KovirSpruceMid", seed=823, height=12.0, base_r=0.28, tiers=9)
    build_pine(lib, "NordicPine", seed=919)
    build_underbrush_and_rocks(lib)
