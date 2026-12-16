"""Afterlight's shared PBR palette and seamless procedural tile sources."""

import bpy
import numpy as np


# Display colors are sRGB. The engine receives linear values in the glTF PBR data.
def color(hexcode):
    srgb = np.array(list(bytes.fromhex(hexcode)), dtype=np.float32) / 255.0
    return tuple(
        float(v) for v in np.where(srgb < 0.04045, srgb / 12.92, ((srgb + 0.055) / 1.055) ** 2.4)
    )


# Name, display color, metallic fraction, perceptual roughness, optional surface and pitch.
PALETTE = [
    ("Asphalt", "bdcbd8", 0.04, 1, "asphalt", 6),
    ("Paving", "9ba2ac", 0.06, 0.84, "porcelain", 2.4),
    ("Cement", "a2a4a7", 0.05, 0.9, "concrete", 3.2),
    ("Slate", "4a5160", 0.03, 0.84, "concrete", 4),
    ("Basalt", "343a46", 0.1, 0.83, "porcelain", 1.2),
    ("Pearl", "d0dadc", 0.21, 0.82, "enamel", 2.2),
    ("Enamel", "34445a", 0.44, 0.67, "enamel", 2.8),
    ("Celadon", "4cb7ac", 0.33, 0.41, "enamel", 2.5),
    ("Opal", "c3fff7", 0.23, 0.32, "enamel", 1.05),
    ("Petrol", "176471", 0.49, 0.74, "enamel", 2.8),
    ("Red", "b63433", 0.32, 0.73, "enamel", 1.4),
    ("Postal", "efa728", 0.38, 0.7, "enamel", 1.8),
    ("Bone", "eee6c8", 0.08, 0.25),
    ("Orange", "ec5a2d", 0.37, 0.36),
    ("Night", "101420", 0.05, 0.58),
    ("TarmacInk", "f7eecb", 0.08, 0.78, "concrete", 0.94),
    ("Yellow", "f7b634", 0.06, 0.75, "concrete", 0.76),
    ("Iron", "3f4853", 0.76, 0.86, "steel", 2.8),
    ("Steel", "818695", 0.73, 0.76, "steel", 1.7),
    ("Nickel", "bdc5cc", 0.82, 0.66, "steel", 0.85),
    ("Chrome", "d4e5ec", 0.92, 0.17),
    ("Brass", "dc9957", 0.75, 0.68, "steel", 0.65),
    ("Copper", "af6044", 0.78, 0.74, "steel", 1.1),
    ("Cable", "131826", 0.2, 0.46),
    ("Rubber", "202330", 0.02, 0.64),
    ("Mirror", "34475a", 0.65, 0.14),
    ("Shade", "162638", 0.58, 0.18),
    ("Glass", "235063", 0.52, 0.15),
    ("Timber", "cb7743", 0.02, 0.76, "cedar", 2.5),
    ("Cedar", "915032", 0.02, 0.85, "cedar", 1.8),
    ("Bamboo", "edbc84", 0.08, 0.67, "cedar", 0.85),
    ("Satin", "9c193e", 0.16, 0.42),
    ("Velvet", "166571", 0.12, 0.47),
    ("Ink", "162232", 0.01, 0.68),
    ("AmberGlass", "9d5422", 0.21, 0.14),
    ("Bottle", "185745", 0.29, 0.15),
    ("Cobalt", "2d4f8e", 0.23, 0.17),
    ("Bark", "754c38", 0, 0.98, "cedar", 0.65),
    ("Palm", "377958", 0, 0.51),
    ("Frond", "64a051", 0, 0.49),
    ("Moss", "275a48", 0, 0.65),
    ("Emerald", "21865e", 0, 0.44),
    ("Vermilion", "ed542d", 0, 0.62),
    ("Maple", "b52236", 0, 0.54),
    ("Tip", "f48a31", 0, 0.55),
    ("Soil", "392d35", 0.01, 1, "concrete", 0.6),
    ("Lagoon", "0e3942", 0.21, 0.096),
    ("Lily", "385f38", 0.09, 0.49),
    ("Blossom", "fa91bc", 0.05, 0.39),
    ("Ivory", "ffede5", 0.043, 0.38),
    ("Jade", "57bf78", 0, 0.47),
    ("GoldLeaf", "bfb832", 0.02, 0.51),
    ("Willow", "468744", 0.01, 0.56),
]
# Emission is a radiance multiplier on the physical sign material. Associated
# Blender lamps are separate instances, so a letter does not cost a local light.
EMITTERS = {
    "Apricot": ("ffac80", 0.825),
    "Lacquer": ("a81214", 0.673),
    "Kohaku": ("dd2a16", 0.795),
    "LotusGlow": ("ff7392", 1.17),
    "Frost": ("8affdf", 0.996),
    "Jewel": ("1ca7b1", 0.47),
    "Aquamarine": ("36cccf", 0.68),
    "Silk": ("ffdaba", 0.976),
    "Persimmon": ("ff6022", 1.183),
    "Ice": ("59f5ff", 5.1),
    "Ocean": ("278ffa", 4.4),
    "Blue": ("5384ff", 3.6),
    "White": ("deefff", 3.9),
    "Cream": ("ffe3ae", 4.1),
    "Gold": ("ffac45", 5.2),
    "Flame": ("ff5417", 4.9),
    "Scarlet": ("ff2537", 6.2),
    "Rose": ("ff4282", 5.2),
    "Pink": ("fa54ce", 4.4),
    "Violet": ("a16dff", 4.1),
    "Mint": ("2dffc0", 4.2),
    "Paper": ("ffc688", 1.4),
    "Window": ("93c8eb", 0.64),
    "Home": ("f6bb82", 0.97),
    "Lime": ("cdff51", 3.1),
    "LED": ("68aaff", 1.3),
    "Dusk": ("4478a4", 0.32),
    "Tea": ("ff7845", 1.55),
    "Lilac": ("cc95e7", 0.81),
}


