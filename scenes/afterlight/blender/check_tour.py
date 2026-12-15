"""Run with blender -b Afterlight.blend -P check_tour.py to check the moving lens."""

import argparse
import json
import sys
from functools import cache
from pathlib import Path

import bmesh
import bpy
import numpy as np
from mathutils import Matrix, Vector
from mathutils.bvhtree import BVHTree


@cache
def surface(mesh):
    bm = bmesh.new()
    bm.from_mesh(mesh)
    result = BVHTree.FromBMesh(bm)
    bm.free()
    return result


def placements(collection, parent):
    for obj in collection.all_objects:
        pose = parent @ obj.matrix_basis
        if obj.instance_collection:
            yield from placements(obj.instance_collection, pose)
        elif obj.type == "MESH":
            yield obj, pose


def courier_clearance(routes, track, padding, seconds):
    # Sweep an envelope along the full route, irrespective of animation phase
    # and current simulation residency. Coordinates are Blender Z-up.
    starts = np.array([row["a"] for row in routes])
    ends = np.array([row["b"] for row in routes])
    reach = padding.max() + 3.0
    lo, hi = track.min(axis=0) - reach, track.max(axis=0) + reach
    best = (float("inf"), 0.0, 0)
    for i, (a, b) in enumerate(zip(starts, ends)):
        if (np.maximum(a, b) < lo).any() or (np.minimum(a, b) > hi).any():
            continue
        axis = b - a
        t = np.clip((track - a) @ axis / (axis @ axis), 0, 1)
        delta = track - a - np.outer(t, axis)
        delta[:, 2] -= np.clip(delta[:, 2], 0.0, 1.65)
        gap = np.linalg.norm(delta, axis=1) - padding - 0.47
        k = int(gap.argmin())
        best = min(best, (gap[k], seconds[k], i))
    return best


def main():
    scene = bpy.context.scene
    camera = scene.camera
    if not camera:
        raise ValueError("Open the authored .blend first")
    parser = argparse.ArgumentParser()
    parser.add_argument("--camera", type=Path)
    parser.add_argument("--geometry-only", action="store_true")
    args = parser.parse_args(sys.argv[sys.argv.index("--") + 1 :] if "--" in sys.argv else [])
    if args.camera:
        sys.path.insert(0, str(Path(__file__).resolve().parent))
        import tour

        tour.camera(scene, camera, json.loads(args.camera.read_text(encoding="utf8")))
    action = camera.animation_data.action
    curves = [action.fcurve_ensure_for_datablock(camera, "location", index=i) for i in range(3)]
    fps = scene.render.fps
    frames = np.arange(scene.frame_start, scene.frame_end + 1.001, 0.25)
    track = np.array([[c.evaluate(t) for c in curves] for t in frames])
    seconds = (frames - 1) / fps
    # Test a swept camera, including the hidden sectors. Sample four times
    # per frame and expand by half the travel distance to cover the gaps.
    padding = np.linalg.norm(np.diff(track, axis=0), axis=1)
    padding = 0.5 * np.maximum(np.r_[padding, 0], np.r_[0, padding])
    limit = max(0.25, camera.data.clip_start * 2)
    search = padding + max(1.0, limit)
    nearest = {}

    def inspect(obj, mat, path):
        corners = np.array([mat @ Vector(v) for v in obj.bound_box])
        low, high = corners.min(axis=0), corners.max(axis=0)
        mask = (path[:, 0] >= low[0] - search) & (path[:, 0] <= high[0] + search)
        if not mask.any():
            return
        for i in [1, 2]:
            mask &= (path[:, i] >= low[i] - search) & (path[:, i] <= high[i] + search)
        if not mask.any():
            return
        inv = mat.inverted()
        min_scale = min(mat.to_scale())
        tree = surface(obj.data)
        for k in np.flatnonzero(mask):
            # Conservative lower bound for the nonuniformly scaled meshes.
            _, _, _, local = tree.find_nearest(inv @ Vector(path[k]), float(search[k] / min_scale))
            if local is not None:
                d = local * min_scale - padding[k]
                nearest[obj.name] = min(nearest.get(obj.name, (1.0, 0.0)), (d, seconds[k]))

    city = bpy.data.collections["03   AFTERLIGHT"]
    routes = json.loads(city["delivery_routes"])
    if routes and not args.geometry_only:
        dist, t, index = courier_clearance(routes, track, padding, seconds)
        print(f"Camera against {len(routes)} swept courier routes: {dist:.3f} m at {t:.3f}s (#{index})")
        nearest[f"Pico route {index}"] = (dist, t)
    for model, pose in placements(city, Matrix.Identity(4)):
        inspect(model, pose, track)
    for train in bpy.data.collections["04   IN SERVICE"].objects:
        path = track.copy()
        curve = train.animation_data.action.fcurve_ensure_for_datablock(train, "location", index=0)
        path[:, 0] -= np.array([curve.evaluate(t) for t in frames])
        path[:, 1:] -= np.array(train.matrix_basis.translation[1:])
        for model, pose in placements(train.instance_collection, Matrix.Identity(4)):
            inspect(model, pose, path)
    print(f"Camera clearance over {len(frames)} samples (metres, static foliage)")
    for name, (dist, t) in sorted(nearest.items(), key=lambda p: p[1])[:15]:
        print(f"{dist:7.3f}   {t:7.3f}s   {name}")
    if any(dist < limit for dist, _ in nearest.values()):
        raise ValueError(f"Camera clearance below {limit:.3f} m")


if __name__ == "__main__":
    main()
