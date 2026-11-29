import bpy
import os
import struct
import sys
import numpy as np

out_path = sys.argv[-1]

# Collect all armature bone custom shapes so rig widgets (wdg_*, WGT_*) are never exported
widget_objs = set()
for obj in bpy.data.objects:
    if obj.type == "ARMATURE" and obj.pose:
        for pb in obj.pose.bones:
            if pb.custom_shape:
                widget_objs.add(pb.custom_shape.name)

depsgraph = bpy.context.evaluated_depsgraph_get()


def find_image_node(sock, visited=None):
    if visited is None:
        visited = set()
    if not sock or not sock.is_linked:
        return None
    node = sock.links[0].from_node
    if node in visited:
        return None
    visited.add(node)
    if node.type == "TEX_IMAGE" and node.image:
        return node
    # Traverse Mix, Reroute, Hue/Sat, ColorRamp, BrightContrast, Gamma, etc.
    for inp in node.inputs:
        if inp.is_linked:
            found = find_image_node(inp, visited)
            if found:
                return found
    return None


def find_uv_map_name(tex_node, visited=None):
    if visited is None:
        visited = set()
    if not tex_node:
        return None
    vec_sock = tex_node.inputs.get("Vector")
    if not vec_sock or not vec_sock.is_linked:
        return None
    node = vec_sock.links[0].from_node
    if node in visited:
        return None
    visited.add(node)
    if node.type == "UVMAP" and node.uv_map:
        return node.uv_map
    for inp in node.inputs:
        if inp.is_linked:
            res = find_uv_map_name(inp.links[0].from_node, visited)
            if res:
                return res
    return None


def extract_material(mat):
    base_color = [0.82, 0.85, 0.90, 1.0]
    roughness = 0.48
    metallic = 0.0
    img = None
    uv_name = None

    if mat and mat.use_nodes and mat.node_tree:
        bsdf = None
        for n in mat.node_tree.nodes:
            if n.type == "BSDF_PRINCIPLED":
                bsdf = n
                break
        if bsdf is None:
            for n in mat.node_tree.nodes:
                if n.type in ("BSDF_DIFFUSE", "EMISSION"):
                    bsdf = n
                    break
        if bsdf:
            bc_sock = bsdf.inputs.get("Base Color") or bsdf.inputs.get("Color")
            if bc_sock:
                if bc_sock.is_linked:
                    tex_node = find_image_node(bc_sock)
                    if tex_node:
                        img = tex_node.image
                        uv_name = find_uv_map_name(tex_node)
                        base_color = [1.0, 1.0, 1.0, 1.0]
                else:
                    c = bc_sock.default_value
                    base_color = [float(c[0]), float(c[1]), float(c[2]), float(c[3])]
            r_sock = bsdf.inputs.get("Roughness")
            if r_sock and not r_sock.is_linked:
                roughness = float(r_sock.default_value)
            m_sock = bsdf.inputs.get("Metallic")
            if m_sock and not m_sock.is_linked:
                metallic = float(m_sock.default_value)
    elif mat:
        c = mat.diffuse_color
        base_color = [float(c[0]), float(c[1]), float(c[2]), float(c[3])]
        roughness = float(mat.roughness)
        metallic = float(mat.metallic)

    return base_color, roughness, metallic, img, uv_name


