"""Kovir & Valdrest PBR material palette and seamless procedural texture baker."""

from pathlib import Path

import bpy
import numpy as np


def color(hexcode):
    srgb = np.array(list(bytes.fromhex(hexcode)), dtype=np.float32) / 255.0
    return tuple(
        float(v) for v in np.where(srgb < 0.04045, srgb / 12.92, ((srgb + 0.055) / 1.055) ** 2.4)
    )


# (Name, hex sRGB, metallic, roughness, [optional: texture_set, tile_m])
PALETTE = [
    # Terrain & Geology
    ("KovirTerrain", "7d847e", 0.02, 0.88, "basalt", 4.0),
    ("BasaltCliff", "3c424b", 0.04, 0.84, "basalt", 3.6),
    ("MossyRock", "4a5846", 0.02, 0.86, "basalt", 2.4),
    ("CobbleWet", "5b6169", 0.05, 0.44, "cobble", 2.2),
    ("DirtRoad", "5a4939", 0.01, 0.90, "forest_floor", 3.2),
    ("AlpineSnow", "d9e2ec", 0.01, 0.42, "snow", 3.5),
    # Conifer Forest & Foliage
    ("SpruceBark", "4b3627", 0.0, 0.94, "bark", 1.1),
    ("PineBark", "6b432b", 0.0, 0.92, "bark", 1.1),
    ("SpruceNeedle", "1e442b", 0.0, 0.56),
    ("SpruceTip", "2e5e39", 0.0, 0.50),
    ("PineNeedle", "275232", 0.0, 0.54),
    ("FernLeaf", "346633", 0.0, 0.48),
    ("HeatherBloom", "6f4868", 0.0, 0.62),
    # Valdrest Architecture & Props
    ("WeatheredLog", "694c36", 0.02, 0.84, "timber", 2.2),
    ("DarkTimber", "3c2b1f", 0.03, 0.78, "timber", 2.0),
    ("PierPlank", "564436", 0.02, 0.72, "timber", 2.4),
    ("StoneWall", "6c6f73", 0.03, 0.86, "cobble", 2.6),
    ("SlateRoof", "363e49", 0.05, 0.74, "slate", 2.2),
    ("ThatchRoof", "7d6847", 0.0, 0.92, "bark", 1.8),
    ("ForgedIron", "30353c", 0.86, 0.46, "iron", 1.2),
    ("SteelBlade", "c4ced9", 0.94, 0.22),
    ("SilverBlade", "e4ecf4", 0.97, 0.14),
    ("BrassTrim", "c99649", 0.88, 0.34),
    ("AwningCrimson", "7c2524", 0.0, 0.84, "cloth", 1.4),
    ("AwningOchre", "9a7132", 0.0, 0.85, "cloth", 1.4),
    ("AwningIndigo", "273f5b", 0.0, 0.84, "cloth", 1.4),
    ("SailLinen", "c8bca3", 0.0, 0.86, "cloth", 1.8),
    ("RopeHemp", "8c7350", 0.0, 0.90),
    ("ClayPot", "8d5136", 0.02, 0.72),
    ("AppleRed", "a82622", 0.02, 0.36),
    # Water
    ("FjordWater", "0e2e3b", 0.14, 0.08),
    # Characters & Horse (Kelpie + Ciri-inspired Witcher + Nordic Villagers)
    ("KelpieCoat", "171413", 0.02, 0.46),
    ("KelpieMane", "0f0d0d", 0.01, 0.62),
    ("KelpieHoof", "2a2521", 0.04, 0.50),
    ("SaddleLeather", "4b2a19", 0.04, 0.52, "cloth", 0.8),
    ("WitcherLeather", "23201e", 0.06, 0.54, "cloth", 0.8),
    ("WitcherCloak", "273035", 0.01, 0.82, "cloth", 1.1),
    ("WitcherFur", "5c5249", 0.0, 0.88),
    ("AshHair", "d6dce2", 0.02, 0.46),
    ("SkinWarm", "c9967a", 0.0, 0.56),
    ("TunicWool", "485243", 0.0, 0.86, "cloth", 1.0),
    ("TunicRusset", "6d392b", 0.0, 0.86, "cloth", 1.0),
    ("TunicSlate", "354352", 0.0, 0.86, "cloth", 1.0),
    ("BootLeather", "33241a", 0.03, 0.62),
]

