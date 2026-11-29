use glam::{Mat4, Vec3};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

#[repr(C)]
#[derive(Copy, Clone, Debug, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Vertex {
    pub pos: [f32; 3],
    pub normal: [f32; 3],
    pub uv: [f32; 2],
}

pub struct MaterialData {
    pub base_color: [f32; 4],
    pub roughness: f32,
    pub metallic: f32,
    pub texture: Option<(u32, u32, Vec<u8>)>, // RGBA8
}

pub struct MeshPart {
    pub vertices: Vec<Vertex>,
    pub indices: Vec<u32>,
    pub material: MaterialData,
}

pub struct LoadedScene {
    pub parts: Vec<MeshPart>,
    pub target: Vec3,
    pub default_distance: f32,
}

fn cache_dir() -> PathBuf {
    std::env::temp_dir().join("orbiq_cache")
}

fn cached_glb_path(src: &Path) -> Result<PathBuf, String> {
    let dir = cache_dir();
    fs::create_dir_all(&dir).map_err(|e| format!("Failed to create cache dir: {e}"))?;
    let meta = fs::metadata(src).map_err(|e| format!("Cannot read file: {e}"))?;
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let mut hasher = Sha256::new();
    hasher.update(src.to_string_lossy().as_bytes());
    hasher.update(mtime.to_le_bytes());
    hasher.update(meta.len().to_le_bytes());
    let hash = format!("{:x}", hasher.finalize());
    let stem = src.file_stem().and_then(|s| s.to_str()).unwrap_or("model");
    Ok(dir.join(format!("{}_{}.glb", stem, &hash[..16])))
}

fn convert_blend_to_glb(src: &Path) -> Result<PathBuf, String> {
    let out = cached_glb_path(src)?;
    if out.exists() {
        return Ok(out);
    }
    let expr = format!(
        "import bpy; bpy.ops.export_scene.gltf(filepath={:?}, export_format='GLB', export_apply=True)",
        out.to_string_lossy()
    );
    let status = Command::new("blender")
        .args(["--background", &src.to_string_lossy(), "--python-expr", &expr])
        .output()
        .map_err(|_| "Blender is not installed to open .blend files.".to_string())?;
    if !status.status.success() || !out.exists() {
        let err = String::from_utf8_lossy(&status.stderr);
        return Err(format!("Blender conversion failed: {}", err.lines().last().unwrap_or("")));
    }
    Ok(out)
}

fn convert_assimp_to_glb(src: &Path) -> Result<PathBuf, String> {
    let out = cached_glb_path(src)?;
    if out.exists() {
        return Ok(out);
    }
    let status = Command::new("assimp")
        .args(["export", &src.to_string_lossy(), &out.to_string_lossy()])
        .output()
        .map_err(|_| "assimp is not installed to convert this format.".to_string())?;
    if !status.status.success() || !out.exists() {
        let err = String::from_utf8_lossy(&status.stderr);
        return Err(format!("assimp conversion failed: {}", err.lines().last().unwrap_or("")));
    }
    Ok(out)
}