# Scene-authored optical coefficients. Extinction and thickness use metres.
OPTICS = {
    "Asphalt": dict(clearcoat=0.12, coat_roughness=0.27),
    "Enamel": dict(clearcoat=0.42, coat_roughness=0.18),
    "Celadon": dict(clearcoat=0.5, coat_roughness=0.12),
    "Postal": dict(clearcoat=0.6, coat_roughness=0.14),
    "Nickel": dict(anisotropy=0.62),
    "Copper": dict(anisotropy=0.45),
    "Satin": dict(anisotropy=-0.45, subsurface=0.28),
    "Ivory": dict(subsurface=0.58),
    "Glass": dict(thin=True, transmission=0.86, ior=1.52, thickness=0.008, absorption=[28, 10, 4]),
    "AmberGlass": dict(thin=True, transmission=0.78, ior=1.51, thickness=0.006, absorption=[9, 70, 192]),
    "Bottle": dict(transmission=0.78, ior=1.52, thickness=0.006, absorption=[210, 32, 64]),
    "Cobalt": dict(transmission=0.75, ior=1.52, thickness=0.006, absorption=[190, 94, 8]),
    "Blossom": dict(subsurface=0.38, thin=True, transmission=0.16),
    "Lagoon": dict(ior=1.333),
}


def optical_layers(name, desc):
    if name in OPTICS:
        desc["optics"] = OPTICS[name]
    # Same program with instance-specific enamel tints.
    if name in {"Celadon", "Postal"}:
        desc["graph"] = {
            "nodes": [{"input": "base"}, {"input": "parameter"}, {"mul": [0, 1]}],
            "color": 2,
        }
        desc["parameter"] = [0.91, 1, 0.96, 1] if name == "Celadon" else [1, 0.96, 0.9, 1]


def make_materials():
    mats, info = {}, {}
    for name, tint, metal, rough, *surf in PALETTE + [
        (k, c, 0, 0.42) for k, (c, _) in EMITTERS.items()
    ]:
        if name in mats:
            raise ValueError(f"Duplicate surface {name}. Blender suffixes would break GLB bindings.")
        c = color(tint)
        mat = bpy.data.materials.new(name)
        if mat.name != name:
            raise ValueError(f"Unexpected material name {mat.name}, expected {name}")
        mat.use_nodes = True
        mat.diffuse_color = (*c, 1)
        mat.use_backface_culling = name not in {
            "Palm",
            "Frond",
            "Moss",
            "Emerald",
            "Maple",
            "Tip",
            "Vermilion",
            "GoldLeaf",
            "Jade",
            "Willow",
            "Lily",
            "Blossom",
            "Ivory",
        }
        node = mat.node_tree.nodes.get("Principled BSDF")
        node.inputs["Base Color"].default_value = (*c, 1)
        node.inputs["Metallic"].default_value = metal
        node.inputs["Roughness"].default_value = rough
        desc = {}
        if name in EMITTERS:
            scale = EMITTERS[name][1]
            node.inputs["Emission Color"].default_value = (*c, 1)
            node.inputs["Emission Strength"].default_value = scale
            desc["radiance"] = [round(x * scale, 6) for x in c]
        if name == "Lagoon":
            desc["water"] = [0.53, 0.38, 0.0, 0.0]
        if surf:
            desc["surface"], mat["tile_m"] = surf
        optical_layers(name, desc)
        if desc:
            info[name] = desc
        mats[name] = mat
    return mats, info


