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
    pub is_srgb: bool,
    pub rgba: Vec<u8>,
}

pub struct MaterialData {
    pub base_color: [f32; 4],
    pub roughness: f32,
    pub metallic: f32,
    pub base_tex_idx: Option<usize>,
    pub mr_tex_idx: Option<usize>, // G = roughness, B = metallic (linear)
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

fn configure_hidden_cmd(cmd: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    {
        let _ = cmd;
    }
}

fn find_blender_executable() -> PathBuf {
    #[cfg(windows)]
    {
        // Check PATH first, then scan standard Blender Foundation install folders (newest first)
        if let Ok(status) = {
            let mut c = Command::new("blender");
            c.arg("--version");
            configure_hidden_cmd(&mut c);
            c.output()
        } {
            if status.status.success() {
                return PathBuf::from("blender");
            }
        }
        let mut candidates: Vec<PathBuf> = Vec::new();
        for base in [
            r"C:\Program Files\Blender Foundation",
            r"C:\Program Files (x86)\Blender Foundation",
        ] {
            if let Ok(entries) = fs::read_dir(base) {
                for entry in entries.flatten() {
                    let exe = entry.path().join("blender.exe");
                    if exe.is_file() {
                        candidates.push(exe);
                    }
                }
            }
        }
        candidates.sort();
        if let Some(newest) = candidates.pop() {
            return newest;
        }
        PathBuf::from("blender.exe")
    }
    #[cfg(not(windows))]
    {
        PathBuf::from("blender")
    }
}

pub(crate) fn decode_and_resize_texture(raw: &[u8], is_srgb: bool, max_dim: u32) -> Option<TextureData> {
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
        is_srgb,
        rgba: rgba.into_raw(),
    })
}

pub(crate) fn pack_mr_texture(
    rough: Option<&TextureData>,
    metal: Option<&TextureData>,
    default_rough: f32,
    default_metal: f32,
) -> Option<TextureData> {
    if rough.is_none() && metal.is_none() {
        return None;
    }
    let (w, h) = match (rough, metal) {
        (Some(r), _) => (r.width, r.height),
        (None, Some(m)) => (m.width, m.height),
        (None, None) => return None,
    };
    let def_r = (default_rough.clamp(0.0, 1.0) * 255.0) as u8;
    let def_m = (default_metal.clamp(0.0, 1.0) * 255.0) as u8;
    let mut out = vec![0u8; (w * h * 4) as usize];

    for y in 0..h {
        for x in 0..w {
            let rv = if let Some(r) = rough {
                let rx = ((x as u64 * r.width as u64) / w as u64) as usize;
                let ry = ((y as u64 * r.height as u64) / h as u64) as usize;
                r.rgba[(ry * r.width as usize + rx) * 4]
            } else {
                def_r
            };
            let mv = if let Some(m) = metal {
                let mx = ((x as u64 * m.width as u64) / w as u64) as usize;
                let my = ((y as u64 * m.height as u64) / h as u64) as usize;
                m.rgba[(my * m.width as usize + mx) * 4]
            } else {
                def_m
            };
            let idx = ((y * w + x) * 4) as usize;
            out[idx] = 255;
            out[idx + 1] = rv; // G = roughness
            out[idx + 2] = mv; // B = metallic
            out[idx + 3] = 255;
        }
    }

    Some(TextureData {
        width: w,
        height: h,
        is_srgb: false,
        rgba: out,
    })
}

