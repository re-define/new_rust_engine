"""Meter-scale mesh construction in Blender coordinates. Front is -Y, up is Z."""

import itertools
from functools import lru_cache
from math import cos, dist, pi, sin, tau
from pathlib import Path

import bpy
import numpy as np
from mathutils import Euler, Matrix, Vector


def basis(direction):
    z = Vector(direction).normalized()
    ref = (0, 0, 1) if abs(z.z) < 0.96 else (0, 1, 0)
    x = Vector(ref).cross(z).normalized()
    return x, z.cross(x), z


def spin(v, angle):
    x, y, z = v
    c, s = cos(angle), sin(angle)
    return (c * x - s * y, s * x + c * y, z)


def frame(position, rotation=(0, 0, 0)):
    if isinstance(rotation, (float, int)):
        rotation = (0, 0, rotation)
    return Matrix.Translation(position) @ Euler(rotation).to_matrix().to_4x4()


@lru_cache(maxsize=512)
def rounded_uv(size, bevel, steps):
    """Unfold the four sides as a continuous band with two attached caps."""
    levels = 2 * steps + 1

    def point(axis, positive, i, j):
        p = [0, 0, 0]
        p[axis] = levels if positive else 0
        p[(axis + 1) % 3], p[(axis + 2) % 3] = i, j
        x, y, z = (
            bevel * k / steps if k <= steps else length - bevel * (levels - k) / steps
            for k, length in zip(p, size)
        )
        w, h, d = size
        if axis == 0:
            return (w + y if positive else 2 * w + 2 * h - y, z)
        if axis == 1:
            return (2 * w + h - x if positive else x, z)
        return (x, d + y if positive else -y)

    result = []
    for axis in range(3):
        for positive in (False, True):
            for i in range(levels):
                for j in range(levels):
                    face = [(i, j), (i + 1, j), (i + 1, j + 1), (i, j + 1)]
                    if not positive:
                        face.reverse()
                    result.extend(point(axis, positive, u, v) for u, v in face)
    return np.asarray(result, dtype=np.float32)