def make_maps(folder, kind, n, seed):
    """Synthesize an albedo multiplier, tangent normal and packed AO/R/M."""
    rng = np.random.default_rng(seed)
    y, x = np.mgrid[0:n, 0:n].astype(np.float32) / n
    rand = lambda: rng.random((n, n), dtype=np.float32) - 0.5

    def noise(nu, nv=None):
        nv = nv or nu
        rx, ry = x * nu, y * nv
        i, j = rx.astype(np.int32), ry.astype(np.int32)
        u, v = rx - i, ry - j
        u, v = (u * u * (3 - 2 * u)).astype("f"), (v * v * (3 - 2 * v)).astype("f")
        h = rng.random((nv, nu), dtype=np.float32) - 0.5
        a, b = (i + 1) % nu, (j + 1) % nv
        return ((1 - u) * h[j, i] + u * h[j, a]) * (1 - v) + ((1 - u) * h[b, i] + u * h[b, a]) * v

    def sat(t):
        return np.clip(t, 0, 1)

    body = noise(4) * 0.52 + noise(11) * 0.27 + noise(27) * 0.14 + noise(80) * 0.07
    grain = rand()
    fleck = noise(290) * 0.7 + grain * 0.3
    rough = 0.72 + 0.26 * body + 0.13 * fleck
    shade = 0.88 + 0.21 * body + 0.12 * fleck
    height = 0.2 * noise(26) + fleck * 0.11
    ao = np.ones_like(x)
    if kind == "asphalt":
        aggregate = noise(420) * 0.3 + noise(710) * 0.3 + 0.38 * grain
        wash = noise(13, 4) * 0.53 + noise(22, 8) * 0.32 + 0.24 * noise(65, 19)
        dry = sat((body + 0.41 * wash + fleck * 0.03 + 0.065) * 9)
        rough = 0.095 + dry * (0.42 + 0.3 * aggregate) + 0.10 * noise(60, 22)
        shade = 0.21 + 0.115 * dry + 0.12 * body + aggregate * (0.16 + 0.19 * dry)
        height = (0.5 * aggregate + 0.14 * fleck) * (0.12 + 0.88 * dry) + 0.14 * wash + 0.18 * body
        ao = 0.91 + 0.09 * grain
    elif kind == "porcelain":
        xx = x * 4
        yy = y * 4
        d = np.minimum(abs((xx + 0.5) % 1 - 0.5), abs((yy + 0.5) % 1 - 0.5))
        grout = 1 - sat((d - 0.004 + fleck * 0.002) * 85)
        tint = rng.random((4, 4), dtype="f") - 0.5
        shade = (
            0.75
            + body * 0.37
            + 0.18 * tint[xx.astype(int), yy.astype(int)]
            - 0.36 * grout
            + 0.12 * fleck
        )
        rough = 0.32 + 0.57 * body + 0.065 * grain + grout * 0.5
        height = 0.22 * body + fleck * 0.048 + noise(60) * 0.06 - grout * 0.8
        ao -= 0.47 * grout
    elif kind == "cedar":
        grainline = np.sin(
            (x * 45 + noise(5, 7) * 2 + noise(12, 4) * 0.8 + noise(90, 7) * 0.27) * np.pi * 2
        )
        fiber = noise(340, 11) * 0.6 + noise(129, 11) * 0.3
        shade = 0.76 + 0.09 * grainline + fiber * 0.52 + 0.27 * body + grain * 0.08
        height = 0.08 * grainline + fiber * 0.19 + 0.05 * fleck
        rough = 0.61 + fiber * 0.23 + grainline * 0.05
    elif kind == "concrete":
        holes = sat((-fleck - 0.25) * 10)
        drip = noise(55, 3) + noise(180, 6) * 0.27
        shade = 0.77 + 0.36 * body + 0.18 * fleck - 0.31 * holes + 0.1 * drip
        height += 0.14 * body + 0.14 * grain + 0.24 * fleck - 0.25 * holes
        ao -= 0.35 * holes
    elif kind == "steel":
        streak = noise(7, 425) + 0.27 * noise(12, 160) + 0.12 * grain
        scuff = sat((noise(181, 5) - 0.37) * 10) * sat(body * 6 + 0.45)
        rough = 0.4 + 0.27 * body + 0.31 * streak + 0.31 * scuff
        height = 0.07 * streak + 0.037 * fleck - 0.08 * scuff
        shade = 0.87 + 0.12 * body + 0.14 * streak - 0.15 * scuff
    elif kind == "enamel":
        patina = sat((noise(65, 6) + 0.36 * fleck + body - 0.19) * 4)
        etch = sat((noise(314, 7) - 0.35) * 5) * sat((noise(8) + 0.3) * 2)
        height = 0.042 * grain + body * 0.2 + noise(5, 13) * 0.04 - 0.07 * etch
        rough = 0.55 + 0.52 * body + 0.21 * patina + 0.14 * grain + 0.24 * etch
        shade = 0.89 + 0.18 * body + 0.096 * fleck - 0.13 * patina - 0.19 * etch
    else:
        raise ValueError(kind)
    dx = np.roll(height, 1, 1) - np.roll(height, -1, 1)
    dy = np.roll(height, 1, 0) - np.roll(height, -1, 0)
    nz = 1 / np.sqrt(1 + dx * dx + dy * dy)
    normal = np.stack((0.5 + 0.5 * dx * nz, 0.5 + 0.5 * dy * nz, 0.5 + 0.5 * nz), axis=2)
    base = np.stack((shade * 0.99, shade, shade * 1.015), axis=2)
    orm = np.stack((ao, rough, np.ones_like(x)), axis=2)
    for suffix, rgb in [("color", base), ("normal", normal), ("orm", orm)]:
        filename = f"{kind}_{suffix}.png"
        image = bpy.data.images.new(filename, n, n, alpha=False, float_buffer=False)
        image.colorspace_settings.name = "Non-Color"
        rgba = np.ones((n, n, 4), dtype=np.float32)
        rgba[:, :, :3] = sat(rgb)
        image.pixels.foreach_set(rgba.ravel())
        image.update()
        image.filepath_raw = str(folder / filename)
        image.file_format = "PNG"
        image.save()
        bpy.data.images.remove(image)


