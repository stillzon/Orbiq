use glam::{Mat4, Vec3};
use image::imageops::FilterType;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const BLEND_DUMP_PY: &str = include_str!("blend_dump.py");

#[repr(C)]
#[derive(Copy, Clone, Debug, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Vertex {
    pub pos: [f32; 3],
    pub normal: [f32; 3],
    pub uv: [f32; 2],
}

pub struct TextureData {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

pub struct MaterialData {
    pub base_color: [f32; 4],
    pub roughness: f32,
    pub metallic: f32,
    pub texture_idx: Option<usize>,
}

pub struct MeshPart {
    pub vertices: Vec<Vertex>,
    pub indices: Vec<u32>,
    pub material: MaterialData,
}

pub struct LoadedScene {
    pub textures: Vec<TextureData>,
    pub parts: Vec<MeshPart>,
    pub target: Vec3,
    pub default_distance: f32,
}

fn cache_dir() -> PathBuf {
    if let Ok(xdg) = std::env::var("XDG_CACHE_HOME") {
        if !xdg.is_empty() {
            return PathBuf::from(xdg).join("orbiq");
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        if !home.is_empty() {
            return PathBuf::from(home).join(".cache").join("orbiq");
        }
    }
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        if !local.is_empty() {
            return PathBuf::from(local).join("Orbiq").join("cache");
        }
    }
    std::env::temp_dir().join("orbiq_cache")
}

fn cache_file_path(src: &Path, tag: &str, ext: &str) -> Result<PathBuf, String> {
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
    hasher.update(tag.as_bytes());
    hasher.update(src.to_string_lossy().as_bytes());
    hasher.update(mtime.to_le_bytes());
    hasher.update(meta.len().to_le_bytes());
    let hash = format!("{:x}", hasher.finalize());
    let stem = src.file_stem().and_then(|s| s.to_str()).unwrap_or("model");
    Ok(dir.join(format!("{}_{}.{}", stem, &hash[..16], ext)))
}

fn decode_and_resize_texture(raw: &[u8], max_dim: u32) -> Option<TextureData> {
    let img = image::load_from_memory(raw).ok()?;
    let img = if img.width() > max_dim || img.height() > max_dim {
        img.resize(max_dim, max_dim, FilterType::Triangle)
    } else {
        img
    };
    let rgba = img.to_rgba8();
    Some(TextureData {
        width: rgba.width(),
        height: rgba.height(),
        rgba: rgba.into_raw(),
    })
}

fn load_blend_fast(src: &Path) -> Result<LoadedScene, String> {
    let obq_path = cache_file_path(src, "obq2_v2", "obq")?;

    if !obq_path.exists() {
        let script_path = cache_dir().join("blend_dump_v2.py");
        fs::write(&script_path, BLEND_DUMP_PY)
            .map_err(|e| format!("Failed to write Blender bridge script: {e}"))?;

        let tmp_out = obq_path.with_extension("obq.tmp");
        let output = Command::new("blender")
            .args([
                "--background",
                "--factory-startup",
                "-noaudio",
                &src.to_string_lossy(),
                "--python",
                &script_path.to_string_lossy(),
                "--",
                &tmp_out.to_string_lossy(),
            ])
            .output()
            .map_err(|_| "Blender is not installed to open .blend files.".to_string())?;

        if !output.status.success() || !tmp_out.exists() {
            let _ = fs::remove_file(&tmp_out);
            let err = String::from_utf8_lossy(&output.stderr);
            return Err(format!(
                "Blender load failed: {}",
                err.lines().last().unwrap_or("unknown error")
            ));
        }
        let _ = fs::rename(&tmp_out, &obq_path);
    }

    parse_obq2(&obq_path)
}

fn read_u32(data: &[u8], pos: &mut usize) -> Result<u32, String> {
    if *pos + 4 > data.len() {
        return Err("Corrupt .obq cache file".into());
    }
    let val = u32::from_le_bytes(data[*pos..*pos + 4].try_into().unwrap());
    *pos += 4;
    Ok(val)
}

fn read_i32(data: &[u8], pos: &mut usize) -> Result<i32, String> {
    if *pos + 4 > data.len() {
        return Err("Corrupt .obq cache file".into());
    }
    let val = i32::from_le_bytes(data[*pos..*pos + 4].try_into().unwrap());
    *pos += 4;
    Ok(val)
}

fn read_f32(data: &[u8], pos: &mut usize) -> Result<f32, String> {
    if *pos + 4 > data.len() {
        return Err("Corrupt .obq cache file".into());
    }
    let val = f32::from_le_bytes(data[*pos..*pos + 4].try_into().unwrap());
    *pos += 4;
    Ok(val)
}

fn parse_obq2(path: &Path) -> Result<LoadedScene, String> {
    let data = fs::read(path).map_err(|e| format!("Failed to read cache: {e}"))?;
    if data.len() < 16 || &data[0..4] != b"OBQ2" {
        let _ = fs::remove_file(path);
        return Err("Invalid cache header".into());
    }
    let mut pos = 4;
    let n_tex = read_u32(&data, &mut pos)? as usize;
    let n_mat = read_u32(&data, &mut pos)? as usize;
    let n_groups = read_u32(&data, &mut pos)? as usize;

    // Collect raw texture payloads first, then decode PNGs in parallel across CPU threads!
    enum RawTex<'a> {
        Encoded(&'a [u8]),
        RawRgba(u32, u32, &'a [u8]),
    }
    let mut raw_texs = Vec::with_capacity(n_tex);
    for _ in 0..n_tex {
        let kind = read_u32(&data, &mut pos)?;
        let w = read_u32(&data, &mut pos)?;
        let h = read_u32(&data, &mut pos)?;
        let len = read_u32(&data, &mut pos)? as usize;
        if pos + len > data.len() {
            return Err("Truncated texture data".into());
        }
        let slice = &data[pos..pos + len];
        pos += len;
        if kind == 1 {
            raw_texs.push(RawTex::Encoded(slice));
        } else {
            raw_texs.push(RawTex::RawRgba(w, h, slice));
        }
    }

    // Parallel decode of all unique textures (massive speedup on multi-texture .blend files!)
    let decoded_opt: Vec<Option<TextureData>> = std::thread::scope(|s| {
        let handles: Vec<_> = raw_texs
            .into_iter()
            .map(|rt| {
                s.spawn(move || match rt {
                    RawTex::Encoded(bytes) => decode_and_resize_texture(bytes, 1024),
                    RawTex::RawRgba(w, h, bytes) => {
                        if w > 0 && h > 0 && bytes.len() == (w * h * 4) as usize {
                            Some(TextureData {
                                width: w,
                                height: h,
                                rgba: bytes.to_vec(),
                            })
                        } else {
                            None
                        }
                    }
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().ok().flatten())
            .collect()
    });

    let mut tex_remap: Vec<Option<usize>> = Vec::with_capacity(n_tex);
    let mut textures: Vec<TextureData> = Vec::new();
    for opt in decoded_opt {
        if let Some(td) = opt {
            tex_remap.push(Some(textures.len()));
            textures.push(td);
        } else {
            tex_remap.push(None);
        }
    }

    let mut mats: Vec<MaterialData> = Vec::with_capacity(n_mat);
    for _ in 0..n_mat {
        let r = read_f32(&data, &mut pos)?;
        let g = read_f32(&data, &mut pos)?;
        let b = read_f32(&data, &mut pos)?;
        let a = read_f32(&data, &mut pos)?;
        let roughness = read_f32(&data, &mut pos)?;
        let metallic = read_f32(&data, &mut pos)?;
        let tex_idx_raw = read_i32(&data, &mut pos)?;
        let texture_idx = if tex_idx_raw >= 0 {
            tex_remap.get(tex_idx_raw as usize).copied().flatten()
        } else {
            None
        };
        mats.push(MaterialData {
            base_color: [r, g, b, a],
            roughness,
            metallic,
            texture_idx,
        });
    }

    let mut parts: Vec<MeshPart> = Vec::with_capacity(n_groups);
    for _ in 0..n_groups {
        let mat_idx = read_u32(&data, &mut pos)? as usize;
        let v_count = read_u32(&data, &mut pos)? as usize;
        let byte_len = v_count * std::mem::size_of::<Vertex>();
        if pos + byte_len > data.len() {
            return Err("Truncated vertex buffer".into());
        }
        let v_slice = &data[pos..pos + byte_len];
        pos += byte_len;

        let mut vertices = vec![
            Vertex {
                pos: [0.0; 3],
                normal: [0.0, 1.0, 0.0],
                uv: [0.0; 2],
            };
            v_count
        ];
        bytemuck::cast_slice_mut(&mut vertices).copy_from_slice(v_slice);
        let indices: Vec<u32> = (0..v_count as u32).collect();

        let mat = mats.get(mat_idx).map(|m| MaterialData {
            base_color: m.base_color,
            roughness: m.roughness,
            metallic: m.metallic,
            texture_idx: m.texture_idx,
        }).unwrap_or(MaterialData {
            base_color: [0.82, 0.85, 0.90, 1.0],
            roughness: 0.48,
            metallic: 0.0,
            texture_idx: None,
        });

        parts.push(MeshPart {
            vertices,
            indices,
            material: mat,
        });
    }

    if parts.is_empty() {
        return Err("No visible 3D geometry found in .blend file.".into());
    }

    let (target, default_distance) = normalize_parts(&mut parts);
    Ok(LoadedScene {
        textures,
        parts,
        target,
        default_distance,
    })
}

fn convert_assimp_to_glb(src: &Path) -> Result<PathBuf, String> {
    let out = cache_file_path(src, "assimp_v1", "glb")?;
    if out.exists() {
        return Ok(out);
    }
    let status = Command::new("assimp")
        .args(["export", &src.to_string_lossy(), &out.to_string_lossy()])
        .output()
        .map_err(|_| "assimp is not installed to convert this format.".to_string())?;
    if !status.status.success() || !out.exists() {
        let err = String::from_utf8_lossy(&status.stderr);
        return Err(format!(
            "assimp conversion failed: {}",
            err.lines().last().unwrap_or("")
        ));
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

    match ext.as_str() {
        "blend" => load_blend_fast(path),
        "glb" | "gltf" => load_gltf(path),
        "obj" => load_obj(path),
        "stl" => load_stl(path),
        "fbx" | "dae" | "3ds" | "ply" => {
            let glb = convert_assimp_to_glb(path)?;
            load_gltf(&glb)
        }
        other => Err(format!("Unsupported format: .{other}")),
    }
}

fn normalize_parts(parts: &mut [MeshPart]) -> (Vec3, f32) {
    let mut min = Vec3::splat(f32::INFINITY);
    let mut max = Vec3::splat(f32::NEG_INFINITY);
    for part in parts.iter() {
        for v in &part.vertices {
            let p = Vec3::from_array(v.pos);
            if p.is_finite() {
                min = min.min(p);
                max = max.max(p);
            }
        }
    }
    if !min.is_finite() || !max.is_finite() {
        return (Vec3::new(0.0, 0.7, 0.0), 3.4);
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

    let scaled_h = size.y * scale;
    let target = Vec3::new(0.0, (scaled_h * 0.5).clamp(0.25, 1.1), 0.0);
    (target, 3.3)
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

fn gltf_image_to_rgba8(img: &gltf::image::Data) -> Option<TextureData> {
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
        gltf::image::Format::R16G16B16A16 => {
            let mut out = Vec::with_capacity((img.width * img.height * 4) as usize);
            for px in img.pixels.chunks_exact(8) {
                out.extend_from_slice(&[px[1], px[3], px[5], px[7]]);
            }
            out
        }
        gltf::image::Format::R16G16B16 => {
            let mut out = Vec::with_capacity((img.width * img.height * 4) as usize);
            for px in img.pixels.chunks_exact(6) {
                out.extend_from_slice(&[px[1], px[3], px[5], 255]);
            }
            out
        }
        gltf::image::Format::R16G16 => {
            let mut out = Vec::with_capacity((img.width * img.height * 4) as usize);
            for px in img.pixels.chunks_exact(4) {
                out.extend_from_slice(&[px[1], px[1], px[1], px[3]]);
            }
            out
        }
        gltf::image::Format::R16 => {
            let mut out = Vec::with_capacity((img.width * img.height * 4) as usize);
            for px in img.pixels.chunks_exact(2) {
                out.extend_from_slice(&[px[1], px[1], px[1], 255]);
            }
            out
        }
        gltf::image::Format::R32G32B32FLOAT => {
            let mut out = Vec::with_capacity((img.width * img.height * 4) as usize);
            for px in img.pixels.chunks_exact(12) {
                let r = (f32::from_le_bytes(px[0..4].try_into().unwrap()).clamp(0.0, 1.0) * 255.0) as u8;
                let g = (f32::from_le_bytes(px[4..8].try_into().unwrap()).clamp(0.0, 1.0) * 255.0) as u8;
                let b = (f32::from_le_bytes(px[8..12].try_into().unwrap()).clamp(0.0, 1.0) * 255.0) as u8;
                out.extend_from_slice(&[r, g, b, 255]);
            }
            out
        }
        gltf::image::Format::R32G32B32A32FLOAT => {
            let mut out = Vec::with_capacity((img.width * img.height * 4) as usize);
            for px in img.pixels.chunks_exact(16) {
                let r = (f32::from_le_bytes(px[0..4].try_into().unwrap()).clamp(0.0, 1.0) * 255.0) as u8;
                let g = (f32::from_le_bytes(px[4..8].try_into().unwrap()).clamp(0.0, 1.0) * 255.0) as u8;
                let b = (f32::from_le_bytes(px[8..12].try_into().unwrap()).clamp(0.0, 1.0) * 255.0) as u8;
                let a = (f32::from_le_bytes(px[12..16].try_into().unwrap()).clamp(0.0, 1.0) * 255.0) as u8;
                out.extend_from_slice(&[r, g, b, a]);
            }
            out
        }
    };
    Some(TextureData {
        width: img.width,
        height: img.height,
        rgba,
    })
}

fn load_gltf(path: &Path) -> Result<LoadedScene, String> {
    let (doc, buffers, images) = gltf::import(path).map_err(|e| format!("glTF load error: {e}"))?;

    let mut textures = Vec::new();
    let mut img_to_tex: HashMap<usize, usize> = HashMap::new();
    for (idx, img) in images.iter().enumerate() {
        if let Some(td) = gltf_image_to_rgba8(img) {
            let tid = textures.len();
            textures.push(td);
            img_to_tex.insert(idx, tid);
        }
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

                let pbr = prim.material().pbr_metallic_roughness();
                let uv_set = pbr
                    .base_color_texture()
                    .map(|info| info.tex_coord())
                    .unwrap_or(0);
                let raw_uvs: Vec<[f32; 2]> = if let Some(uv_iter) = reader.read_tex_coords(uv_set) {
                    uv_iter.into_f32().collect()
                } else if uv_set != 0 {
                    reader
                        .read_tex_coords(0)
                        .map(|it| it.into_f32().collect())
                        .unwrap_or_else(|| vec![[0.0, 0.0]; raw_pos.len()])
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

                let base_color = pbr.base_color_factor();
                let texture_idx = pbr
                    .base_color_texture()
                    .and_then(|info| img_to_tex.get(&info.texture().source().index()).copied());

                parts.push(MeshPart {
                    vertices,
                    indices,
                    material: MaterialData {
                        base_color,
                        roughness: pbr.roughness_factor(),
                        metallic: pbr.metallic_factor(),
                        texture_idx,
                    },
                });
            }
        }
    }

    if parts.is_empty() {
        return Err("No 3D geometry found in file.".into());
    }
    let (target, default_distance) = normalize_parts(&mut parts);
    Ok(LoadedScene {
        textures,
        parts,
        target,
        default_distance,
    })
}

fn load_obj(path: &Path) -> Result<LoadedScene, String> {
    let opts = tobj::LoadOptions {
        triangulate: true,
        single_index: true,
        ..Default::default()
    };
    let (models, materials_res) =
        tobj::load_obj(path, &opts).map_err(|e| format!("OBJ load error: {e}"))?;
    let materials = materials_res.unwrap_or_default();
    let base_dir = path.parent().unwrap_or_else(|| Path::new("."));

    let mut textures = Vec::new();
    let mut tex_by_path: HashMap<PathBuf, usize> = HashMap::new();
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
        let mut texture_idx = None;
        if let Some(mat_id) = mesh.material_id {
            if let Some(mat) = materials.get(mat_id) {
                if let Some(d) = mat.diffuse {
                    base_color = [d[0], d[1], d[2], 1.0];
                }
                if let Some(tex_name) = &mat.diffuse_texture {
                    let tex_path = base_dir.join(tex_name);
                    if let Some(&existing) = tex_by_path.get(&tex_path) {
                        texture_idx = Some(existing);
                    } else if let Ok(img) = image::open(&tex_path) {
                        let rgba = img.to_rgba8();
                        let tid = textures.len();
                        textures.push(TextureData {
                            width: rgba.width(),
                            height: rgba.height(),
                            rgba: rgba.into_raw(),
                        });
                        tex_by_path.insert(tex_path, tid);
                        texture_idx = Some(tid);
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
                texture_idx,
            },
        });
    }

    if parts.is_empty() {
        return Err("No 3D geometry found in OBJ.".into());
    }
    let (target, default_distance) = normalize_parts(&mut parts);
    Ok(LoadedScene {
        textures,
        parts,
        target,
        default_distance,
    })
}

fn load_stl(path: &Path) -> Result<LoadedScene, String> {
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

    let mut parts = vec![MeshPart {
        vertices,
        indices,
        material: MaterialData {
            base_color: [0.84, 0.87, 0.92, 1.0],
            roughness: 0.45,
            metallic: 0.15,
            texture_idx: None,
        },
    }];
    let (target, default_distance) = normalize_parts(&mut parts);
    Ok(LoadedScene {
        textures: Vec::new(),
        parts,
        target,
        default_distance,
    })
}