EMITTERS = {
    "TorchFlame": ("ff8d2e", 7.5),
    "ForgeCoal": ("ff4b12", 9.0),
    "BeaconFire": ("ff7b24", 11.0),
    "LanternAmber": ("ffba5c", 4.6),
    "WindowWarm": ("f7b56b", 1.55),
}

OPTICS = {
    "CobbleWet": dict(clearcoat=0.38, coat_roughness=0.16),
    "FjordWater": dict(ior=1.333),
    "KelpieCoat": dict(clearcoat=0.18, coat_roughness=0.32),
    "SteelBlade": dict(anisotropy=0.45),
    "SilverBlade": dict(anisotropy=0.55),
    "SkinWarm": dict(subsurface=0.35),
    "AppleRed": dict(clearcoat=0.40, coat_roughness=0.18),
    "AlpineSnow": dict(subsurface=0.25),
}

DOUBLE_SIDED_FOLIAGE = {
    "SpruceNeedle",
    "SpruceTip",
    "PineNeedle",
    "FernLeaf",
    "HeatherBloom",
}

TOP_COAT_MATERIALS = {
    "SpruceNeedle": 0.65,
    "SpruceTip": 0.80,
    "PineNeedle": 0.55,
    "SlateRoof": 0.85,
    "ThatchRoof": 0.72,
    "MossyRock": 0.75,
    "BasaltCliff": 0.65,
    "WeatheredLog": 0.35,
}


def make_materials():
    mats, info = {}, {}
    for name, tint, metal, rough, *surf in PALETTE + [
        (k, c, 0.0, 0.40) for k, (c, _) in EMITTERS.items()
    ]:
        c = color(tint)
        mat = bpy.data.materials.new(name)
        mat.use_nodes = True
        mat.diffuse_color = (*c, 1.0)
        mat.use_backface_culling = name not in DOUBLE_SIDED_FOLIAGE
        node = mat.node_tree.nodes.get("Principled BSDF")
        node.inputs["Base Color"].default_value = (*c, 1.0)
        node.inputs["Metallic"].default_value = metal
        node.inputs["Roughness"].default_value = rough
        desc = {}
        if name in EMITTERS:
            scale = EMITTERS[name][1]
            node.inputs["Emission Color"].default_value = (*c, 1.0)
            node.inputs["Emission Strength"].default_value = scale
            desc["radiance"] = [round(x * scale, 5) for x in c]
        if name == "FjordWater":
            desc["water"] = [0.75, 0.55, 0.0, 0.0]
            desc["water_foam"] = [0.78, 0.86, 0.90, 0.22]
        if name == "KovirTerrain":
            desc["terrain"] = {
                "coat": "snow",
                "strata": "basalt",
                "ground": "forest_floor",
            }
        if name in TOP_COAT_MATERIALS:
            desc["top_coat"] = TOP_COAT_MATERIALS[name]
        if surf:
            desc["surface"], mat["tile_m"] = surf
        if name in OPTICS:
            desc["optics"] = OPTICS[name]
        if desc:
            info[name] = desc
        mats[name] = mat
    return mats, info


