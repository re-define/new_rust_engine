"""Meter-scale 3D mesh builder for Kovir (Blender coordinates: +Z up, -Y front)."""

import itertools
from math import cos, dist, pi, sin, tau

import bpy
import numpy as np
from mathutils import Euler, Matrix, Vector


def basis(direction):
    z = Vector(direction).normalized()
    ref = (0, 0, 1) if abs(z.z) < 0.96 else (0, 1, 0)
    x = Vector(ref).cross(z).normalized()
    return x, z.cross(x), z


def frame(position, rotation=(0, 0, 0)):
    if isinstance(rotation, (float, int)):
        rotation = (0, 0, rotation)
    return Matrix.Translation(position) @ Euler(rotation).to_matrix().to_4x4()


class Mesh:
    def __init__(
        self,
        name,
        *,
        horizon=False,
        wind=False,
        indexed=False,
        cast=True,
        voxel_surfaces=None,
    ):
        self.name = name
        self.props = {
            "horizon": horizon,
            "wind": wind,
            "indexed": indexed,
            "cast": cast,
        }
        if voxel_surfaces:
            self.props["voxel_surfaces"] = list(voxel_surfaces)
        self.verts, self.faces, self.slots, self.shade = [], [], [], []
        self.mats = {}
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

    def quad(self, mat, *p, smooth=False):
        start = self.push(p)
        self.face(mat, (start, start + 1, start + 2, start + 3), smooth)

    def box(self, mat, center, size, rotation=0):
        hx, hy, hz = (v * 0.5 for v in size)
        m = frame(center, rotation)
        pts = [(-hx, -hy), (hx, -hy), (hx, hy), (-hx, hy)]
        self.part(
            mat,
            [m @ Vector((u, v, w)) for w in (-hz, hz) for u, v in pts],
            [
                (3, 2, 1, 0),
                (4, 5, 6, 7),
                (0, 1, 5, 4),
                (1, 2, 6, 5),
                (2, 3, 7, 6),
                (3, 0, 4, 7),
            ],
        )

    def prism_roof(self, mat, center, width, length, height, rotation=0):
        """Triangular gable roof prism centered in XY, base at center.z."""
        hx, hy = width * 0.5, length * 0.5
        m = frame(center, rotation)
        verts = [
            m @ Vector((-hx, -hy, 0)),
            m @ Vector((hx, -hy, 0)),
            m @ Vector((0, -hy, height)),
            m @ Vector((-hx, hy, 0)),
            m @ Vector((hx, hy, 0)),
            m @ Vector((0, hy, height)),
        ]
        faces = [
            (0, 1, 2),
            (5, 4, 3),
            (0, 3, 5, 2),
            (1, 2, 5, 4),
            (0, 1, 4, 3),
        ]
        self.part(mat, verts, faces, smooth=False)

    def profile(self, mat, start, axis, rings, n=16, cap=True, phase=0, smooth=True):
        x, y, z = basis(axis)
        c = Vector(start)
        circle = [x * cos(phase + tau * i / n) + y * sin(phase + tau * i / n) for i in range(n)]
        base = self.push(c + h * z + r * d for h, r in rings for d in circle)
        for j in range(len(rings) - 1):
            a = base + n * j
            for i in range(n):
                k = (i + 1) % n
                self.face(mat, (a + i, a + k, a + n + k, a + n + i), smooth)
        if cap:
            if rings[0][1] > 1e-5:
                self.face(mat, range(base + n - 1, base - 1, -1), False)
            if rings[-1][1] > 1e-5:
                top = base + n * (len(rings) - 1)
                self.face(mat, range(top, top + n), False)

    def rod(self, mat, a, b, r0, sides=12, r1=None, cap=True, smooth=True):
        r1 = r0 if r1 is None else r1
        va, vb = Vector(a), Vector(b)
        length = (vb - va).length
        if length < 1e-5:
            return
        self.profile(mat, va, vb - va, [(0.0, r0), (length, r1)], sides, cap=cap, smooth=smooth)

    def tube(self, mat, points, radii, sides=12, caps=False, smooth=True):
        pts = [Vector(p) for p in points]
        if isinstance(radii, (int, float)):
            radii = [float(radii)] * len(pts)
        n = len(pts)
        if n < 2:
            return
        t0 = (pts[1] - pts[0]).normalized()
        rx, ry, _ = basis(t0)
        rings_verts = []
        for idx, (p, rad) in enumerate(zip(pts, radii)):
            if idx == 0:
                t = (pts[1] - pts[0]).normalized()
            elif idx == n - 1:
                t = (pts[-1] - pts[-2]).normalized()
            else:
                t = (pts[idx + 1] - pts[idx - 1]).normalized()
            if t.length_squared < 1e-8:
                t = t0
            # Parallel transport frame to avoid twist discontinuities.
            rx = (rx - t * rx.dot(t))
            if rx.length_squared < 1e-8:
                rx, ry, _ = basis(t)
            else:
                rx.normalize()
                ry = t.cross(rx).normalized()
            for i in range(sides):
                ang = tau * i / sides
                rings_verts.append(p + (rx * cos(ang) + ry * sin(ang)) * rad)
        base = self.push(rings_verts)
        for j in range(n - 1):
            a = base + j * sides
            for i in range(sides):
                k = (i + 1) % sides
                self.face(mat, (a + i, a + k, a + sides + k, a + sides + i), smooth)
        if caps:
            if radii[0] > 1e-5:
                self.face(mat, range(base + sides - 1, base - 1, -1), False)
            if radii[-1] > 1e-5:
                top = base + sides * (n - 1)
                self.face(mat, range(top, top + sides), False)

    def ball(self, mat, center, radii, u_segs=16, v_segs=10, rotation=0, smooth=True):
        rx, ry, rz = (radii,) * 3 if isinstance(radii, (int, float)) else radii
        m = frame(center, rotation)
        verts = [m @ Vector((0, 0, -rz))]
        for iv in range(1, v_segs):
            phi = -pi * 0.5 + pi * iv / v_segs
            cp, sp = cos(phi), sin(phi)
            for iu in range(u_segs):
                th = tau * iu / u_segs
                verts.append(m @ Vector((rx * cp * cos(th), ry * cp * sin(th), rz * sp)))
        verts.append(m @ Vector((0, 0, rz)))
        base = self.push(verts)
        top = base + len(verts) - 1
        for iu in range(u_segs):
            nxt = (iu + 1) % u_segs
            self.face(mat, (base, base + 1 + nxt, base + 1 + iu), smooth)
        for iv in range(v_segs - 2):
            r0 = base + 1 + iv * u_segs
            r1 = r0 + u_segs
            for iu in range(u_segs):
                nxt = (iu + 1) % u_segs
                self.face(mat, (r0 + iu, r0 + nxt, r1 + nxt, r1 + iu), smooth)
        last = base + 1 + (v_segs - 2) * u_segs
        for iu in range(u_segs):
            nxt = (iu + 1) % u_segs
            self.face(mat, (last + iu, last + nxt, top), smooth)

    def displaced_rock(self, mat, center, radii, seed=1, u_segs=18, v_segs=12):
        rx, ry, rz = radii
        cx, cy, cz = center
        verts = []

        def warp(nx, ny, nz):
            # Multi-frequency deterministic craggy basalt displacement.
            n1 = sin(nx * 3.1 + seed * 1.7) * cos(ny * 2.9 - seed * 0.9) * sin(nz * 2.7 + seed * 0.5)
            n2 = cos(nx * 6.3 - ny * 4.7 + seed * 2.3) * sin(nz * 5.9 + nx * 3.7)
            n3 = sin((nx + ny + nz) * 9.5 + seed * 4.1)
            f = 1.0 + 0.24 * n1 + 0.11 * n2 + 0.045 * n3
            # Slightly flatten underside so rocks seat firmly on terrain.
            z_scale = 0.72 if nz < 0 else 1.05
            return (cx + rx * nx * f, cy + ry * ny * f, cz + rz * nz * f * z_scale)

        verts.append(warp(0, 0, -1))
        for iv in range(1, v_segs):
            phi = -pi * 0.5 + pi * iv / v_segs
            cp, sp = cos(phi), sin(phi)
            for iu in range(u_segs):
                th = tau * iu / u_segs
                verts.append(warp(cp * cos(th), cp * sin(th), sp))
        verts.append(warp(0, 0, 1))
        base = self.push(verts)
        top = base + len(verts) - 1
        for iu in range(u_segs):
            nxt = (iu + 1) % u_segs
            self.face(mat, (base, base + 1 + nxt, base + 1 + iu), True)
        for iv in range(v_segs - 2):
            r0 = base + 1 + iv * u_segs
            r1 = r0 + u_segs
            for iu in range(u_segs):
                nxt = (iu + 1) % u_segs
                self.face(mat, (r0 + iu, r0 + nxt, r1 + nxt, r1 + iu), True)
        last = base + 1 + (v_segs - 2) * u_segs
        for iu in range(u_segs):
            nxt = (iu + 1) % u_segs
            self.face(mat, (last + iu, last + nxt, top), True)

    def grid_surface(self, mat, xs, ys, height_fn, smooth=True):
        """Construct a continuous heightmap patch over xs x ys."""
        nx, ny = len(xs), len(ys)
        verts = [(x, y, height_fn(x, y)) for y in ys for x in xs]
        base = self.push(verts)
        for j in range(ny - 1):
            row0 = base + j * nx
            row1 = row0 + nx
            for i in range(nx - 1):
                self.face(mat, (row0 + i, row0 + i + 1, row1 + i + 1, row1 + i), smooth)

    def finish(self, collection, materials):
        mesh = bpy.data.meshes.new(self.name)
        mesh.from_pydata(self.verts, [], self.faces)
        for name in self.mats:
            mesh.materials.append(materials[name])
        mesh.polygons.foreach_set("material_index", self.slots)
        mesh.polygons.foreach_set("use_smooth", self.shade)

        # Box-projected seamless UVs scaled per material's authored tile_m.
        uv_layer = mesh.uv_layers.new(name="UVMap")
        verts_arr = np.empty(len(mesh.vertices) * 3, dtype=np.float32)
        mesh.vertices.foreach_get("co", verts_arr)
        verts_arr = verts_arr.reshape(-1, 3)

        poly_count = len(mesh.polygons)
        normals = np.empty(poly_count * 3, dtype=np.float32)
        mesh.polygons.foreach_get("normal", normals)
        normals = np.abs(normals.reshape(-1, 3))

        scales = np.array(
            [1.0 / max(0.05, float(materials[m].get("tile_m", 1.5))) for m in self.mats],
            dtype=np.float32,
        )
        loop_count = len(mesh.loops)
        loop_verts = np.empty(loop_count, dtype=np.int32)
        mesh.loops.foreach_get("vertex_index", loop_verts)

        poly_starts = np.empty(poly_count, dtype=np.int32)
        poly_totals = np.empty(poly_count, dtype=np.int32)
        mesh.polygons.foreach_get("loop_start", poly_starts)
        mesh.polygons.foreach_get("loop_total", poly_totals)

        poly_ids = np.repeat(np.arange(poly_count, dtype=np.int32), poly_totals)
        slot_ids = np.asarray(self.slots, dtype=np.int32)[poly_ids]
        s = scales[slot_ids]
        p = verts_arr[loop_verts]
        n = normals[poly_ids]

        # Choose dominant axis per polygon for clean non-stretched triplanar-like UVs.
        dom_x = (n[:, 0] >= n[:, 1]) & (n[:, 0] >= n[:, 2])
        dom_y = (~dom_x) & (n[:, 1] >= n[:, 2])
        u = np.where(dom_x, p[:, 1], np.where(dom_y, p[:, 0], p[:, 0])) * s
        v = np.where(dom_x, p[:, 2], np.where(dom_y, p[:, 2], p[:, 1])) * s
        uvs = np.empty(loop_count * 2, dtype=np.float32)
        uvs[0::2] = u
        uvs[1::2] = v
        uv_layer.data.foreach_set("uv", uvs)

        mesh.calc_loop_triangles()
        mesh.update()
        obj = bpy.data.objects.new(self.name, mesh)
        collection.objects.link(obj)
        return obj