pub(crate) fn write_fast_cache(path: &Path, scene: &LoadedScene) {
    let mut buf: Vec<u8> = Vec::with_capacity(4 * 1024 * 1024);
    buf.extend_from_slice(b"OBQF");
    buf.extend_from_slice(&(scene.textures.len() as u32).to_le_bytes());
    buf.extend_from_slice(&(scene.parts.len() as u32).to_le_bytes());
    buf.extend_from_slice(&scene.target.x.to_le_bytes());
    buf.extend_from_slice(&scene.target.y.to_le_bytes());
    buf.extend_from_slice(&scene.target.z.to_le_bytes());
    buf.extend_from_slice(&scene.default_distance.to_le_bytes());

    for t in &scene.textures {
        buf.extend_from_slice(&t.width.to_le_bytes());
        buf.extend_from_slice(&t.height.to_le_bytes());
        buf.extend_from_slice(&(if t.is_srgb { 1u32 } else { 0u32 }).to_le_bytes());
        buf.extend_from_slice(&(t.rgba.len() as u32).to_le_bytes());
        buf.extend_from_slice(&t.rgba);
    }

    for p in &scene.parts {
        for c in p.material.base_color {
            buf.extend_from_slice(&c.to_le_bytes());
        }
        buf.extend_from_slice(&p.material.roughness.to_le_bytes());
        buf.extend_from_slice(&p.material.metallic.to_le_bytes());
        let bt: i32 = p.material.base_tex_idx.map(|i| i as i32).unwrap_or(-1);
        let mt: i32 = p.material.mr_tex_idx.map(|i| i as i32).unwrap_or(-1);
        buf.extend_from_slice(&bt.to_le_bytes());
        buf.extend_from_slice(&mt.to_le_bytes());
        buf.extend_from_slice(&(p.vertices.len() as u32).to_le_bytes());
        buf.extend_from_slice(bytemuck::cast_slice(&p.vertices));
    }

    let tmp = path.with_extension("obqf.tmp");
    if fs::write(&tmp, &buf).is_ok() {
        let _ = fs::rename(&tmp, path);
    }
}

fn read_fast_cache(path: &Path) -> Result<LoadedScene, String> {
    let data = fs::read(path).map_err(|e| format!("Cache read error: {e}"))?;
    if data.len() < 28 || &data[0..4] != b"OBQF" {
        return Err("Invalid fast cache".into());
    }
    let mut pos = 4;
    let n_tex = read_u32(&data, &mut pos)? as usize;
    let n_parts = read_u32(&data, &mut pos)? as usize;
    let tx = read_f32(&data, &mut pos)?;
    let ty = read_f32(&data, &mut pos)?;
    let tz = read_f32(&data, &mut pos)?;
    let dist = read_f32(&data, &mut pos)?;

    let mut textures = Vec::with_capacity(n_tex);
    for _ in 0..n_tex {
        let width = read_u32(&data, &mut pos)?;
        let height = read_u32(&data, &mut pos)?;
        let is_srgb = read_u32(&data, &mut pos)? != 0;
        let len = read_u32(&data, &mut pos)? as usize;
        if pos + len > data.len() {
            return Err("Truncated fast cache texture".into());
        }
        let rgba = data[pos..pos + len].to_vec();
        pos += len;
        textures.push(TextureData {
            width,
            height,
            is_srgb,
            rgba,
        });
    }

    let mut parts = Vec::with_capacity(n_parts);
    for _ in 0..n_parts {
        let r = read_f32(&data, &mut pos)?;
        let g = read_f32(&data, &mut pos)?;
        let b = read_f32(&data, &mut pos)?;
        let a = read_f32(&data, &mut pos)?;
        let roughness = read_f32(&data, &mut pos)?;
        let metallic = read_f32(&data, &mut pos)?;
        let bt = read_i32(&data, &mut pos)?;
        let mt = read_i32(&data, &mut pos)?;
        let v_count = read_u32(&data, &mut pos)? as usize;
        let byte_len = v_count * std::mem::size_of::<Vertex>();
        if pos + byte_len > data.len() {
            return Err("Truncated fast cache vertices".into());
        }
        let mut vertices = vec![
            Vertex {
                pos: [0.0; 3],
                normal: [0.0, 1.0, 0.0],
                uv: [0.0; 2],
            };
            v_count
        ];
        bytemuck::cast_slice_mut(&mut vertices).copy_from_slice(&data[pos..pos + byte_len]);
        pos += byte_len;
        let indices: Vec<u32> = (0..v_count as u32).collect();
        parts.push(MeshPart {
            vertices,
            indices,
            material: MaterialData {
                base_color: [r, g, b, a],
                roughness,
                metallic,
                base_tex_idx: if bt >= 0 { Some(bt as usize) } else { None },
                mr_tex_idx: if mt >= 0 { Some(mt as usize) } else { None },
            },
        });
    }

    Ok(LoadedScene {
        textures,
        parts,
        target: Vec3::new(tx, ty, tz),
        default_distance: dist,
    })
}