def bake_maps(folder):
    folder.mkdir(parents=True, exist_ok=True)
    for i, kind in enumerate(sorted({row[4] for row in PALETTE if len(row) > 5})):
        print("Generating", kind, flush=True)
        make_maps(folder, kind, 2048 if kind == "asphalt" else 1024, 7729 + i)


def preview_materials(folder, mats, info):
    for name, desc in info.items():
        if "surface" not in desc:
            continue
        tree = mats[name].node_tree
        node = tree.nodes.get("Principled BSDF")
        for index, suffix in enumerate(["color", "normal", "orm"]):
            path = folder / (desc["surface"] + "_" + suffix + ".png")
            tex = tree.nodes.new("ShaderNodeTexImage")
            tex.location = (-940, 260 - index * 330)
            tex.image = bpy.data.images.load(str(path), check_existing=True)
            if not tex.image.packed_file:
                tex.image.pack()
            if suffix == "color":
                mix = tree.nodes.new("ShaderNodeMixRGB")
                mix.location = (-410, 280)
                mix.blend_type = "MULTIPLY"
                mix.inputs[0].default_value = 1
                mix.inputs[1].default_value = mats[name].diffuse_color
                tree.links.new(tex.outputs[0], mix.inputs[2])
                tree.links.new(mix.outputs[0], node.inputs["Base Color"])
            elif suffix == "normal":
                tex.image.colorspace_settings.name = "Non-Color"
                convert = tree.nodes.new("ShaderNodeNormalMap")
                convert.location = (-410, -25)
                tree.links.new(tex.outputs[0], convert.inputs["Color"])
                tree.links.new(convert.outputs[0], node.inputs["Normal"])
            else:
                tex.image.colorspace_settings.name = "Non-Color"
                sep = tree.nodes.new("ShaderNodeSeparateColor")
                sep.location = (-610, -370)
                tree.links.new(tex.outputs[0], sep.inputs[0])
                mul = tree.nodes.new("ShaderNodeMath")
                mul.operation = "MULTIPLY"
                mul.location = (-410, -370)
                mul.inputs[1].default_value = node.inputs["Roughness"].default_value
                tree.links.new(sep.outputs["Green"], mul.inputs[0])
                tree.links.new(mul.outputs[0], node.inputs["Roughness"])