class Mesh:
    def __init__(self, name, *, horizon=False, wind=False, indexed=False, cast=True):
        self.name = name
        self.props = {"horizon": horizon, "wind": wind, "indexed": indexed, "cast": cast}
        self.verts, self.faces, self.slots, self.shade = [], [], [], []
        self.mats = {}
        self.strips = []
        self.panels = []
        self.rounded_normals = {}
        self.transform = Matrix.Identity(4)

    def push(self, verts):
        base = len(self.verts)
        m = self.transform
        self.verts.extend(tuple(m @ Vector(v)) for v in verts)
        return base

    def face(self, mat, indices, smooth=False):
        self.faces.append(tuple(indices))
        self.slots.append(self.mats.setdefault(mat, len(self.mats)))
        self.shade.append(smooth)

    def part(self, mat, verts, faces, smooth=False):
        start = self.push(verts)
        for f in faces:
            self.face(mat, (i + start for i in f), smooth)

    def quad(self, mat, *p):
        self.face(mat, range_from(self.push(p), 4))

    def box(self, mat, center, size, bevel=0, steps=1, rotation=0):
        """Rounded panels use real quarter cylinder edges and spherical corners."""
        half = [v * 0.5 for v in size]
        m = frame(center, rotation)
        b = min(bevel, min(half) * 0.94)
        if b <= 0:
            x, y, z = half
            points = [(-x, -y), (x, -y), (x, y), (-x, y)]
            self.part(
                mat,
                [m @ Vector((u, v, w)) for w in (-z, z) for u, v in points],
                [(3, 2, 1, 0), (4, 5, 6, 7), (0, 1, 5, 4), (1, 2, 6, 5), (2, 3, 7, 6), (3, 0, 4, 7)],
            )
            return
        inner = [v - b for v in half]
        levels = 2 * steps + 1
        indices = {}
        world = self.transform @ m
        normal = world.to_3x3().inverted_safe().transposed()
        self.panels.append((len(self.faces), tuple(size), b, steps, world.translation.xy[:]))

        def corner(ijk):
            k = tuple(ijk)
            if k in indices:
                return indices[k]
            signs = [-1 if i <= steps else 1 for i in k]
            d = Vector(tuple((i - steps if i <= steps else i - steps - 1) for i in k)).normalized()
            v = Vector(tuple(signs[a] * inner[a] for a in range(3))) + b * d
            index = len(self.verts)
            indices[k] = index
            self.rounded_normals[index] = tuple((normal @ d).normalized())
            self.verts.append(tuple(world @ v))
            return index

        for axis in range(3):
            for positive in [False, True]:
                rows = []
                for i in range(levels + 1):
                    row = []
                    for j in range(levels + 1):
                        p = [0, 0, 0]
                        p[axis] = levels if positive else 0
                        p[(axis + 1) % 3], p[(axis + 2) % 3] = i, j
                        row.append(corner(p))
                    rows.append(row)
                for i in range(levels):
                    for j in range(levels):
                        f = (rows[i][j], rows[i + 1][j], rows[i + 1][j + 1], rows[i][j + 1])
                        self.face(mat, f if positive else f[::-1], True)

    def profile(self, mat, start, axis, rings, n=16, cap=True, phase=0, smooth=True):
        """Surface of revolution from a list of (height, radius) samples."""
        x, y, z = basis(axis)
        c = Vector(start)
        circle = [x * cos(phase + tau * i / n) + y * sin(phase + tau * i / n) for i in range(n)]
        base = self.push(c + h * z + r * d for h, r in rings for d in circle)
        self.strips.append(
            (
                len(self.faces),
                n,
                tau * max(r for _, r in rings),
                [dist(a, b) for a, b in itertools.pairwise(rings)],
            )
        )
        for j in range(len(rings) - 1):
            a = base + n * j
            for i in range(n):
                u, v = a + i, a + (i + 1) % n
                self.face(mat, (u, v, v + n, u + n), smooth)
        if cap:
            self.face(mat, reversed(range_from(base, n)))
            self.face(mat, range_from(base + (len(rings) - 1) * n, n))

    def rod(self, mat, a, b, r, n=12, top=None, cap=True):
        delta = Vector(b) - Vector(a)
        if delta.length < 1e-6:
            return
        self.profile(mat, a, delta, [(0, r), (delta.length, top if top is not None else r)], n, cap)

    def beam(self, mat, a, b, w, h=None, bevel=0, steps=1):
        d = Vector(b) - Vector(a)
        if d.length < 1e-6:
            return
        old = self.transform
        self.transform = (
            old
            @ Matrix.Translation((Vector(b) + Vector(a)) * 0.5)
            @ Matrix(basis(d)).transposed().to_4x4()
        )
        self.box(mat, (0, 0, 0), (w, h or w, d.length), bevel, steps)
        self.transform = old

    def tube(self, mat, path, r, n=10, closed=False, caps=False):
        """Parallel transport keeps the cross section continuous around bends."""
        path = [Vector(v) for v in path]
        count = len(path)
        start = len(self.verts)
        last = None
        for j, p in enumerate(path):
            p0 = path[j - 1] if closed or j else p
            p1 = path[(j + 1) % count] if closed or j + 1 < count else p
            z = (p1 - p0).normalized()
            x = basis(z)[0] if last is None else (last - z * last.dot(z)).normalized()
            y = z.cross(x)
            last = x
            width = r[j] if isinstance(r, (list, tuple)) else r
            self.push(p + width * (x * cos(tau * i / n) + y * sin(tau * i / n)) for i in range(n))
        perimeter = tau * (max(r) if isinstance(r, (list, tuple)) else r)
        steps = [dist(a, b) for a, b in itertools.pairwise(path)]
        if closed:
            steps.append(dist(path[-1], path[0]))
        self.strips.append((len(self.faces), n, perimeter, steps))
        for j in range(count if closed else count - 1):
            a, b = start + j * n, start + ((j + 1) % count) * n
            for i in range(n):
                k = (i + 1) % n
                self.face(mat, (a + i, a + k, b + k, b + i), True)
        if caps and not closed:
            self.face(mat, reversed(range_from(start, n)))
            self.face(mat, range_from(start + (count - 1) * n, n))

    def hoop(self, mat, c, axis, major, r, n=32, sides=8):
        x, y, _ = basis(axis)
        path = [Vector(c) + major * (x * cos(tau * i / n) + y * sin(tau * i / n)) for i in range(n)]
        self.tube(mat, path, r, sides, True)

    def ball(self, mat, c, radii, n=20, bands=12, rotation=0):
        if isinstance(radii, (float, int)):
            radii = (radii,) * 3
        m = frame(c, rotation) @ Matrix.Diagonal((*radii, 1))
        base = self.push(
            m
            @ Vector(
                (
                    cos(tau * i / n) * sin(pi * j / bands),
                    sin(tau * i / n) * sin(pi * j / bands),
                    -cos(pi * j / bands),
                )
            )
            for j in range(1, bands)
            for i in range(n)
        )
        pole = self.push([m @ Vector((0, 0, -1)), m @ Vector((0, 0, 1))])
        for i in range(n):
            k = (i + 1) % n
            self.face(mat, (base + k, base + i, pole), True)
            for j in range(bands - 2):
                a = base + j * n
                self.face(mat, (a + i, a + k, a + k + n, a + i + n), True)
            a = base + (bands - 2) * n
            self.face(mat, (a + i, a + k, pole + 1), True)

    def text(self, mat, value, pos, width, height, *, depth=0.012, yaw=0, font="bold"):
        """Convert a Blender font curve to actual triangles, in the XZ plane."""
        verts, faces, sx, sy = glyphs(value, font, depth)
        scale = min(width / sx, height / sy)
        m = frame(pos, yaw)
        self.part(mat, (m @ Vector((x * scale, -z, y * scale)) for x, y, z in verts), faces)

    def finish(self, collection, materials):
        mesh = bpy.data.meshes.new(self.name)
        mesh.from_pydata(self.verts, [], self.faces)
        for name in self.mats:
            mesh.materials.append(materials[name])
        if mesh.validate(clean_customdata=False):
            print("Validated topology", self.name)
        if len(self.faces) != len(mesh.polygons):
            raise ValueError(self.name + " contains degenerate faces")
        mesh.polygons.foreach_set("material_index", np.array(self.slots, dtype=np.int32))
        mesh.polygons.foreach_set("use_smooth", np.array(self.shade, dtype=np.bool_))
        mesh.update()
        if self.rounded_normals:
            # Exact fillet normals keep the centers of long panels flat. A zero
            # entry preserves Blender's calculated normal on every other shape.
            custom = np.zeros((len(self.verts), 3), dtype=np.float32)
            custom[list(self.rounded_normals)] = list(self.rounded_normals.values())
            mesh.normals_split_custom_set_from_vertices(custom)
        uv = mesh.uv_layers.new(name="Surface")
        # Meter-scale planar UVs with the dominant axis chosen per face.
        loops = np.empty(len(mesh.loops), dtype=np.int32)
        mesh.loops.foreach_get("vertex_index", loops)
        xyz = np.asarray(self.verts, dtype=np.float32)[loops]
        normals = np.empty((len(mesh.polygons), 3), dtype=np.float32)
        mesh.polygons.foreach_get("normal", normals.ravel())
        counts = np.fromiter((len(f) for f in self.faces), dtype=np.int32)
        axes = np.repeat(np.abs(normals).argmax(axis=1), counts)
        tile = np.array([materials[k].get("tile_m", 3.0) for k in self.mats], dtype=np.float32)
        pitch = np.repeat(tile[self.slots], counts)
        texcoords = np.column_stack(
            (
                np.where(axes == 0, xyz[:, 1], xyz[:, 0]) / pitch,
                np.where(axes == 2, xyz[:, 1], xyz[:, 2]) / pitch,
            )
        )
        # Keep a single seam on a curved duct. Projecting each quad separately splits
        # vertices along every change of major axis, which also pins those edges in QEM.
        starts = counts.cumsum() - counts
        uses_uv = np.array(["tile_m" in materials[k] or k == "Lagoon" for k in self.mats])
        for first, n, perimeter, steps in self.strips:
            if not uses_uv[self.slots[first]]:
                continue
            offset = starts[first]
            chart = texcoords[offset : offset + 4 * n * len(steps)].reshape(len(steps), n, 4, 2)
            scale = pitch[offset]
            u = np.linspace(0, perimeter / scale, n + 1, dtype=np.float32)
            v = np.cumsum([0.0, *steps], dtype=np.float32) / scale
            chart[:, :, 0, 0] = chart[:, :, 3, 0] = u[:-1]
            chart[:, :, 1, 0] = chart[:, :, 2, 0] = u[1:]
            chart[:, :, :2, 1] = v[:-1, None, None]
            chart[:, :, 2:, 1] = v[1:, None, None]
        for first, size, bevel, steps, origin in self.panels:
            if uses_uv[self.slots[first]]:
                start = starts[first]
                chart = rounded_uv(size, bevel, steps)
                texcoords[start : start + len(chart)] = (chart + origin) / pitch[start]
        # Pure constant surfaces do not sample textures. A dummy seam here
        # would still duplicate positions, normals and skin weights in glTF.
        if not self.props["wind"]:
            texcoords[~np.repeat(uses_uv[self.slots], counts)] = 0
        uv.data.foreach_set("uv", np.ascontiguousarray(texcoords, dtype=np.float32).ravel())
        mesh.update()
        obj = bpy.data.objects.new(self.name, mesh)
        for key, value in self.props.items():
            obj[key] = value
        collection.objects.link(obj)
        return obj


