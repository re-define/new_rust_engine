"""Linked Blender collections, shared GLB libraries and the district manifest."""

import json
from collections import defaultdict
from math import radians
from pathlib import Path

import bpy
from mathutils import Vector

import surfaces
import tour


def vec(values):
    return [round(float(v), 5) for v in values]


class Assembly:
    """Transforms are kept in Blender meters until import, including spot targets."""

    def __init__(self):
        self.parts, self.lights = [], []

    def add(self, name, p=(0, 0, 0), angle=0, scale=1):
        xyz = (scale,) * 3 if isinstance(scale, (float, int)) else scale
        self.parts.append([name, vec(p), round(angle, 4), vec(xyz)])
        return self

    def lamp(self, pos, color, power, reach, radius=0.26, target=None, cone=46, length=0, shadows=None):
        lamp = {
            "pos": vec(pos),
            "color": vec(surfaces.color(color)),
            "power": power,
            "reach": reach,
            "radius": radius,
        }
        if target is not None:
            lamp["direction"] = vec((Vector(target) - Vector(pos)).normalized())
            if length:
                lamp["length"] = length
            else:
                lamp["cone"] = cone
        # Focused fixtures default to a shadow ray. Long emissive strips
        # are fill lights unless the assembly explicitly opts in.
        lamp["shadows"] = "cone" in lamp if shadows is None else shadows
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
        self.shuttles = []
        self.walks = []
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
            "libraries": self.libraries,
            "materials": self.palette,
            "assemblies": {k: vars(v) for k, v in self.groups.items()},
            "world": vars(self.root),
            "shuttles": self.shuttles,
            "walks": self.walks,
        }
        for obj in [*self.groups.values(), self.root]:
            for key, _, _, _ in obj.parts:
                if key not in self.groups and key not in self.collections:
                    raise ValueError("Missing placement " + key)

        # Keep one transform per line, with short arrays for direct editing.
        def encode(item):
            return json.dumps(item, ensure_ascii=False, allow_nan=False, separators=(",", ":"))

        lines = ["{"]
        for key in ("version", "libraries", "materials"):
            lines.append(f'  "{key}": ' + json.dumps(doc[key], indent=2, ensure_ascii=False) + ",")
        lines.append('  "shuttles": ' + encode(doc["shuttles"]) + ",")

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
        (self.folder / "district.json").write_text(
            "\n".join(lines) + "\n", encoding="utf-8", newline="\n"
        )
        csv = ["library,model,vertices,triangles,materials"] + [
            ",".join(map(str, row)) for row in self.counts
        ]
        (self.folder / "inventory.csv").write_text(
            "\n".join(csv) + "\n", encoding="utf-8", newline="\n"
        )
        print("Unique triangles:", sum(row[3] for row in self.counts), "assemblies:", len(self.groups))

    def save_source(self, path):
        """The editable world shares exactly the instances exported to Rust."""
        bpy.ops.object.select_all(action="DESELECT")
        surfaces.preview_materials(self.folder / "maps", self.mats, self.palette)
        bpy.context.view_layer.layer_collection.children[self.source.name].exclude = True
        groups = bpy.data.collections.new("02   PREFABS")
        bpy.context.scene.collection.children.link(groups)
        bpy.context.view_layer.layer_collection.children[groups.name].exclude = True
        for name in self.groups:
            collection = bpy.data.collections.new(name)
            self.collections[name] = collection
            groups.children.link(collection)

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
                kind = "AREA" if "length" in lamp else "SPOT" if "cone" in lamp else "POINT"
                light = bpy.data.lights.new(kind, kind)
                light.color = lamp["color"]
                light.use_shadow = lamp["shadows"]
                light.energy = lamp["power"] * 10
                if kind == "AREA":
                    light.shape = "RECTANGLE"
                    light.size = lamp["length"]
                    light.size_y = lamp["radius"] * 2
                else:
                    light.shadow_soft_size = lamp["radius"]
                    if kind == "SPOT":
                        light.spot_size = radians(lamp["cone"] * 2)
                obj = bpy.data.objects.new(kind, light)
                obj.location = lamp["pos"]
                if "direction" in lamp:
                    axis = Vector(lamp["direction"])
                    if kind == "AREA":
                        obj.rotation_euler = axis.to_track_quat("X", "Z").to_euler()
                    else:
                        obj.rotation_euler = axis.to_track_quat("-Z", "Y").to_euler()
                collection.objects.link(obj)

        for name, group in self.groups.items():
            place(self.collections[name], group)
        scene = bpy.context.scene
        city = bpy.data.collections.new("03   AFTERLIGHT")
        scene.collection.children.link(city)
        # Keep the opening view interactive in Blender. All outlying sectors
        # remain linked for rendering and are exported to the engine.
        sectors = {}
        for part in self.root.parts:
            x, y, _ = part[1]
            address = (int((x + 144) // 288), int((y + 144) // 288))
            sectors.setdefault(address, Assembly()).parts.append(part)
        for (x, y), group in sorted(sectors.items()):
            name = "Central port" if x == y == 0 else f"Sector {x:+02} {y:+02}"
            child = bpy.data.collections.new(name)
            city.children.link(child)
            child.hide_viewport = bool(x or y)
            place(child, group)
        if self.root.lights:
            lights = Assembly()
            lights.lights = self.root.lights
            place(city, lights)
        moving = bpy.data.collections.new("04   IN SERVICE")
        scene.collection.children.link(moving)
        # Start frame matches game time 0. Vehicles are collections, so every
        # running train and its headlamps can be repositioned as one object.
        scene.render.fps = 24
        city["delivery_routes"] = json.dumps(self.walks, separators=(",", ":"))
        for run in self.shuttles:
            obj = bpy.data.objects.new(run["assembly"] + ".run", None)
            obj.instance_type = "COLLECTION"
            obj.instance_collection = self.collections[run["assembly"]]
            obj.location = run["pos"]
            obj["speed_mps"] = run["speed"]
            obj["endpoints_m"] = run["limit"]
            obj.empty_display_size = 0.4
            moving.objects.link(obj)
            tour.train(scene, obj, run)
        # Lettering has already been converted to geometry. Keep the blend
        # independent of workstation font paths.
        for font in list(bpy.data.fonts):
            if font.filepath and font.filepath != "<builtin>":
                bpy.data.fonts.remove(font, do_unlink=True)
        cam = bpy.data.objects.new("Market view", bpy.data.cameras.new("Street Lens"))
        scene.collection.objects.link(cam)
        tour.camera(scene, cam)
        scene.world = bpy.data.worlds.new("Indigo")
        scene.world.color = (0.025, 0.036, 0.095)
        for area in bpy.context.screen.areas:
            if area.type == "VIEW_3D":
                area.spaces.active.region_3d.view_perspective = "CAMERA"
                area.spaces.active.overlay.show_overlays = False
                area.spaces.active.shading.color_type = "MATERIAL"
                area.spaces.active.clip_end = 4000.0
        bpy.context.preferences.filepaths.save_version = 0
        path.parent.mkdir(parents=True, exist_ok=True)
        bpy.ops.wm.save_as_mainfile(filepath=str(path), compress=True, relative_remap=True)