fn load_blend_fast(src: &Path) -> Result<LoadedScene, String> {
    // Ultra-fast pre-decoded GPU-ready cache (loads in ~30-60ms!)
    let fast_path = cache_file_path(src, "obqf_v3", "obqf")?;
    if fast_path.exists() {
        if let Ok(scene) = read_fast_cache(&fast_path) {
            return Ok(scene);
        }
        let _ = fs::remove_file(&fast_path);
    }

    // Try pure-Rust native .blend parser first (zero Blender startup overhead!)
    if let Ok(scene) = crate::blend_native::load_blend_native(src) {
        write_fast_cache(&fast_path, &scene);
        return Ok(scene);
    }

    let script_path = cache_dir().join("blend_dump_v3.py");
    fs::write(&script_path, BLEND_DUMP_PY)
        .map_err(|e| format!("Failed to write Blender bridge script: {e}"))?;

    let tmp_obq = fast_path.with_extension("obq3.tmp");
    let blender_exe = find_blender_executable();
    let mut cmd = Command::new(&blender_exe);
    cmd.args([
        "--background",
        "--factory-startup",
        "-noaudio",
        &src.to_string_lossy(),
        "--python",
        &script_path.to_string_lossy(),
        "--",
        &tmp_obq.to_string_lossy(),
    ]);
    configure_hidden_cmd(&mut cmd);

    let output = cmd
        .output()
        .map_err(|_| "Blender is not installed to open .blend files.".to_string())?;

    if !output.status.success() || !tmp_obq.exists() {
        let _ = fs::remove_file(&tmp_obq);
        let err = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "Blender load failed: {}",
            err.lines().last().unwrap_or("unknown error")
        ));
    }

    let scene = parse_obq3(&tmp_obq)?;
    let _ = fs::remove_file(&tmp_obq);

    // Save pre-decoded OBQF cache so future opens take <60ms!
    write_fast_cache(&fast_path, &scene);
    Ok(scene)
}

fn read_u32(data: &[u8], pos: &mut usize) -> Result<u32, String> {
    if *pos + 4 > data.len() {
        return Err("Corrupt cache file".into());
    }
    let val = u32::from_le_bytes(data[*pos..*pos + 4].try_into().unwrap());
    *pos += 4;
    Ok(val)
}

fn read_i32(data: &[u8], pos: &mut usize) -> Result<i32, String> {
    if *pos + 4 > data.len() {
        return Err("Corrupt cache file".into());
    }
    let val = i32::from_le_bytes(data[*pos..*pos + 4].try_into().unwrap());
    *pos += 4;
    Ok(val)
}

fn read_f32(data: &[u8], pos: &mut usize) -> Result<f32, String> {
    if *pos + 4 > data.len() {
        return Err("Corrupt cache file".into());
    }
    let val = f32::from_le_bytes(data[*pos..*pos + 4].try_into().unwrap());
    *pos += 4;
    Ok(val)
}