def range_from(offset, length):
    return range(offset, offset + length)


_text_cache = {}
_fonts = {}


def glyphs(value, kind, depth):
    key = (value, kind, depth)
    if key in _text_cache:
        return _text_cache[key]
    if kind not in _fonts:
        candidates = {
            "bold": [
                "C:/Windows/Fonts/arialbd.ttf",
                "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf",
            ],
            "mono": [
                "C:/Windows/Fonts/consolab.ttf",
                "/usr/share/fonts/truetype/dejavu/DejaVuSansMono-Bold.ttf",
            ],
            "han": [
                "C:/Windows/Fonts/Dengb.ttf",
                "C:/Windows/Fonts/simhei.ttf",
                "/usr/share/fonts/opentype/noto/NotoSansCJK-Bold.ttc",
            ],
        }
        path = next((p for p in candidates[kind] if Path(p).is_file()), None)
        if not path:
            raise FileNotFoundError("No font available for " + kind)
        _fonts[kind] = bpy.data.fonts.load(path)
    curve = bpy.data.curves.new("Lettering", type="FONT")
    curve.font = _fonts[kind]
    curve.body = value
    curve.align_x = "CENTER"
    curve.align_y = "CENTER"
    curve.resolution_u = 4
    curve.extrude = depth * 0.5
    obj = bpy.data.objects.new("Lettering", curve)
    bpy.context.scene.collection.objects.link(obj)
    dg = bpy.context.evaluated_depsgraph_get()
    tmp = obj.evaluated_get(dg)
    mesh = tmp.to_mesh()
    verts = np.array([v.co[:] for v in mesh.vertices])
    if not len(verts):
        raise ValueError("Empty lettering " + value)
    low, high = verts.min(axis=0), verts.max(axis=0)
    faces = [p.vertices[:] for p in mesh.polygons]
    out = ((verts - (low + high) * 0.5).tolist(), faces, high[0] - low[0], high[1] - low[1])
    tmp.to_mesh_clear()
    bpy.data.objects.remove(obj, do_unlink=True)
    bpy.data.curves.remove(curve)
    _text_cache[key] = out
    return out