def extract_image_payload(img):
    """Returns (kind, w, h, bytes): kind=1 encoded PNG/JPEG, kind=0 raw RGBA8."""
    # Fast path 1: packed PNG/JPEG/WebP bytes straight from .blend (0.001s!)
    if img.packed_file is not None:
        raw = bytes(img.packed_file.data)
        if raw[:8] == b"\x89PNG\r\n\x1a\n" or raw[:3] == b"\xff\xd8\xff":
            return 1, 0, 0, raw

    # Fast path 2: external PNG/JPEG file on disk
    if img.filepath:
        abspath = bpy.path.abspath(img.filepath)
        if os.path.isfile(abspath):
            try:
                with open(abspath, "rb") as tf:
                    raw = tf.read()
                if raw[:8] == b"\x89PNG\r\n\x1a\n" or raw[:3] == b"\xff\xd8\xff":
                    return 1, 0, 0, raw
            except Exception:
                pass

    # Fallback: read evaluated pixels via numpy (handles EXR, TGA, generated, etc.)
    try:
        w, h = img.size[0], img.size[1]
        if w <= 0 or h <= 0:
            return 0, 0, 0, b""
        arr = np.empty(w * h * 4, dtype=np.float32)
        img.pixels.foreach_get(arr)
        arr = arr.reshape((h, w, 4))[::-1, :, :]
        step = max(1, max(w, h) // 1024)
        if step > 1:
            arr = arr[::step, ::step, :]
            h, w = arr.shape[0], arr.shape[1]
        if img.is_float or img.depth > 32:
            rgb = np.clip(arr[:, :, :3], 0.0, 1.0)
            srgb = np.where(rgb <= 0.0031308, rgb * 12.92, 1.055 * np.power(rgb, 1.0 / 2.4) - 0.055)
            out = np.empty((h, w, 4), dtype=np.uint8)
            out[:, :, :3] = np.clip(srgb * 255.0 + 0.5, 0, 255).astype(np.uint8)
            out[:, :, 3] = np.clip(arr[:, :, 3] * 255.0 + 0.5, 0, 255).astype(np.uint8)
        else:
            out = np.clip(arr * 255.0 + 0.5, 0, 255).astype(np.uint8)
        return 0, w, h, out.tobytes()
    except Exception:
        return 0, 0, 0, b""


tex_map = {}
textures = []   # (kind, w, h, bytes)
mat_map = {}
materials = []  # (base_color[4], roughness, metallic, tex_idx, uv_name)


def get_mat_idx(mat):
    key = mat.name if mat else "__default__"
    if key in mat_map:
        return mat_map[key]
    bc, rough, metal, img, uv_name = extract_material(mat)
    tex_idx = -1
    if img is not None:
        if img.name in tex_map:
            tex_idx = tex_map[img.name]
        else:
            kind, w, h, data = extract_image_payload(img)
            if len(data) > 0:
                tex_idx = len(textures)
                textures.append((kind, w, h, data))
                tex_map[img.name] = tex_idx
    idx = len(materials)
    materials.append((bc, rough, metal, tex_idx, uv_name))
    mat_map[key] = idx
    return idx


# Blender Z-up -> Y-up
z_to_y = np.array([[1.0, 0.0, 0.0], [0.0, 0.0, 1.0], [0.0, -1.0, 0.0]], dtype=np.float32)

mat_verts = {}


def collect_objects(objs, check_visibility=True):
    for obj in objs:
        if obj.type not in ("MESH", "CURVE", "SURFACE", "FONT", "META"):
            continue
        lname = obj.name.lower()
        if obj.name in widget_objs or lname.startswith(("wdg_", "wgt_", "hlp_", "cs_")):
            continue
        if check_visibility and (not obj.visible_get() or obj.hide_render):
            continue

        eval_obj = obj.evaluated_get(depsgraph)
        try:
            mesh = eval_obj.to_mesh(preserve_all_data_layers=True, depsgraph=depsgraph)
        except Exception:
            continue
        if not mesh or len(mesh.polygons) == 0:
            eval_obj.to_mesh_clear()
            continue

        mesh.calc_loop_triangles()
        n_tris = len(mesh.loop_triangles)
        if n_tris == 0:
            eval_obj.to_mesh_clear()
            continue

        n_verts = len(mesh.vertices)
        n_loops = len(mesh.loops)

        v_co = np.empty(n_verts * 3, dtype=np.float32)
        mesh.vertices.foreach_get("co", v_co)
        v_co = v_co.reshape((n_verts, 3))

        mw = np.array(eval_obj.matrix_world, dtype=np.float32)
        rot3 = mw[:3, :3]
        trans = mw[:3, 3]
        v_world = (v_co @ rot3.T + trans) @ z_to_y.T

        loop_vi = np.empty(n_loops, dtype=np.int32)
        mesh.loops.foreach_get("vertex_index", loop_vi)

        loop_norm = np.empty(n_loops * 3, dtype=np.float32)
        mesh.corner_normals.foreach_get("vector", loop_norm)
        loop_norm = loop_norm.reshape((n_loops, 3))
        try:
            norm_mat = np.linalg.inv(rot3).T
        except np.linalg.LinAlgError:
            norm_mat = rot3
        loop_norm = (loop_norm @ norm_mat.T) @ z_to_y.T
        nlen = np.linalg.norm(loop_norm, axis=1, keepdims=True)
        loop_norm = np.where(
            nlen > 1e-6,
            loop_norm / np.maximum(nlen, 1e-6),
            np.array([0.0, 1.0, 0.0], dtype=np.float32),
        )

        # Default active_render UV layer
        default_uv = None
        for ul in mesh.uv_layers:
            if ul.active_render:
                default_uv = ul
                break
        if default_uv is None and len(mesh.uv_layers) > 0:
            default_uv = mesh.uv_layers.active or mesh.uv_layers[0]

        uv_arrays = {}

        def get_uv_array(uv_name):
            layer = mesh.uv_layers.get(uv_name) if uv_name else default_uv
            if layer is None:
                layer = default_uv
            if layer is None:
                return None
            if layer.name not in uv_arrays:
                arr = np.empty(n_loops * 2, dtype=np.float32)
                layer.data.foreach_get("uv", arr)
                arr = arr.reshape((n_loops, 2))
                arr[:, 1] = 1.0 - arr[:, 1]
                uv_arrays[layer.name] = arr
            return uv_arrays[layer.name]

        tri_loops = np.empty(n_tris * 3, dtype=np.int32)
        mesh.loop_triangles.foreach_get("loops", tri_loops)
        tri_loops = tri_loops.reshape((n_tris, 3))

        tri_mats = np.empty(n_tris, dtype=np.int32)
        mesh.loop_triangles.foreach_get("material_index", tri_mats)

        obj_mats = list(mesh.materials)
        for local_mi in np.unique(tri_mats):
            mat = obj_mats[local_mi] if 0 <= local_mi < len(obj_mats) else None
            global_mi = get_mat_idx(mat)
            uv_name = materials[global_mi][4]
            loop_uv = get_uv_array(uv_name)

            sel = tri_loops[tri_mats == local_mi].ravel()
            vis = loop_vi[sel]
            block = np.empty((len(sel), 8), dtype=np.float32)
            block[:, 0:3] = v_world[vis]
            block[:, 3:6] = loop_norm[sel]
            if loop_uv is not None:
                block[:, 6:8] = loop_uv[sel]
            else:
                block[:, 6:8] = 0.0
            mat_verts.setdefault(global_mi, []).append(block)

        eval_obj.to_mesh_clear()


collect_objects(bpy.context.view_layer.objects, check_visibility=True)
if not mat_verts:
    # Fallback for library/asset .blend files where meshes aren't linked to active view layer
    collect_objects(bpy.data.objects, check_visibility=False)

with open(out_path, "wb") as f:
    f.write(b"OBQ2")
    f.write(struct.pack("<III", len(textures), len(materials), len(mat_verts)))
    for kind, w, h, data in textures:
        f.write(struct.pack("<IIII", kind, w, h, len(data)))
        f.write(data)
    for bc, rough, metal, tex_idx, _ in materials:
        f.write(struct.pack("<6fi", bc[0], bc[1], bc[2], bc[3], rough, metal, tex_idx))
    for mi, blocks in mat_verts.items():
        merged = np.concatenate(blocks, axis=0)
        f.write(struct.pack("<II", mi, len(merged)))
        f.write(merged.tobytes())