# ---------------------------------------------------------------------------
# Seamless 512x512 procedural PBR tile baker (albedo + normal + ORM)
# ---------------------------------------------------------------------------
def _tile_noise(size, freq, seed):
    rng = np.random.default_rng(seed)
    g = rng.random((freq, freq), dtype=np.float32)
    y = np.linspace(0, freq, size, endpoint=False, dtype=np.float32)
    x = np.linspace(0, freq, size, endpoint=False, dtype=np.float32)
    x0 = np.floor(x).astype(np.int32)
    y0 = np.floor(y).astype(np.int32)
    fx = x - x0
    fy = y - y0
    sx = fx * fx * (3.0 - 2.0 * fx)
    sy = fy * fy * (3.0 - 2.0 * fy)
    x1 = (x0 + 1) % freq
    y1 = (y0 + 1) % freq
    c00 = g[y0[:, None], x0[None, :]]
    c10 = g[y0[:, None], x1[None, :]]
    c01 = g[y1[:, None], x0[None, :]]
    c11 = g[y1[:, None], x1[None, :]]
    top = c00 + (c10 - c00) * sx[None, :]
    bot = c01 + (c11 - c01) * sx[None, :]
    return top + (bot - top) * sy[:, None]


def _fbm(size, base_freq, octaves, seed, aniso_y=1.0):
    acc = np.zeros((size, size), dtype=np.float32)
    amp = 0.5
    norm = 0.0
    for o in range(octaves):
        f = max(2, int(base_freq * (2**o)))
        n = _tile_noise(size, f, seed + o * 97)
        if aniso_y != 1.0:
            # Stretch along Y for wood grain / bark furrows.
            idx = (np.arange(size) * aniso_y).astype(np.int32) % size
            n = n[idx, :]
        acc += n * amp
        norm += amp
        amp *= 0.5
    return acc / norm


def _save_png(path: Path, rgb_or_rgba: np.ndarray, srgb: bool):
    h, w, c = rgb_or_rgba.shape
    rgba = np.ones((h, w, 4), dtype=np.float32)
    rgba[:, :, :c] = np.clip(rgb_or_rgba, 0.0, 1.0)
    img = bpy.data.images.new(path.stem, width=w, height=h, alpha=False, float_buffer=False)
    img.colorspace_settings.name = "sRGB" if srgb else "Non-Color"
    # Blender image buffers are bottom-up.
    img.pixels.foreach_set(rgba[::-1].ravel())
    img.filepath_raw = str(path)
    img.file_format = "PNG"
    img.save()
    bpy.data.images.remove(img)


def _normal_from_height(height: np.ndarray, strength: float):
    gx = (np.roll(height, -1, axis=1) - np.roll(height, 1, axis=1)) * 0.5 * strength
    gy = (np.roll(height, -1, axis=0) - np.roll(height, 1, axis=0)) * 0.5 * strength
    nx = -gx
    ny = -gy
    nz = np.ones_like(height)
    inv = 1.0 / np.sqrt(nx * nx + ny * ny + nz * nz + 1e-8)
    out = np.stack([nx * inv * 0.5 + 0.5, ny * inv * 0.5 + 0.5, nz * inv * 0.5 + 0.5], axis=-1)
    return np.clip(out, 0.0, 1.0)


def _write_set(folder: Path, name: str, albedo, height, rough, ao, metal=None, n_strength=5.5):
    if metal is None:
        metal = np.zeros_like(rough)
    normal = _normal_from_height(height, n_strength)
    orm = np.stack([np.clip(ao, 0.15, 1.0), np.clip(rough, 0.08, 0.98), np.clip(metal, 0.0, 1.0)], axis=-1)
    _save_png(folder / f"{name}_color.png", albedo, srgb=True)
    _save_png(folder / f"{name}_normal.png", normal, srgb=False)
    _save_png(folder / f"{name}_orm.png", orm, srgb=False)


