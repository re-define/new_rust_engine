"""Linked Blender collections, GLB library export, and kovir.json manifest writer."""

import json
from collections import defaultdict
from math import radians
from pathlib import Path

import bpy
from mathutils import Vector

import surfaces


def vec(values):
    return [round(float(v), 5) for v in values]


class Assembly:
    """Transforms stay in Blender meters (+Z up, -Y front) until Rust import."""

    def __init__(self):
        self.parts, self.lights = [], []

    def add(self, name, p=(0, 0, 0), angle=0, scale=1):
        xyz = (scale,) * 3 if isinstance(scale, (float, int)) else scale
        self.parts.append([name, vec(p), round(angle, 4), vec(xyz)])
        return self

    def lamp(self, pos, color_hex, power, reach, radius=0.22, target=None, cone=52, shadows=True):
        lamp = {
            "pos": vec(pos),
            "color": vec(surfaces.color(color_hex)),
            "power": power,
            "reach": reach,
            "radius": radius,
            "shadows": bool(shadows),
        }
        if target is not None:
            lamp["direction"] = vec((Vector(target) - Vector(pos)).normalized())
            lamp["cone"] = cone
        self.lights.append(lamp)
        return self


class Catalog:
    def __init__(self, folder):
        bpy.ops.wm.read_factory_settings(use_empty=True)
        self.folder = Path(folder)
        self.folder.mkdir(parents=True, exist_ok=True)
        self.mats, self.palette = surfaces.make_materials()
        self.objects, self.groups, self.collections = {}, {}, {}
        self.libraries = defaultdict(dict)
        self.root = Assembly()
        self.walks = []
        self.rides = []
        self.source = bpy.data.collections.new("01   MODEL LIBRARY")
        bpy.context.scene.collection.children.link(self.source)
        self.counts = []

    def model(self, lib, mesh):
        name = mesh.name
        if name in self.collections:
            raise ValueError("Duplicate asset " + name)
        collection = bpy.data.collections.new(name)
        self.collections[name] = collection
        self.source.children.link(collection)
        obj = mesh.finish(collection, self.mats)
        self.objects[name] = obj
        self.libraries[lib][name] = mesh.props
        count = len(obj.data.loop_triangles)
        self.counts.append((lib, name, len(obj.data.vertices), count, len(obj.data.materials)))
        print(f"{lib:16} {name:25} {count:10,} triangles", flush=True)
        return name

    def group(self, name):
        if name in self.collections or name in self.groups:
            raise ValueError("Duplicate group " + name)
        self.groups[name] = Assembly()
        return self.groups[name]

    def export(self):
        for lib, models in self.libraries.items():
            bpy.ops.object.select_all(action="DESELECT")
            skinned = False
            for name in models:
                obj = self.objects[name]
                obj.select_set(True)
                if obj.parent and obj.parent.type == "ARMATURE":
                    obj.parent.select_set(True)
                    skinned = True
            path = self.folder / (lib + ".glb")
            result = bpy.ops.export_scene.gltf(
                filepath=str(path),
                export_format="GLB",
                use_selection=True,
                export_apply=not skinned,
                export_yup=True,
                export_materials="EXPORT",
                export_texcoords=True,
                export_normals=True,
                export_cameras=False,
                export_lights=False,
                export_animations=False,
                export_skins=skinned,
                export_morph=False,
                export_extras=False,
            )
            if "FINISHED" not in result:
                raise RuntimeError(f"Export failed: {lib}")
        self.manifest()

    def manifest(self):
        doc = {
            "version": 1,
            "libraries": dict(self.libraries),
            "materials": self.palette,
            "assemblies": {k: vars(v) for k, v in self.groups.items()},
            "world": vars(self.root),
            "rides": self.rides,
            "walks": self.walks,
        }
        for obj in [*self.groups.values(), self.root]:
            for key, _, _, _ in obj.parts:
                if key not in self.groups and key not in self.collections:
                    raise ValueError("Missing placement " + key)

        def encode(item):
            return json.dumps(item, ensure_ascii=False, allow_nan=False, separators=(",", ":"))

        lines = ["{"]
        for key in ("version", "libraries", "materials"):
            lines.append(f'  "{key}": ' + json.dumps(doc[key], indent=2, ensure_ascii=False) + ",")
        lines.append('  "rides": [\n' + ",\n".join("    " + encode(r) for r in doc["rides"]) + "\n  ],")
        lines.append('  "walks": [\n' + ",\n".join("    " + encode(w) for w in doc["walks"]) + "\n  ],")

        def block(group):
            return (
                '{"parts":[\n'
                + ",\n".join("    " + encode(p) for p in group["parts"])
                + '\n  ],"lights":[\n'
                + ",\n".join("    " + encode(l) for l in group["lights"])
                + "\n  ]}"
            )

        lines.extend(
            [
                '  "assemblies":{',
                ",\n".join("  " + encode(k) + ":" + block(v) for k, v in doc["assemblies"].items()),
                "  },",
                '  "world":' + block(doc["world"]),
                "}",
            ]
        )
        (self.folder / "kovir.json").write_text("\n".join(lines) + "\n", encoding="utf-8", newline="\n")
        csv = ["library,model,vertices,triangles,materials"] + [
            ",".join(map(str, row)) for row in self.counts
        ]
        (self.folder / "inventory.csv").write_text("\n".join(csv) + "\n", encoding="utf-8", newline="\n")
        print("Unique triangles:", sum(row[3] for row in self.counts), "assemblies:", len(self.groups))

    def save_source(self, path: Path):
        path.parent.mkdir(parents=True, exist_ok=True)
        bpy.ops.object.select_all(action="DESELECT")
        bpy.context.view_layer.layer_collection.children[self.source.name].exclude = True
        groups = bpy.data.collections.new("02   PREFABS")
        bpy.context.scene.collection.children.link(groups)
        bpy.context.view_layer.layer_collection.children[groups.name].exclude = True
        for name in self.groups:
            col = bpy.data.collections.new(name)
            self.collections[name] = col
            groups.children.link(col)

        def place(collection, group):
            for name, p, yaw, scale in group.parts:
                obj = bpy.data.objects.new(name + ".ref", None)
                obj.instance_type = "COLLECTION"
                obj.instance_collection = self.collections[name]
                obj.location = p
                obj.rotation_euler[2] = radians(yaw)
                obj.scale = scale
                obj.empty_display_size = 0.25
                collection.objects.link(obj)
            for lamp in group.lights:
                kind = "SPOT" if "cone" in lamp else "POINT"
                light = bpy.data.lights.new(kind, kind)
                light.color = lamp["color"]
                light.use_shadow = lamp["shadows"]
                light.energy = lamp["power"] * 12
                light.shadow_soft_size = lamp["radius"]
                if kind == "SPOT":
                    light.spot_size = radians(lamp["cone"] * 2)
                obj = bpy.data.objects.new(kind, light)
                obj.location = lamp["pos"]
                if "direction" in lamp:
                    obj.rotation_euler = Vector(lamp["direction"]).to_track_quat("-Z", "Y").to_euler()
                collection.objects.link(obj)

        for name, group in self.groups.items():
            place(self.collections[name], group)
        world_col = bpy.data.collections.new("03   KOVIR_VALDREST")
        bpy.context.scene.collection.children.link(world_col)
        place(world_col, self.root)
        bpy.ops.wm.save_as_mainfile(filepath=str(path))