fn parse_obq3(path: &Path) -> Result<LoadedScene, String> {
    let data = fs::read(path).map_err(|e| format!("Failed to read OBQ3: {e}"))?;
    if data.len() < 16 || &data[0..4] != b"OBQ3" {
        return Err("Invalid OBQ3 header".into());
    }
    let mut pos = 4;
    let n_tex = read_u32(&data, &mut pos)? as usize;
    let n_mat = read_u32(&data, &mut pos)? as usize;
    let n_groups = read_u32(&data, &mut pos)? as usize;

    enum RawTex<'a> {
        Encoded(&'a [u8], bool),
        RawRgba(u32, u32, bool, &'a [u8]),
    }
    let mut raw_texs = Vec::with_capacity(n_tex);
    for _ in 0..n_tex {
        let kind = read_u32(&data, &mut pos)?;
        let w = read_u32(&data, &mut pos)?;
        let h = read_u32(&data, &mut pos)?;
        let is_srgb = read_u32(&data, &mut pos)? != 0;
        let len = read_u32(&data, &mut pos)? as usize;
        if pos + len > data.len() {
            return Err("Truncated texture data".into());
        }
        let slice = &data[pos..pos + len];
        pos += len;
        if kind == 1 {
            raw_texs.push(RawTex::Encoded(slice, is_srgb));
        } else {
            raw_texs.push(RawTex::RawRgba(w, h, is_srgb, slice));
        }
    }

    // Parallel decode of all unique textures across CPU cores
    let decoded: Vec<Option<TextureData>> = std::thread::scope(|s| {
        let handles: Vec<_> = raw_texs
            .into_iter()
            .map(|rt| {
                s.spawn(move || match rt {
                    RawTex::Encoded(bytes, is_srgb) => {
                        let max_dim = if is_srgb { 1024 } else { 512 };
                        decode_and_resize_texture(bytes, is_srgb, max_dim)
                    }
                    RawTex::RawRgba(w, h, is_srgb, bytes) => {
                        if w > 0 && h > 0 && bytes.len() == (w * h * 4) as usize {
                            Some(TextureData {
                                width: w,
                                height: h,
                                is_srgb,
                                rgba: bytes.to_vec(),
                            })
                        } else {
                            None
                        }
                    }
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().ok().flatten()).collect()
    });

    struct RawMat {
        bc: [f32; 4],
        rough: f32,
        metal: f32,
        base_i: i32,
        rough_i: i32,
        metal_i: i32,
    }
    let mut raw_mats = Vec::with_capacity(n_mat);
    for _ in 0..n_mat {
        let r = read_f32(&data, &mut pos)?;
        let g = read_f32(&data, &mut pos)?;
        let b = read_f32(&data, &mut pos)?;
        let a = read_f32(&data, &mut pos)?;
        let rough = read_f32(&data, &mut pos)?;
        let metal = read_f32(&data, &mut pos)?;
        let base_i = read_i32(&data, &mut pos)?;
        let rough_i = read_i32(&data, &mut pos)?;
        let metal_i = read_i32(&data, &mut pos)?;
        raw_mats.push(RawMat {
            bc: [r, g, b, a],
            rough,
            metal,
            base_i,
            rough_i,
            metal_i,
        });
    }

    // Build final deduplicated texture list (sRGB base color + packed linear MR)
    let mut textures: Vec<TextureData> = Vec::new();
    let mut base_remap: HashMap<usize, usize> = HashMap::new();
    let mut mats: Vec<MaterialData> = Vec::with_capacity(n_mat);

    for rm in raw_mats {
        let base_tex_idx = if rm.base_i >= 0 {
            let bi = rm.base_i as usize;
            if let Some(&mapped) = base_remap.get(&bi) {
                Some(mapped)
            } else if let Some(Some(td)) = decoded.get(bi) {
                let id = textures.len();
                textures.push(TextureData {
                    width: td.width,
                    height: td.height,
                    is_srgb: true,
                    rgba: td.rgba.clone(),
                });
                base_remap.insert(bi, id);
                Some(id)
            } else {
                None
            }
        } else {
            None
        };

        let r_td = if rm.rough_i >= 0 {
            decoded.get(rm.rough_i as usize).and_then(|o| o.as_ref())
        } else {
            None
        };
        let m_td = if rm.metal_i >= 0 {
            decoded.get(rm.metal_i as usize).and_then(|o| o.as_ref())
        } else {
            None
        };
        let mr_tex_idx = pack_mr_texture(r_td, m_td, rm.rough, rm.metal).map(|td| {
            let id = textures.len();
            textures.push(td);
            id
        });

        mats.push(MaterialData {
            base_color: rm.bc,
            roughness: rm.rough,
            metallic: rm.metal,
            base_tex_idx,
            mr_tex_idx,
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
        let mut vertices = vec![
            Vertex {
                pos: [0.0; 3],
                normal: [0.0, 1.0, 0.0],
                uv: [0.0; 2],
            };
            v_count
        ];
        bytemuck::cast_slice_mut(&mut vertices).copy_from_slice(&data[pos..pos + byte_len]);
        pos += byte_len;
        let indices: Vec<u32> = (0..v_count as u32).collect();

        let mat = mats
            .get(mat_idx)
            .map(|m| MaterialData {
                base_color: m.base_color,
                roughness: m.roughness,
                metallic: m.metallic,
                base_tex_idx: m.base_tex_idx,
                mr_tex_idx: m.mr_tex_idx,
            })
            .unwrap_or(MaterialData {
                base_color: [0.80, 0.80, 0.80, 1.0],
                roughness: 0.50,
                metallic: 0.0,
                base_tex_idx: None,
                mr_tex_idx: None,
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
    let mut cmd = Command::new("assimp");
    cmd.args(["export", &src.to_string_lossy(), &out.to_string_lossy()]);
    configure_hidden_cmd(&mut cmd);
    let status = cmd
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

pub(crate) fn normalize_parts(parts: &mut [MeshPart]) -> (Vec3, f32) {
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

fn gltf_image_to_rgba8(img: &gltf::image::Data, is_srgb: bool) -> TextureData {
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
    TextureData {
        width: img.width,
        height: img.height,
        is_srgb,
        rgba,
    }
}

fn load_gltf(path: &Path) -> Result<LoadedScene, String> {
    let (doc, buffers, images) = gltf::import(path).map_err(|e| format!("glTF load error: {e}"))?;

    let mut textures = Vec::new();
    let mut img_to_tex: HashMap<(usize, bool), usize> = HashMap::new();
    let mut get_tex = |img_idx: usize, is_srgb: bool| -> Option<usize> {
        if let Some(&id) = img_to_tex.get(&(img_idx, is_srgb)) {
            return Some(id);
        }
        let img = images.get(img_idx)?;
        let id = textures.len();
        textures.push(gltf_image_to_rgba8(img, is_srgb));
        img_to_tex.insert((img_idx, is_srgb), id);
        Some(id)
    };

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
                let base_tex_idx = pbr
                    .base_color_texture()
                    .and_then(|info| get_tex(info.texture().source().index(), true));
                let mr_tex_idx = pbr
                    .metallic_roughness_texture()
                    .and_then(|info| get_tex(info.texture().source().index(), false));

                parts.push(MeshPart {
                    vertices,
                    indices,
                    material: MaterialData {
                        base_color,
                        roughness: pbr.roughness_factor(),
                        metallic: pbr.metallic_factor(),
                        base_tex_idx,
                        mr_tex_idx,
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

        let mut base_color = [0.82, 0.84, 0.88, 1.0];
        let mut base_tex_idx = None;
        if let Some(mat_id) = mesh.material_id {
            if let Some(mat) = materials.get(mat_id) {
                if let Some(d) = mat.diffuse {
                    base_color = [d[0], d[1], d[2], 1.0];
                }
                if let Some(tex_name) = &mat.diffuse_texture {
                    let tex_path = base_dir.join(tex_name);
                    if let Some(&existing) = tex_by_path.get(&tex_path) {
                        base_tex_idx = Some(existing);
                    } else if let Ok(img) = image::open(&tex_path) {
                        let rgba = img.to_rgba8();
                        let tid = textures.len();
                        textures.push(TextureData {
                            width: rgba.width(),
                            height: rgba.height(),
                            is_srgb: true,
                            rgba: rgba.into_raw(),
                        });
                        tex_by_path.insert(tex_path, tid);
                        base_tex_idx = Some(tid);
                    }
                }
            }
        }

        parts.push(MeshPart {
            vertices,
            indices: mesh.indices,
            material: MaterialData {
                base_color,
                roughness: 0.48,
                metallic: 0.05,
                base_tex_idx,
                mr_tex_idx: None,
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
            base_color: [0.82, 0.84, 0.88, 1.0],
            roughness: 0.48,
            metallic: 0.1,
            base_tex_idx: None,
            mr_tex_idx: None,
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