def bake_maps(folder: Path, size: int = 512):
    folder.mkdir(parents=True, exist_ok=True)
    yy, xx = np.mgrid[0:size, 0:size].astype(np.float32) / size

    # 1. Basalt cliff rock: crisp angular strata + micro grain
    n1 = _fbm(size, 6, 5, 101)
    n2 = _fbm(size, 18, 4, 202)
    strata = 0.5 + 0.5 * np.sin((yy * 10.0 + n1 * 1.4) * np.pi * 2.0)
    h = np.clip(n1 * 0.55 + n2 * 0.25 + strata * 0.20, 0, 1)
    col = np.stack([0.36 + 0.28 * h, 0.39 + 0.28 * h, 0.43 + 0.30 * h], axis=-1)
    col += np.stack([-0.03, 0.05, -0.02]) * np.clip((n1 - 0.56) * 2.4, 0, 1)[:, :, None]
    _write_set(folder, "basalt", col, h, 0.72 + 0.22 * (1.0 - h), 0.58 + 0.42 * h, n_strength=7.0)

    # 2. Forest floor: mossy pine-needle loam with twigs & soil patches
    nf1 = _fbm(size, 8, 5, 303)
    nf2 = _fbm(size, 32, 3, 404)
    moss = np.clip((nf1 - 0.42) * 3.0, 0, 1)
    h = np.clip(nf1 * 0.6 + nf2 * 0.4, 0, 1)
    soil = np.array([0.32, 0.25, 0.17], dtype=np.float32)
    green = np.array([0.24, 0.36, 0.19], dtype=np.float32)
    col = soil * (1 - moss[:, :, None]) + green * moss[:, :, None]
    col *= 0.80 + 0.35 * nf2[:, :, None]
    _write_set(folder, "forest_floor", col, h, 0.82 + 0.14 * (1 - h), 0.55 + 0.45 * h, n_strength=5.2)

    # 3. Alpine snow: soft wind-drifted micro-sastrugi + sparkle grain
    ns1 = _fbm(size, 6, 4, 505)
    ns2 = _fbm(size, 40, 3, 606)
    h = np.clip(ns1 * 0.78 + ns2 * 0.22, 0, 1)
    col = np.stack([0.86 + 0.11 * h, 0.90 + 0.08 * h, 0.95 + 0.05 * h], axis=-1)
    _write_set(folder, "snow", col, h, 0.34 + 0.20 * (1 - ns2), 0.82 + 0.18 * h, n_strength=2.6)

    # 4. Wet cobblestone: staggered stone blocks with dark damp mortar joints
    rows, cols = 10, 8
    ry = yy * rows
    ri = np.floor(ry).astype(np.int32)
    rx = xx * cols + (ri % 2) * 0.5
    ci = np.floor(rx).astype(np.int32)
    fy = ry - np.floor(ry)
    fx = rx - np.floor(rx)
    # Stone cell hash for subtle tonal variation
    hval = ((ri * 73856093) ^ (ci * 19349663)) & 255
    tone = 0.78 + 0.32 * (hval.astype(np.float32) / 255.0)
    edge = np.minimum(np.minimum(fx, 1.0 - fx), np.minimum(fy, 1.0 - fy))
    stone = np.clip((edge - 0.06) / 0.11, 0, 1)
    grain = _fbm(size, 24, 4, 707)
    h = np.clip(stone * (0.65 + 0.35 * grain), 0, 1)
    c_stone = np.stack([0.46 * tone, 0.49 * tone, 0.52 * tone], axis=-1) * (0.85 + 0.25 * grain[:, :, None])
    c_mortar = np.array([0.18, 0.21, 0.17], dtype=np.float32)
    col = c_mortar * (1 - stone[:, :, None]) + c_stone * stone[:, :, None]
    # Damp crevices have low roughness; worn stone tops slightly rougher
    rough = 0.32 + 0.36 * stone + 0.12 * (grain - 0.5)
    _write_set(folder, "cobble", col, h, rough, 0.38 + 0.62 * stone, n_strength=8.5)

    # 5. Conifer bark: deep vertical fissures
    nb1 = _fbm(size, 14, 5, 808, aniso_y=0.35)
    nb2 = _fbm(size, 28, 3, 909, aniso_y=0.5)
    furrow = np.clip(np.abs(np.sin((xx * 18.0 + nb1 * 2.2) * np.pi)), 0, 1)
    h = np.clip(furrow * 0.65 + nb2 * 0.35, 0, 1)
    col = np.stack([0.42 + 0.30 * h, 0.31 + 0.24 * h, 0.22 + 0.18 * h], axis=-1)
    _write_set(folder, "bark", col, h, 0.84 + 0.14 * (1 - h), 0.42 + 0.58 * h, n_strength=7.5)

    # 6. Weathered Nordic timber planks
    planks = 6
    py = yy * planks
    pi_idx = np.floor(py).astype(np.int32)
    pf = py - pi_idx
    seam = np.clip((np.minimum(pf, 1.0 - pf) - 0.025) / 0.04, 0, 1)
    wood_grain = _fbm(size, 16, 4, 1010, aniso_y=0.25)
    ptone = 0.80 + 0.26 * (((pi_idx * 97 + 13) % 17) / 16.0)
    h = np.clip(seam * (0.68 + 0.32 * wood_grain), 0, 1)
    col = np.stack([0.58 * ptone, 0.46 * ptone, 0.36 * ptone], axis=-1) * (0.76 + 0.38 * wood_grain[:, :, None])
    col *= 0.45 + 0.55 * seam[:, :, None]
    _write_set(folder, "timber", col, h, 0.70 + 0.24 * (1 - wood_grain), 0.48 + 0.52 * seam, n_strength=6.0)

    # 7. Slate roof shingles
    s_rows, s_cols = 12, 8
    sy = yy * s_rows
    si = np.floor(sy).astype(np.int32)
    sx = xx * s_cols + (si % 2) * 0.5
    ci = np.floor(sx).astype(np.int32)
    sfx = sx - np.floor(sx)
    sfy = sy - np.floor(sy)
    gap = np.clip(np.minimum(sfx, 1.0 - sfx) / 0.06, 0, 1)
    lap = np.clip(sfy / 0.15, 0, 1)
    sh_grain = _fbm(size, 20, 3, 1111)
    stone_v = 0.78 + 0.30 * ((((si * 37) ^ (ci * 91)) & 15) / 15.0)
    h = np.clip(gap * (0.35 + 0.45 * sfy + 0.20 * sh_grain), 0, 1)
    col = np.stack([0.42 * stone_v, 0.47 * stone_v, 0.53 * stone_v], axis=-1) * (0.62 + 0.38 * lap[:, :, None])
    _write_set(folder, "slate", col, h, 0.66 + 0.24 * (1 - sh_grain), 0.52 + 0.48 * (gap * lap), n_strength=7.0)

    # 8. Woven medieval wool/linen cloth
    warp = 0.5 + 0.5 * np.sin(xx * 64.0 * tau_f())
    weft = 0.5 + 0.5 * np.sin(yy * 64.0 * tau_f())
    weave = 0.5 * (warp * 0.6 + weft * 0.6) + 0.25 * _fbm(size, 10, 3, 1212)
    h = np.clip(weave, 0, 1)
    col = np.stack([0.82 + 0.16 * h, 0.80 + 0.16 * h, 0.78 + 0.16 * h], axis=-1)
    _write_set(folder, "cloth", col, h, 0.80 + 0.15 * (1 - h), 0.72 + 0.28 * h, n_strength=3.0)

    # 9. Hammered forged iron
    ni = _fbm(size, 16, 4, 1313)
    dimple = _fbm(size, 32, 3, 1414)
    h = np.clip(0.6 * ni + 0.4 * dimple, 0, 1)
    col = np.stack([0.52 + 0.22 * h, 0.54 + 0.22 * h, 0.58 + 0.22 * h], axis=-1)
    _write_set(
        folder,
        "iron",
        col,
        h,
        0.34 + 0.32 * (1 - dimple),
        0.65 + 0.35 * h,
        metal=np.full_like(h, 0.90),
        n_strength=4.5,
    )


def tau_f():
    return float(2.0 * np.pi)