pub fn load_model(path: &Path) -> Result<LoadedScene, String> {
    if !path.is_file() {
        return Err("File not found.".to_string());
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    let mut parts = match ext.as_str() {
        "glb" | "gltf" => load_gltf(path)?,
        "obj" => load_obj(path)?,
        "stl" => load_stl(path)?,
        "blend" => {
            let glb = convert_blend_to_glb(path)?;
            load_gltf(&glb)?
        }
        "fbx" | "dae" | "3ds" | "ply" => {
            let glb = convert_assimp_to_glb(path)?;
            load_gltf(&glb)?
        }
        other => return Err(format!("Unsupported format: .{other}")),
    };

    if parts.is_empty() {
        return Err("No 3D geometry found in file.".to_string());
    }

    normalize_parts(&mut parts);
    Ok(LoadedScene {
        parts,
        target: Vec3::new(0.0, 0.85, 0.0),
        default_distance: 3.4,
    })
}

fn normalize_parts(parts: &mut [MeshPart]) {
    let mut min = Vec3::splat(f32::INFINITY);
    let mut max = Vec3::splat(f32::NEG_INFINITY);
    for part in parts.iter() {
        for v in &part.vertices {
            let p = Vec3::from_array(v.pos);
            min = min.min(p);
            max = max.max(p);
        }
    }
    if !min.is_finite() || !max.is_finite() {
        return;
    }
    let size = max - min;
    let max_dim = size.x.max(size.y).max(size.z).max(1e-5);
    let scale = 2.0 / max_dim;
    let center = (min + max) * 0.5;
    let y_offset = (min.y - center.y) * scale;

    for part in parts.iter_mut() {
        for v in &mut part.vertices {
            let p = (Vec3::from_array(v.pos) - center) * scale;
            v.pos = [p.x, p.y - y_offset, p.z];
        }
    }
}

fn compute_flat_normals(positions: &[[f32; 3]], indices: &[u32]) -> Vec<[f32; 3]> {
    let mut normals = vec![Vec3::ZERO; positions.len()];
    for tri in indices.chunks_exact(3) {
        let (i0, i1, i2) = (tri[0] as usize, tri[1] as usize, tri[2] as usize);
        if i0 >= positions.len() || i1 >= positions.len() || i2 >= positions.len() {
            continue;
        }
        let p0 = Vec3::from_array(positions[i0]);
        let p1 = Vec3::from_array(positions[i1]);
        let p2 = Vec3::from_array(positions[i2]);
        let n = (p1 - p0).cross(p2 - p0);
        normals[i0] += n;
        normals[i1] += n;
        normals[i2] += n;
    }
    normals
        .into_iter()
        .map(|n| {
            let len = n.length();
            if len > 1e-6 {
                (n / len).to_array()
            } else {
                [0.0, 1.0, 0.0]
            }
        })
        .collect()
}

fn gltf_node_transform(node: &gltf::Node) -> Mat4 {
    Mat4::from_cols_array_2d(&node.transform().matrix())
}

fn load_gltf(path: &Path) -> Result<Vec<MeshPart>, String> {
    let (doc, buffers, images) = gltf::import(path).map_err(|e| format!("glTF load error: {e}"))?;
    let mut tex_cache: HashMap<usize, (u32, u32, Vec<u8>)> = HashMap::new();
    for (idx, img) in images.iter().enumerate() {
        let rgba = match img.format {
            gltf::image::Format::R8G8B8A8 => img.pixels.clone(),
            gltf::image::Format::R8G8B8 => {
                let mut out = Vec::with_capacity((img.width * img.height * 4) as usize);
                for px in img.pixels.chunks_exact(3) {
                    out.extend_from_slice(&[px[0], px[1], px[2], 255]);
                }
                out
            }
            gltf::image::Format::R8G8 => {
                let mut out = Vec::with_capacity((img.width * img.height * 4) as usize);
                for px in img.pixels.chunks_exact(2) {
                    out.extend_from_slice(&[px[0], px[0], px[0], px[1]]);
                }
                out
            }
            gltf::image::Format::R8 => {
                let mut out = Vec::with_capacity((img.width * img.height * 4) as usize);
                for &g in &img.pixels {
                    out.extend_from_slice(&[g, g, g, 255]);
                }
                out
            }
            _ => continue,
        };
        tex_cache.insert(idx, (img.width, img.height, rgba));
    }

    let mut parts = Vec::new();
    let scene = doc.default_scene().or_else(|| doc.scenes().next());
    let mut stack: Vec<(gltf::Node, Mat4)> = Vec::new();
    if let Some(s) = scene {
        for n in s.nodes() {
            stack.push((n.clone(), gltf_node_transform(&n)));
        }
    }

    while let Some((node, world)) = stack.pop() {
        for child in node.children() {
            let child_world = world * gltf_node_transform(&child);
            stack.push((child, child_world));
        }

        if let Some(mesh) = node.mesh() {
            let normal_mat = glam::Mat3::from_mat4(world).inverse().transpose();
            for prim in mesh.primitives() {
                if prim.mode() != gltf::mesh::Mode::Triangles {
                    continue;
                }
                let reader = prim.reader(|b| Some(&buffers[b.index()]));
                let Some(pos_iter) = reader.read_positions() else {
                    continue;
                };
                let raw_pos: Vec<[f32; 3]> = pos_iter.collect();
                let indices: Vec<u32> = if let Some(idx_iter) = reader.read_indices() {
                    idx_iter.into_u32().collect()
                } else {
                    (0..raw_pos.len() as u32).collect()
                };

                let raw_normals: Vec<[f32; 3]> = if let Some(n_iter) = reader.read_normals() {
                    n_iter.collect()
                } else {
                    compute_flat_normals(&raw_pos, &indices)
                };

                let raw_uvs: Vec<[f32; 2]> = if let Some(uv_iter) = reader.read_tex_coords(0) {
                    uv_iter.into_f32().collect()
                } else {
                    vec![[0.0, 0.0]; raw_pos.len()]
                };

                let mut vertices = Vec::with_capacity(raw_pos.len());
                for i in 0..raw_pos.len() {
                    let wp = world.transform_point3(Vec3::from_array(raw_pos[i]));
                    let wn = (normal_mat * Vec3::from_array(raw_normals[i])).normalize_or_zero();
                    let uv = raw_uvs.get(i).copied().unwrap_or([0.0, 0.0]);
                    vertices.push(Vertex {
                        pos: wp.to_array(),
                        normal: if wn.length_squared() > 0.0 {
                            wn.to_array()
                        } else {
                            [0.0, 1.0, 0.0]
                        },
                        uv,
                    });
                }

                let pbr = prim.material().pbr_metallic_roughness();
                let base_color = pbr.base_color_factor();
                let tex = pbr
                    .base_color_texture()
                    .and_then(|info| tex_cache.get(&info.texture().source().index()).cloned());

                parts.push(MeshPart {
                    vertices,
                    indices,
                    material: MaterialData {
                        base_color,
                        roughness: pbr.roughness_factor(),
                        metallic: pbr.metallic_factor(),
                        texture: tex,
                    },
                });
            }
        }
    }

    Ok(parts)
}

fn load_obj(path: &Path) -> Result<Vec<MeshPart>, String> {
    let opts = tobj::LoadOptions {
        triangulate: true,
        single_index: true,
        ..Default::default()
    };
    let (models, materials_res) =
        tobj::load_obj(path, &opts).map_err(|e| format!("OBJ load error: {e}"))?;
    let materials = materials_res.unwrap_or_default();
    let base_dir = path.parent().unwrap_or_else(|| Path::new("."));

    let mut parts = Vec::new();
    for m in models {
        let mesh = m.mesh;
        let pos_count = mesh.positions.len() / 3;
        if pos_count == 0 {
            continue;
        }
        let raw_pos: Vec<[f32; 3]> = mesh
            .positions
            .chunks_exact(3)
            .map(|c| [c[0], c[1], c[2]])
            .collect();
        let raw_normals: Vec<[f32; 3]> = if mesh.normals.len() == mesh.positions.len() {
            mesh.normals.chunks_exact(3).map(|c| [c[0], c[1], c[2]]).collect()
        } else {
            compute_flat_normals(&raw_pos, &mesh.indices)
        };
        let raw_uvs: Vec<[f32; 2]> = if mesh.texcoords.len() == pos_count * 2 {
            mesh.texcoords
                .chunks_exact(2)
                .map(|c| [c[0], 1.0 - c[1]])
                .collect()
        } else {
            vec![[0.0, 0.0]; pos_count]
        };

        let vertices: Vec<Vertex> = (0..pos_count)
            .map(|i| Vertex {
                pos: raw_pos[i],
                normal: raw_normals[i],
                uv: raw_uvs[i],
            })
            .collect();

        let mut base_color = [0.84, 0.87, 0.92, 1.0];
        let mut tex = None;
        if let Some(mat_id) = mesh.material_id {
            if let Some(mat) = materials.get(mat_id) {
                if let Some(d) = mat.diffuse {
                    base_color = [d[0], d[1], d[2], 1.0];
                }
                if let Some(tex_name) = &mat.diffuse_texture {
                    let tex_path = base_dir.join(tex_name);
                    if let Ok(img) = image::open(&tex_path) {
                        let rgba = img.to_rgba8();
                        tex = Some((rgba.width(), rgba.height(), rgba.into_raw()));
                    }
                }
            }
        }

        parts.push(MeshPart {
            vertices,
            indices: mesh.indices,
            material: MaterialData {
                base_color,
                roughness: 0.45,
                metallic: 0.1,
                texture: tex,
            },
        });
    }

    Ok(parts)
}

fn load_stl(path: &Path) -> Result<Vec<MeshPart>, String> {
    let mut file = fs::File::open(path).map_err(|e| format!("STL open error: {e}"))?;
    let stl = stl_io::read_stl(&mut file).map_err(|e| format!("STL parse error: {e}"))?;

    let mut vertices = Vec::with_capacity(stl.faces.len() * 3);
    let mut indices = Vec::with_capacity(stl.faces.len() * 3);

    for face in &stl.faces {
        let n = [face.normal[0], face.normal[1], face.normal[2]];
        let p0 = stl.vertices[face.vertices[0]];
        let p1 = stl.vertices[face.vertices[1]];
        let p2 = stl.vertices[face.vertices[2]];
        let computed = {
            let v0 = Vec3::new(p0[0], p0[1], p0[2]);
            let v1 = Vec3::new(p1[0], p1[1], p1[2]);
            let v2 = Vec3::new(p2[0], p2[1], p2[2]);
            let c = (v1 - v0).cross(v2 - v0);
            if Vec3::from_array(n).length_squared() > 1e-6 {
                n
            } else {
                c.normalize_or_zero().to_array()
            }
        };
        let base = vertices.len() as u32;
        for &vi in &face.vertices {
            let p = stl.vertices[vi];
            vertices.push(Vertex {
                pos: [p[0], p[1], p[2]],
                normal: computed,
                uv: [0.0, 0.0],
            });
        }
        indices.extend_from_slice(&[base, base + 1, base + 2]);
    }

    Ok(vec![MeshPart {
        vertices,
        indices,
        material: MaterialData {
            base_color: [0.84, 0.87, 0.92, 1.0],
            roughness: 0.45,
            metallic: 0.15,
            texture: None,
        },
    }])
}
