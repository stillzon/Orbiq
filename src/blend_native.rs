use crate::model::{
    LoadedScene, MaterialData, MeshPart, TextureData, Vertex, decode_and_resize_texture,
    normalize_parts, pack_mr_texture,
};
use glam::{Mat3, Mat4, Quat, Vec3, Vec4};
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::Read;
use std::path::Path;

#[derive(Clone, Copy)]
struct Block {
    code: [u8; 4],
    sdna_nr: i32,
    old: u64,
    data_start: usize,
    data_len: usize,
    owner_end: usize,
}

struct DnaField {
    name_idx: u32,
    offset: usize,
}

struct DnaStruct {
    name: String,
    size: usize,
    fields: Vec<DnaField>,
}

struct Dna {
    names: Vec<String>,
    structs: Vec<DnaStruct>,
    struct_by_name: HashMap<String, usize>,
}

impl Dna {
    fn parse(buf: &[u8], ptr_size: usize) -> Result<Self, String> {
        if buf.len() < 8 || &buf[0..4] != b"SDNA" {
            return Err("Invalid DNA1 block".into());
        }
        let mut pos = 4;
        let names = read_cstr_list(buf, &mut pos, b"NAME")?;
        let types = read_cstr_list(buf, &mut pos, b"TYPE")?;

        if pos + 4 > buf.len() || &buf[pos..pos + 4] != b"TLEN" {
            return Err("Missing TLEN in DNA1".into());
        }
        pos += 4;
        if pos + types.len() * 2 > buf.len() {
            return Err("Truncated TLEN in DNA1".into());
        }
        let mut tlens = Vec::with_capacity(types.len());
        for i in 0..types.len() {
            let o = pos + i * 2;
            tlens.push(u16::from_le_bytes([buf[o], buf[o + 1]]) as usize);
        }
        pos = align4(pos + types.len() * 2);

        if pos + 8 > buf.len() || &buf[pos..pos + 4] != b"STRC" {
            return Err("Missing STRC in DNA1".into());
        }
        pos += 4;
        let scnt = read_i32_le(buf, &mut pos)? as usize;

        let mut structs = Vec::with_capacity(scnt);
        let mut struct_by_name = HashMap::with_capacity(scnt);

        for idx in 0..scnt {
            if pos + 4 > buf.len() {
                return Err("Truncated STRC entry".into());
            }
            let type_idx = u16::from_le_bytes([buf[pos], buf[pos + 1]]) as usize;
            let fcnt = u16::from_le_bytes([buf[pos + 2], buf[pos + 3]]) as usize;
            pos += 4;

            let mut fields = Vec::with_capacity(fcnt);
            let mut foff = 0usize;
            for _ in 0..fcnt {
                if pos + 4 > buf.len() {
                    return Err("Truncated STRC field".into());
                }
                let f_type = u16::from_le_bytes([buf[pos], buf[pos + 1]]);
                let f_name = u16::from_le_bytes([buf[pos + 2], buf[pos + 3]]) as u32;
                pos += 4;

                let name_str = names.get(f_name as usize).map(|s| s.as_str()).unwrap_or("");
                let is_ptr = name_str.starts_with('*') || name_str.starts_with('(');
                let arr = parse_array_len(name_str);
                let elem_sz = if is_ptr {
                    ptr_size
                } else {
                    *tlens.get(f_type as usize).unwrap_or(&0)
                };
                let fsz = elem_sz * arr;
                fields.push(DnaField {
                    name_idx: f_name,
                    offset: foff,
                });
                foff += fsz;
            }
            let sname = types.get(type_idx).cloned().unwrap_or_default();
            let ssz = *tlens.get(type_idx).unwrap_or(&0);
            struct_by_name.insert(sname.clone(), idx);
            structs.push(DnaStruct {
                name: sname,
                size: ssz,
                fields,
            });
        }

        Ok(Self {
            names,
            structs,
            struct_by_name,
        })
    }

    fn struct_name(&self, sdna_nr: i32) -> &str {
        self.structs
            .get(sdna_nr as usize)
            .map(|s| s.name.as_str())
            .unwrap_or("")
    }

    fn field_offset(&self, sdna_nr: i32, base_name: &str) -> Option<usize> {
        let st = self.structs.get(sdna_nr as usize)?;
        for f in &st.fields {
            if let Some(raw_nm) = self.names.get(f.name_idx as usize) {
                let clean = clean_field_name(raw_nm);
                if clean == base_name {
                    return Some(f.offset);
                }
            }
        }
        None
    }

    fn field_offset_by_struct(&self, struct_name: &str, base_name: &str) -> Option<usize> {
        let &idx = self.struct_by_name.get(struct_name)?;
        self.field_offset(idx as i32, base_name)
    }
}

struct BlendFile {
    raw: Vec<u8>,
    ptr_size: usize,
    blocks: Vec<Block>,
    id_map: HashMap<u64, usize>,
    data_fallback: HashMap<u64, usize>,
    dna: Dna,
}

impl BlendFile {
    fn open(path: &Path) -> Result<Self, String> {
        let mut f = File::open(path).map_err(|e| format!("Failed to open .blend: {e}"))?;
        let meta_len = f.metadata().map(|m| m.len() as usize).unwrap_or(0);
        let mut magic = [0u8; 4];
        f.read_exact(&mut magic)
            .map_err(|e| format!("Failed to read .blend header: {e}"))?;

        let mut f_reopen = File::open(path).map_err(|e| format!("Failed to reopen .blend: {e}"))?;
        let raw = if magic == [0x28, 0xb5, 0x2f, 0xfd] {
            let mut out = Vec::with_capacity(meta_len.saturating_mul(2).max(1024 * 1024));
            let mut dec = zstd::stream::read::Decoder::new(f_reopen)
                .map_err(|e| format!("Zstd init error: {e}"))?;
            dec.read_to_end(&mut out)
                .map_err(|e| format!("Zstd decode error: {e}"))?;
            out
        } else {
            let mut out = Vec::with_capacity(meta_len);
            f_reopen
                .read_to_end(&mut out)
                .map_err(|e| format!("Read error: {e}"))?;
            out
        };

        if raw.len() < 12 || &raw[0..7] != b"BLENDER" {
            return Err("Not a valid .blend file".into());
        }

        let is_v5 = raw.len() >= 17 && &raw[7..9] == b"17";
        let (mut off, ptr_size, big_endian, bhead_v5) = if is_v5 {
            let ps = if raw[9] == b'-' { 8 } else { 4 };
            let be = raw[12] == b'V';
            (17usize, ps, be, true)
        } else {
            let ps = if raw[7] == b'_' { 4 } else { 8 };
            let be = raw[8] == b'V';
            (12usize, ps, be, false)
        };
        if big_endian {
            return Err("Big-endian .blend files are not supported".into());
        }

        let bhead_sz = if bhead_v5 {
            32
        } else if ptr_size == 8 {
            24
        } else {
            20
        };

        let mut blocks: Vec<Block> = Vec::with_capacity(4096);
        let mut id_map: HashMap<u64, usize> = HashMap::with_capacity(1024);
        let mut data_fallback: HashMap<u64, usize> = HashMap::with_capacity(4096);
        let mut cur_owner: Option<usize> = None;
        let mut dna_slice: Option<(usize, usize)> = None;

        while off + bhead_sz <= raw.len() {
            let h = &raw[off..off + bhead_sz];
            let code = [h[0], h[1], h[2], h[3]];
            let (sdna_nr, old, len) = if bhead_v5 {
                let sdna = i32::from_le_bytes(h[4..8].try_into().unwrap());
                let old = u64::from_le_bytes(h[8..16].try_into().unwrap());
                let len = i64::from_le_bytes(h[16..24].try_into().unwrap()).max(0) as usize;
                (sdna, old, len)
            } else if ptr_size == 8 {
                let len = i32::from_le_bytes(h[4..8].try_into().unwrap()).max(0) as usize;
                let old = u64::from_le_bytes(h[8..16].try_into().unwrap());
                let sdna = i32::from_le_bytes(h[16..20].try_into().unwrap());
                (sdna, old, len)
            } else {
                let len = i32::from_le_bytes(h[4..8].try_into().unwrap()).max(0) as usize;
                let old = u32::from_le_bytes(h[8..12].try_into().unwrap()) as u64;
                let sdna = i32::from_le_bytes(h[12..16].try_into().unwrap());
                (sdna, old, len)
            };

            off += bhead_sz;
            if off + len > raw.len() {
                break;
            }
            let data_start = off;
            off += len;

            let idx = blocks.len();
            blocks.push(Block {
                code,
                sdna_nr,
                old,
                data_start,
                data_len: len,
                owner_end: idx + 1,
            });

            if code != *b"DATA" {
                cur_owner = Some(idx);
                if old != 0 {
                    id_map.insert(old, idx);
                }
            } else {
                if let Some(own) = cur_owner {
                    blocks[own].owner_end = idx + 1;
                }
                if old != 0 {
                    data_fallback.entry(old).or_insert(idx);
                }
            }

            if code == *b"DNA1" {
                dna_slice = Some((data_start, data_start + len));
            }
            if code == *b"ENDB" {
                break;
            }
        }

        let (ds, de) = dna_slice.ok_or_else(|| "Missing DNA1 block in .blend".to_string())?;
        let dna = Dna::parse(&raw[ds..de], ptr_size)?;

        Ok(Self {
            raw,
            ptr_size,
            blocks,
            id_map,
            data_fallback,
            dna,
        })
    }

    fn block_bytes(&self, idx: usize) -> &[u8] {
        let b = &self.blocks[idx];
        &self.raw[b.data_start..b.data_start + b.data_len]
    }

    fn resolve(&self, owner_idx: usize, ptr: u64) -> Option<usize> {
        if ptr == 0 {
            return None;
        }
        // Check DATA blocks owned directly by this ID first (prevents Blender 5.x temp pointer collisions!)
        let end = self.blocks[owner_idx].owner_end.min(self.blocks.len());
        if owner_idx + 1 < end {
            for i in (owner_idx + 1)..end {
                if self.blocks[i].old == ptr {
                    return Some(i);
                }
            }
        }
        if let Some(&idx) = self.id_map.get(&ptr) {
            return Some(idx);
        }
        self.data_fallback.get(&ptr).copied()
    }

    fn read_ptr(&self, block_idx: usize, off: usize) -> u64 {
        let data = self.block_bytes(block_idx);
        if self.ptr_size == 8 {
            if off + 8 <= data.len() {
                u64::from_le_bytes(data[off..off + 8].try_into().unwrap())
            } else {
                0
            }
        } else if off + 4 <= data.len() {
            u32::from_le_bytes(data[off..off + 4].try_into().unwrap()) as u64
        } else {
            0
        }
    }

    fn read_ptr_slice(&self, slice: &[u8], off: usize) -> u64 {
        if self.ptr_size == 8 {
            if off + 8 <= slice.len() {
                u64::from_le_bytes(slice[off..off + 8].try_into().unwrap())
            } else {
                0
            }
        } else if off + 4 <= slice.len() {
            u32::from_le_bytes(slice[off..off + 4].try_into().unwrap()) as u64
        } else {
            0
        }
    }

    fn id_name(&self, block_idx: usize) -> String {
        let b = &self.blocks[block_idx];
        let data = self.block_bytes(block_idx);
        let Some(off) = self.dna.field_offset(b.sdna_nr, "id") else {
            return String::new();
        };
        let Some(name_rel) = self.dna.field_offset_by_struct("ID", "name") else {
            return String::new();
        };
        let start = off + name_rel;
        if start + 2 >= data.len() {
            return String::new();
        }
        let slice = &data[start..data.len().min(start + 258)];
        let raw_s = cstr(slice);
        // Strip 2-byte ID prefix (e.g., "OB", "ME", "MA", "IM")
        raw_s.get(2..).unwrap_or(raw_s).to_string()
    }
}

fn align4(v: usize) -> usize {
    (v + 3) & !3
}

fn read_i32_le(buf: &[u8], pos: &mut usize) -> Result<i32, String> {
    if *pos + 4 > buf.len() {
        return Err("Unexpected EOF in DNA".into());
    }
    let v = i32::from_le_bytes(buf[*pos..*pos + 4].try_into().unwrap());
    *pos += 4;
    Ok(v)
}

fn read_cstr_list(buf: &[u8], pos: &mut usize, tag: &[u8; 4]) -> Result<Vec<String>, String> {
    if *pos + 8 > buf.len() || &buf[*pos..*pos + 4] != tag {
        return Err(format!("Missing {:?} in DNA1", tag));
    }
    *pos += 4;
    let cnt = read_i32_le(buf, pos)? as usize;
    let mut out = Vec::with_capacity(cnt);
    for _ in 0..cnt {
        let start = *pos;
        let end = buf[start..]
            .iter()
            .position(|&b| b == 0)
            .map(|p| start + p)
            .ok_or_else(|| "Unterminated DNA string".to_string())?;
        out.push(String::from_utf8_lossy(&buf[start..end]).into_owned());
        *pos = end + 1;
    }
    *pos = align4(*pos);
    Ok(out)
}

fn parse_array_len(name: &str) -> usize {
    let mut total = 1usize;
    let mut rest = name;
    while let Some(open) = rest.find('[') {
        let after = &rest[open + 1..];
        if let Some(close) = after.find(']') {
            if let Ok(n) = after[..close].parse::<usize>() {
                total *= n;
            }
            rest = &after[close + 1..];
        } else {
            break;
        }
    }
    total
}

fn clean_field_name(raw: &str) -> &str {
    let s = raw.trim_start_matches('*');
    if let Some(idx) = s.find('[') {
        &s[..idx]
    } else if let Some(idx) = s.find('(') {
        s[..idx].trim_end_matches(')')
    } else {
        s
    }
}

fn cstr(slice: &[u8]) -> &str {
    let end = slice.iter().position(|&b| b == 0).unwrap_or(slice.len());
    std::str::from_utf8(&slice[..end]).unwrap_or("")
}

fn r_i16(d: &[u8], o: usize) -> i16 {
    if o + 2 <= d.len() {
        i16::from_le_bytes([d[o], d[o + 1]])
    } else {
        0
    }
}
fn r_i32(d: &[u8], o: usize) -> i32 {
    if o + 4 <= d.len() {
        i32::from_le_bytes(d[o..o + 4].try_into().unwrap())
    } else {
        0
    }
}
fn r_f32(d: &[u8], o: usize) -> f32 {
    if o + 4 <= d.len() {
        f32::from_le_bytes(d[o..o + 4].try_into().unwrap())
    } else {
        0.0
    }
}
fn r_vec3(d: &[u8], o: usize) -> Vec3 {
    Vec3::new(r_f32(d, o), r_f32(d, o + 4), r_f32(d, o + 8))
}

#[derive(Clone, Copy)]
struct TexRef {
    img_block_idx: usize,
    is_srgb: bool,
    max_dim: u32,
}

struct ExtractedMat {
    base_color: [f32; 4],
    roughness: f32,
    metallic: f32,
    base_img: Option<usize>,
    rough_img: Option<usize>,
    metal_img: Option<usize>,
    uv_name: Option<String>,
}

fn collect_pose_widgets(bf: &BlendFile) -> HashSet<u64> {
    let mut widgets = HashSet::new();
    let Some(pose_off) = bf.dna.field_offset_by_struct("Object", "pose") else {
        return widgets;
    };
    let Some(chanbase_off) = bf.dna.field_offset_by_struct("bPose", "chanbase") else {
        return widgets;
    };
    let Some(next_off) = bf.dna.field_offset_by_struct("bPoseChannel", "next") else {
        return widgets;
    };
    let Some(custom_off) = bf.dna.field_offset_by_struct("bPoseChannel", "custom") else {
        return widgets;
    };

    for (ob_idx, b) in bf.blocks.iter().enumerate() {
        if b.code != *b"OB\x00\x00" {
            continue;
        }
        let pose_ptr = bf.read_ptr(ob_idx, pose_off);
        let Some(pose_idx) = bf.resolve(ob_idx, pose_ptr) else {
            continue;
        };
        let mut cur = bf.read_ptr(pose_idx, chanbase_off);
        let mut steps = 0usize;
        while cur != 0 && steps < 10_000 {
            steps += 1;
            let Some(ch_idx) = bf.resolve(ob_idx, cur) else {
                break;
            };
            let cust = bf.read_ptr(ch_idx, custom_off);
            if cust != 0 {
                widgets.insert(cust);
            }
            cur = bf.read_ptr(ch_idx, next_off);
        }
    }
    widgets
}

fn collect_visible_objects(bf: &BlendFile) -> HashMap<u64, bool> {
    let mut vis = HashMap::new();
    let Some(vl_off) = bf.dna.field_offset_by_struct("Scene", "view_layers") else {
        return vis;
    };
    let Some(lc_first_off) = bf.dna.field_offset_by_struct("ViewLayer", "layer_collections") else {
        return vis;
    };
    let Some(lc_next_off) = bf.dna.field_offset_by_struct("LayerCollection", "next") else {
        return vis;
    };
    let Some(lc_col_off) = bf.dna.field_offset_by_struct("LayerCollection", "collection") else {
        return vis;
    };
    let Some(lc_flag_off) = bf.dna.field_offset_by_struct("LayerCollection", "flag") else {
        return vis;
    };
    let Some(lc_ch_off) = bf.dna.field_offset_by_struct("LayerCollection", "layer_collections") else {
        return vis;
    };
    let Some(col_gobj_off) = bf.dna.field_offset_by_struct("Collection", "gobject") else {
        return vis;
    };
    let Some(col_flag_off) = bf.dna.field_offset_by_struct("Collection", "flag") else {
        return vis;
    };
    let Some(co_next_off) = bf.dna.field_offset_by_struct("CollectionObject", "next") else {
        return vis;
    };
    let Some(co_ob_off) = bf.dna.field_offset_by_struct("CollectionObject", "ob") else {
        return vis;
    };

    fn walk_lc(
        bf: &BlendFile,
        sc_idx: usize,
        mut ptr: u64,
        parent_hidden: bool,
        lc_next_off: usize,
        lc_col_off: usize,
        lc_flag_off: usize,
        lc_ch_off: usize,
        col_gobj_off: usize,
        col_flag_off: usize,
        co_next_off: usize,
        co_ob_off: usize,
        vis: &mut HashMap<u64, bool>,
        depth: usize,
    ) {
        if depth > 64 {
            return;
        }
        let mut guard = 0usize;
        while ptr != 0 && guard < 4096 {
            guard += 1;
            let Some(lc_idx) = bf.resolve(sc_idx, ptr) else {
                break;
            };
            let lc_data = bf.block_bytes(lc_idx);
            let lc_flag = r_i16(lc_data, lc_flag_off);
            let col_ptr = bf.read_ptr(lc_idx, lc_col_off);

            let mut is_hidden = parent_hidden || (lc_flag & 16 != 0); // LAYER_COLLECTION_EXCLUDE
            if let Some(col_idx) = bf.resolve(sc_idx, col_ptr) {
                let cdata = bf.block_bytes(col_idx);
                let cflag = *cdata.get(col_flag_off).unwrap_or(&0);
                if (cflag & 1 != 0) || (cflag & 8 != 0) {
                    // COLLECTION_HIDE_VIEWPORT / COLLECTION_HIDE_RENDER
                    is_hidden = true;
                }
                let mut gptr = bf.read_ptr(col_idx, col_gobj_off);
                let mut oguard = 0usize;
                while gptr != 0 && oguard < 20_000 {
                    oguard += 1;
                    let Some(co_idx) = bf.resolve(col_idx, gptr) else {
                        break;
                    };
                    let ob_ptr = bf.read_ptr(co_idx, co_ob_off);
                    if ob_ptr != 0 {
                        let entry = vis.entry(ob_ptr).or_insert(false);
                        if !is_hidden {
                            *entry = true;
                        }
                    }
                    gptr = bf.read_ptr(co_idx, co_next_off);
                }
            }

            let ch_ptr = bf.read_ptr(lc_idx, lc_ch_off);
            if ch_ptr != 0 {
                walk_lc(
                    bf,
                    sc_idx,
                    ch_ptr,
                    is_hidden,
                    lc_next_off,
                    lc_col_off,
                    lc_flag_off,
                    lc_ch_off,
                    col_gobj_off,
                    col_flag_off,
                    co_next_off,
                    co_ob_off,
                    vis,
                    depth + 1,
                );
            }
            ptr = bf.read_ptr(lc_idx, lc_next_off);
        }
    }

    for (sc_idx, b) in bf.blocks.iter().enumerate() {
        if b.code != *b"SC\x00\x00" {
            continue;
        }
        let vl_ptr = bf.read_ptr(sc_idx, vl_off);
        if let Some(vl_idx) = bf.resolve(sc_idx, vl_ptr) {
            let lc_ptr = bf.read_ptr(vl_idx, lc_first_off);
            walk_lc(
                bf,
                sc_idx,
                lc_ptr,
                false,
                lc_next_off,
                lc_col_off,
                lc_flag_off,
                lc_ch_off,
                col_gobj_off,
                col_flag_off,
                co_next_off,
                co_ob_off,
                &mut vis,
                0,
            );
        }
        break; // Active/first Scene
    }
    vis
}

fn object_local_mat4(bf: &BlendFile, ob_idx: usize) -> Mat4 {
    let d = bf.block_bytes(ob_idx);
    let get = |name: &str| bf.dna.field_offset_by_struct("Object", name);

    let loc = get("loc").map(|o| r_vec3(d, o)).unwrap_or(Vec3::ZERO)
        + get("dloc").map(|o| r_vec3(d, o)).unwrap_or(Vec3::ZERO);

    let scale = get("size").map(|o| r_vec3(d, o)).unwrap_or(Vec3::ONE)
        * get("dscale").map(|o| r_vec3(d, o)).unwrap_or(Vec3::ONE);

    let rotmode = get("rotmode").map(|o| r_i16(d, o)).unwrap_or(1);

    let rot_q = if rotmode == 0 {
        let q = get("quat")
            .map(|o| Quat::from_xyzw(r_f32(d, o + 4), r_f32(d, o + 8), r_f32(d, o + 12), r_f32(d, o)))
            .unwrap_or(Quat::IDENTITY);
        let dq = get("dquat")
            .map(|o| Quat::from_xyzw(r_f32(d, o + 4), r_f32(d, o + 8), r_f32(d, o + 12), r_f32(d, o)))
            .unwrap_or(Quat::IDENTITY);
        (dq * q).normalize()
    } else if rotmode == -1 {
        let ax = get("rotAxis").map(|o| r_vec3(d, o)).unwrap_or(Vec3::Y);
        let ang = get("rotAngle").map(|o| r_f32(d, o)).unwrap_or(0.0);
        if ax.length_squared() > 1e-10 {
            Quat::from_axis_angle(ax.normalize(), ang)
        } else {
            Quat::IDENTITY
        }
    } else {
        let r = get("rot").map(|o| r_vec3(d, o)).unwrap_or(Vec3::ZERO);
        let dr = get("drot").map(|o| r_vec3(d, o)).unwrap_or(Vec3::ZERO);
        let rx = Mat3::from_rotation_x(r.x);
        let ry = Mat3::from_rotation_y(r.y);
        let rz = Mat3::from_rotation_z(r.z);
        let m = match rotmode {
            2 => ry * rz * rx, // XZY: R_y * R_z * R_x
            3 => rz * rx * ry, // YXZ: R_z * R_x * R_y
            4 => rx * rz * ry, // YZX: R_x * R_z * R_y
            5 => ry * rx * rz, // ZXY: R_y * R_x * R_z
            6 => rx * ry * rz, // ZYX: R_x * R_y * R_z
            _ => rz * ry * rx, // XYZ: R_z * R_y * R_x
        };
        let dm = Mat3::from_rotation_z(dr.z) * Mat3::from_rotation_y(dr.y) * Mat3::from_rotation_x(dr.x);
        Quat::from_mat3(&(dm * m)).normalize()
    };

    Mat4::from_translation(loc) * Mat4::from_quat(rot_q) * Mat4::from_scale(scale)
}

fn object_world_mat4(
    bf: &BlendFile,
    ob_idx: usize,
    cache: &mut HashMap<usize, Mat4>,
    depth: usize,
) -> Mat4 {
    if let Some(&m) = cache.get(&ob_idx) {
        return m;
    }
    if depth > 64 {
        return Mat4::IDENTITY;
    }
    let local = object_local_mat4(bf, ob_idx);
    let par_ptr = bf
        .dna
        .field_offset_by_struct("Object", "parent")
        .map(|o| bf.read_ptr(ob_idx, o))
        .unwrap_or(0);

    let world = if let Some(par_idx) = bf.resolve(ob_idx, par_ptr) {
        let par_world = object_world_mat4(bf, par_idx, cache, depth + 1);
        let d = bf.block_bytes(ob_idx);
        let pinv = if let Some(po) = bf.dna.field_offset_by_struct("Object", "parentinv") {
            let mut cols = [0.0f32; 16];
            for (i, c) in cols.iter_mut().enumerate() {
                *c = r_f32(d, po + i * 4);
            }
            Mat4::from_cols_array(&cols)
        } else {
            Mat4::IDENTITY
        };
        par_world * pinv * local
    } else {
        local
    };

    cache.insert(ob_idx, world);
    world
}

fn extract_material_by_idx(bf: &BlendFile, mat_idx: usize) -> ExtractedMat {
    let mut base_color = [0.80f32, 0.80, 0.80, 1.0];
    let mut roughness = 0.50f32;
    let mut metallic = 0.0f32;
    let mut base_img: Option<usize> = None;
    let mut rough_img: Option<usize> = None;
    let mut metal_img: Option<usize> = None;
    let mut uv_name: Option<String> = None;

    let d = bf.block_bytes(mat_idx);
    let use_nodes = bf
        .dna
        .field_offset_by_struct("Material", "use_nodes")
        .and_then(|o| d.get(o).copied())
        .unwrap_or(0);
    let nt_ptr = bf
        .dna
        .field_offset_by_struct("Material", "nodetree")
        .map(|o| bf.read_ptr(mat_idx, o))
        .unwrap_or(0);

    if use_nodes != 0 {
        if let Some(nt_idx) = bf.resolve(mat_idx, nt_ptr) {
            let nodes_off = bf.dna.field_offset_by_struct("bNodeTree", "nodes").unwrap_or(528);
            let links_off = bf.dna.field_offset_by_struct("bNodeTree", "links").unwrap_or(544);

            let n_next = bf.dna.field_offset_by_struct("bNode", "next").unwrap_or(0);
            let n_in = bf.dna.field_offset_by_struct("bNode", "inputs").unwrap_or(16);
            let n_idname = bf.dna.field_offset_by_struct("bNode", "idname").unwrap_or(120);
            let n_id = bf.dna.field_offset_by_struct("bNode", "id").unwrap_or(216);
            let n_storage = bf.dna.field_offset_by_struct("bNode", "storage").unwrap_or(224);

            let s_next = bf.dna.field_offset_by_struct("bNodeSocket", "next").unwrap_or(0);
            let s_name = bf.dna.field_offset_by_struct("bNodeSocket", "name").unwrap_or(88);
            let s_dv = bf
                .dna
                .field_offset_by_struct("bNodeSocket", "default_value")
                .unwrap_or(240);

            let l_next = bf.dna.field_offset_by_struct("bNodeLink", "next").unwrap_or(0);
            let l_fn = bf.dna.field_offset_by_struct("bNodeLink", "fromnode").unwrap_or(16);
            let l_ts = bf.dna.field_offset_by_struct("bNodeLink", "tosock").unwrap_or(40);

            struct NodeInfo {
                idx: usize,
                idname: String,
                img_idx: Option<usize>,
                uv_map: Option<String>,
                inputs: Vec<(u64, String, usize)>, // (sock_ptr, name, sock_blk_idx)
            }

            let mut nodes: HashMap<u64, NodeInfo> = HashMap::new();
            let mut bsdf_ptr: Option<u64> = None;
            let mut fallback_ptr: Option<u64> = None;

            let mut cur_n = bf.read_ptr(nt_idx, nodes_off);
            let mut nguard = 0usize;
            while cur_n != 0 && nguard < 1024 {
                nguard += 1;
                let Some(ni) = bf.resolve(nt_idx, cur_n) else {
                    break;
                };
                let nd = bf.block_bytes(ni);
                let idname = cstr(&nd[n_idname..nd.len().min(n_idname + 64)]).to_string();

                let id_ptr = bf.read_ptr(ni, n_id);
                let img_idx = bf
                    .resolve(nt_idx, id_ptr)
                    .filter(|&ii| bf.blocks[ii].code == *b"IM\x00\x00");

                let mut uv_map = None;
                if idname == "ShaderNodeUVMap" {
                    let st_ptr = bf.read_ptr(ni, n_storage);
                    if let Some(si) = bf.resolve(nt_idx, st_ptr) {
                        if let Some(uoff) = bf.dna.field_offset_by_struct("NodeShaderUVMap", "uv_map") {
                            let sd = bf.block_bytes(si);
                            let nm = cstr(&sd[uoff..sd.len().min(uoff + 68)]);
                            if !nm.is_empty() {
                                uv_map = Some(nm.to_string());
                            }
                        }
                    }
                }

                let mut inputs = Vec::new();
                let mut cur_s = bf.read_ptr(ni, n_in);
                let mut sguard = 0usize;
                while cur_s != 0 && sguard < 128 {
                    sguard += 1;
                    let Some(si) = bf.resolve(nt_idx, cur_s) else {
                        break;
                    };
                    let sd = bf.block_bytes(si);
                    let sn = cstr(&sd[s_name..sd.len().min(s_name + 64)]).to_string();
                    inputs.push((cur_s, sn, si));
                    cur_s = bf.read_ptr(si, s_next);
                }

                if idname == "ShaderNodeBsdfPrincipled" && bsdf_ptr.is_none() {
                    bsdf_ptr = Some(cur_n);
                } else if (idname == "ShaderNodeBsdfDiffuse" || idname == "ShaderNodeEmission")
                    && fallback_ptr.is_none()
                {
                    fallback_ptr = Some(cur_n);
                }

                nodes.insert(
                    cur_n,
                    NodeInfo {
                        idx: ni,
                        idname,
                        img_idx,
                        uv_map,
                        inputs,
                    },
                );
                cur_n = bf.read_ptr(ni, n_next);
            }

            // Build to_sock -> from_node map from links
            let mut link_to_from: HashMap<u64, u64> = HashMap::new();
            let mut cur_l = bf.read_ptr(nt_idx, links_off);
            let mut lguard = 0usize;
            while cur_l != 0 && lguard < 4096 {
                lguard += 1;
                let Some(li) = bf.resolve(nt_idx, cur_l) else {
                    break;
                };
                let fnode = bf.read_ptr(li, l_fn);
                let tsock = bf.read_ptr(li, l_ts);
                if fnode != 0 && tsock != 0 {
                    link_to_from.entry(tsock).or_insert(fnode);
                }
                cur_l = bf.read_ptr(li, l_next);
            }

            fn find_tex_node<'a>(
                sock_ptr: u64,
                nodes: &'a HashMap<u64, NodeInfo>,
                links: &HashMap<u64, u64>,
                visited: &mut HashSet<u64>,
                depth: usize,
            ) -> Option<&'a NodeInfo> {
                if depth > 16 {
                    return None;
                }
                let &fnode_ptr = links.get(&sock_ptr)?;
                if !visited.insert(fnode_ptr) {
                    return None;
                }
                let node = nodes.get(&fnode_ptr)?;
                if node.idname == "ShaderNodeTexImage" && node.img_idx.is_some() {
                    return Some(node);
                }
                for (in_s, _, _) in &node.inputs {
                    if let Some(found) = find_tex_node(*in_s, nodes, links, visited, depth + 1) {
                        return Some(found);
                    }
                }
                None
            }

            fn find_uv_map(
                node: &NodeInfo,
                nodes: &HashMap<u64, NodeInfo>,
                links: &HashMap<u64, u64>,
                visited: &mut HashSet<u64>,
                depth: usize,
            ) -> Option<String> {
                if depth > 16 {
                    return None;
                }
                for (in_s, sname, _) in &node.inputs {
                    if node.idname == "ShaderNodeTexImage" && sname != "Vector" {
                        continue;
                    }
                    if let Some(&fnode_ptr) = links.get(in_s) {
                        if !visited.insert(fnode_ptr) {
                            continue;
                        }
                        if let Some(fn_info) = nodes.get(&fnode_ptr) {
                            if fn_info.idname == "ShaderNodeUVMap" && fn_info.uv_map.is_some() {
                                return fn_info.uv_map.clone();
                            }
                            if let Some(found) = find_uv_map(fn_info, nodes, links, visited, depth + 1) {
                                return Some(found);
                            }
                        }
                    }
                }
                None
            }

            if let Some(target_ptr) = bsdf_ptr.or(fallback_ptr) {
                if let Some(bsdf) = nodes.get(&target_ptr) {
                    let read_dv_rgba = |sock_idx: usize| -> Option<[f32; 4]> {
                        let dvp = bf.read_ptr(sock_idx, s_dv);
                        let dvi = bf.resolve(nt_idx, dvp)?;
                        let dvd = bf.block_bytes(dvi);
                        if dvd.len() >= 16 {
                            Some([r_f32(dvd, 0), r_f32(dvd, 4), r_f32(dvd, 8), r_f32(dvd, 12)])
                        } else {
                            None
                        }
                    };
                    let read_dv_float = |sock_idx: usize| -> Option<f32> {
                        let dvp = bf.read_ptr(sock_idx, s_dv);
                        let dvi = bf.resolve(nt_idx, dvp)?;
                        let dvd = bf.block_bytes(dvi);
                        let val_off = bf
                            .dna
                            .field_offset(bf.blocks[dvi].sdna_nr, "value")
                            .unwrap_or(4);
                        if val_off + 4 <= dvd.len() {
                            Some(r_f32(dvd, val_off))
                        } else {
                            None
                        }
                    };

                    for (sp, sname, sidx) in &bsdf.inputs {
                        match sname.as_str() {
                            "Base Color" | "Color" => {
                                let mut vis = HashSet::new();
                                if let Some(tn) = find_tex_node(*sp, &nodes, &link_to_from, &mut vis, 0) {
                                    base_img = tn.img_idx;
                                    base_color = [1.0, 1.0, 1.0, 1.0];
                                    let mut uvis = HashSet::new();
                                    uv_name = find_uv_map(tn, &nodes, &link_to_from, &mut uvis, 0);
                                } else if let Some(c) = read_dv_rgba(*sidx) {
                                    base_color = c;
                                }
                            }
                            "Roughness" => {
                                let mut vis = HashSet::new();
                                if let Some(tn) = find_tex_node(*sp, &nodes, &link_to_from, &mut vis, 0) {
                                    rough_img = tn.img_idx;
                                } else if let Some(v) = read_dv_float(*sidx) {
                                    roughness = v;
                                }
                            }
                            "Metallic" => {
                                let mut vis = HashSet::new();
                                if let Some(tn) = find_tex_node(*sp, &nodes, &link_to_from, &mut vis, 0) {
                                    metal_img = tn.img_idx;
                                } else if let Some(v) = read_dv_float(*sidx) {
                                    metallic = v;
                                }
                            }
                            _ => {}
                        }
                    }
                    let _ = bsdf.idx;
                }
            }
            return ExtractedMat {
                base_color,
                roughness,
                metallic,
                base_img,
                rough_img,
                metal_img,
                uv_name,
            };
        }
    }

    // Legacy / non-node material fields
    if let Some(o) = bf.dna.field_offset_by_struct("Material", "r") {
        base_color[0] = r_f32(d, o);
    }
    if let Some(o) = bf.dna.field_offset_by_struct("Material", "g") {
        base_color[1] = r_f32(d, o);
    }
    if let Some(o) = bf.dna.field_offset_by_struct("Material", "b") {
        base_color[2] = r_f32(d, o);
    }
    if let Some(o) = bf.dna.field_offset_by_struct("Material", "a") {
        base_color[3] = r_f32(d, o);
    }
    if let Some(o) = bf.dna.field_offset_by_struct("Material", "roughness") {
        roughness = r_f32(d, o);
    }
    if let Some(o) = bf.dna.field_offset_by_struct("Material", "metallic") {
        metallic = r_f32(d, o);
    }

    ExtractedMat {
        base_color,
        roughness,
        metallic,
        base_img,
        rough_img,
        metal_img,
        uv_name,
    }
}

fn read_packed_image_bytes(bf: &BlendFile, img_idx: usize, blend_dir: &Path) -> Option<Vec<u8>> {
    let pf_off = bf.dna.field_offset_by_struct("Image", "packedfile").unwrap_or(1504);
    let pfs_off = bf.dna.field_offset_by_struct("Image", "packedfiles").unwrap_or(1512);
    let name_off = bf.dna.field_offset_by_struct("Image", "name").unwrap_or(416);

    let extract_pf = |pf_ptr: u64| -> Option<Vec<u8>> {
        let pfi = bf.resolve(img_idx, pf_ptr)?;
        let pfd = bf.block_bytes(pfi);
        let sz_off = bf.dna.field_offset_by_struct("PackedFile", "size").unwrap_or(0);
        let dp_off = bf.dna.field_offset_by_struct("PackedFile", "data").unwrap_or(8);
        let sz = r_i32(pfd, sz_off);
        if sz <= 0 {
            return None;
        }
        let dptr = bf.read_ptr(pfi, dp_off);
        let di = bf.resolve(img_idx, dptr)?;
        let raw = bf.block_bytes(di);
        let take = (sz as usize).min(raw.len());
        Some(raw[..take].to_vec())
    };

    let direct_pf = bf.read_ptr(img_idx, pf_off);
    if let Some(bytes) = extract_pf(direct_pf) {
        return Some(bytes);
    }

    let ipf_ptr = bf.read_ptr(img_idx, pfs_off);
    if let Some(ipf_idx) = bf.resolve(img_idx, ipf_ptr) {
        let pf_rel = bf
            .dna
            .field_offset_by_struct("ImagePackedFile", "packedfile")
            .unwrap_or(16);
        let pf_ptr = bf.read_ptr(ipf_idx, pf_rel);
        if let Some(bytes) = extract_pf(pf_ptr) {
            return Some(bytes);
        }
    }

    // Fallback: external relative image path next to .blend
    let idata = bf.block_bytes(img_idx);
    if name_off < idata.len() {
        let rel = cstr(&idata[name_off..idata.len().min(name_off + 1024)]);
        let clean = rel.strip_prefix("//").unwrap_or(rel);
        if !clean.is_empty() {
            let p = Path::new(clean);
            let cand = if p.is_absolute() {
                p.to_path_buf()
            } else {
                blend_dir.join(clean)
            };
            if cand.is_file() {
                if let Ok(bytes) = fs::read(cand) {
                    return Some(bytes);
                }
            }
        }
    }

    None
}

struct MeshGeom {
    positions: Vec<[f32; 3]>,
    poly_offsets: Vec<i32>,
    corner_verts: Vec<i32>,
    mat_indices: Vec<i32>,
    sharp_faces: Option<Vec<u8>>,
    uv_layers: HashMap<String, Vec<[f32; 2]>>,
    default_uv_name: Option<String>,
}

fn read_attr_array_bytes<'a>(
    bf: &'a BlendFile,
    mesh_idx: usize,
    attr_data_ptr: u64,
) -> Option<(&'a [u8], bool)> {
    let db_idx = bf.resolve(mesh_idx, attr_data_ptr)?;
    let sname = bf.dna.struct_name(bf.blocks[db_idx].sdna_nr);
    if sname == "AttributeArray" {
        let d_off = bf
            .dna
            .field_offset_by_struct("AttributeArray", "data")
            .unwrap_or(0);
        let s_off = bf
            .dna
            .field_offset_by_struct("AttributeArray", "is_single")
            .unwrap_or(24);
        let is_single = bf.block_bytes(db_idx).get(s_off).copied().unwrap_or(0) != 0;
        let arr_ptr = bf.read_ptr(db_idx, d_off);
        let arr_idx = bf.resolve(mesh_idx, arr_ptr)?;
        Some((bf.block_bytes(arr_idx), is_single))
    } else if sname == "AttributeSingle" {
        let d_off = bf
            .dna
            .field_offset_by_struct("AttributeSingle", "data")
            .unwrap_or(0);
        let val_ptr = bf.read_ptr(db_idx, d_off);
        let val_idx = bf.resolve(mesh_idx, val_ptr)?;
        Some((bf.block_bytes(val_idx), true))
    } else {
        None
    }
}

fn extract_mesh_geom(bf: &BlendFile, mesh_idx: usize) -> Option<MeshGeom> {
    let md = bf.block_bytes(mesh_idx);
    let totvert = bf
        .dna
        .field_offset_by_struct("Mesh", "totvert")
        .map(|o| r_i32(md, o).max(0) as usize)
        .unwrap_or(0);
    let totpoly = bf
        .dna
        .field_offset_by_struct("Mesh", "totpoly")
        .map(|o| r_i32(md, o).max(0) as usize)
        .unwrap_or(0);
    let totloop = bf
        .dna
        .field_offset_by_struct("Mesh", "totloop")
        .map(|o| r_i32(md, o).max(0) as usize)
        .unwrap_or(0);
    if totvert == 0 || totpoly == 0 || totloop == 0 {
        return None;
    }

    let read_mesh_str_attr = |field_name: &str| -> Option<String> {
        let foff = bf.dna.field_offset_by_struct("Mesh", field_name)?;
        let ptr = bf.read_ptr(mesh_idx, foff);
        let bi = bf.resolve(mesh_idx, ptr)?;
        let s = cstr(bf.block_bytes(bi));
        if s.is_empty() {
            None
        } else {
            Some(s.to_string())
        }
    };

    let active_uv = read_mesh_str_attr("active_uv_map_attribute");
    let default_uv = read_mesh_str_attr("default_uv_map_attribute");

    let mut positions: Vec<[f32; 3]> = Vec::new();
    let mut poly_offsets: Vec<i32> = Vec::new();
    let mut corner_verts: Vec<i32> = Vec::new();
    let mut mat_indices: Vec<i32> = Vec::new();
    let mut sharp_faces: Option<Vec<u8>> = None;
    let mut uv_layers: HashMap<String, Vec<[f32; 2]>> = HashMap::new();
    let mut first_uv_name: Option<String> = None;

    // 1. Read poly_offset_indices (Blender 4.0+ & 5.x)
    if let Some(po_off) = bf.dna.field_offset_by_struct("Mesh", "poly_offset_indices") {
        let po_ptr = bf.read_ptr(mesh_idx, po_off);
        if let Some(po_idx) = bf.resolve(mesh_idx, po_ptr) {
            let bytes = bf.block_bytes(po_idx);
            let need = (totpoly + 1) * 4;
            if bytes.len() >= need {
                poly_offsets.reserve(totpoly + 1);
                for i in 0..=totpoly {
                    poly_offsets.push(r_i32(bytes, i * 4));
                }
            }
        }
    }

    // 2. Blender 5.0+ AttributeStorage path
    if let Some(as_off) = bf.dna.field_offset_by_struct("Mesh", "attribute_storage") {
        let attr_ptr = bf.read_ptr(mesh_idx, as_off);
        let attr_num = r_i32(md, as_off + bf.ptr_size).max(0) as usize;
        if attr_num > 0 {
            if let Some(ap_idx) = bf.resolve(mesh_idx, attr_ptr) {
                let ap_bytes = bf.block_bytes(ap_idx);
                let as_sz = bf
                    .dna
                    .struct_by_name
                    .get("Attribute")
                    .map(|&si| bf.dna.structs[si].size)
                    .unwrap_or(24);
                let nm_off = bf.dna.field_offset_by_struct("Attribute", "name").unwrap_or(0);
                let dt_off = bf
                    .dna
                    .field_offset_by_struct("Attribute", "data_type")
                    .unwrap_or(8);
                let dom_off = bf
                    .dna
                    .field_offset_by_struct("Attribute", "domain")
                    .unwrap_or(10);
                let dp_off = bf.dna.field_offset_by_struct("Attribute", "data").unwrap_or(16);

                for i in 0..attr_num {
                    let ao = i * as_sz;
                    if ao + as_sz > ap_bytes.len() {
                        break;
                    }
                    let slice = &ap_bytes[ao..ao + as_sz];
                    let np = bf.read_ptr_slice(slice, nm_off);
                    let Some(nb_idx) = bf.resolve(mesh_idx, np) else {
                        continue;
                    };
                    let aname = cstr(bf.block_bytes(nb_idx)).to_string();
                    let dt = r_i16(slice, dt_off);
                    let dom = slice[dom_off];
                    let dp = bf.read_ptr_slice(slice, dp_off);
                    let Some((raw, is_single)) = read_attr_array_bytes(bf, mesh_idx, dp) else {
                        continue;
                    };

                    if aname == "position" && dt == 7 && dom == 0 && !is_single && raw.len() >= totvert * 12
                    {
                        positions.reserve(totvert);
                        for v in 0..totvert {
                            let o = v * 12;
                            positions.push([r_f32(raw, o), r_f32(raw, o + 4), r_f32(raw, o + 8)]);
                        }
                    } else if aname == ".corner_vert" && dt == 3 && dom == 3 && !is_single && raw.len() >= totloop * 4
                    {
                        corner_verts.reserve(totloop);
                        for l in 0..totloop {
                            corner_verts.push(r_i32(raw, l * 4));
                        }
                    } else if aname == "material_index" && dom == 2 && dt == 3 {
                        if is_single && raw.len() >= 4 {
                            mat_indices = vec![r_i32(raw, 0); totpoly];
                        } else if raw.len() >= totpoly * 4 {
                            mat_indices.reserve(totpoly);
                            for p in 0..totpoly {
                                mat_indices.push(r_i32(raw, p * 4));
                            }
                        }
                    } else if aname == "sharp_face" && dom == 2 && dt == 0 {
                        if is_single && !raw.is_empty() {
                            sharp_faces = Some(vec![raw[0]; totpoly]);
                        } else if raw.len() >= totpoly {
                            sharp_faces = Some(raw[..totpoly].to_vec());
                        }
                    } else if dt == 6 && dom == 3 && !is_single && raw.len() >= totloop * 8 {
                        let mut uvs = Vec::with_capacity(totloop);
                        for l in 0..totloop {
                            let o = l * 8;
                            uvs.push([r_f32(raw, o), 1.0 - r_f32(raw, o + 4)]);
                        }
                        if first_uv_name.is_none() {
                            first_uv_name = Some(aname.clone());
                        }
                        uv_layers.insert(aname, uvs);
                    }
                }
            }
        }
    }

    // 3. Blender 3.x / 4.x CustomData fallback (if positions or corner_verts missing)
    if positions.is_empty() || corner_verts.is_empty() {
        let parse_cd = |cd_field: &str,
                        positions: &mut Vec<[f32; 3]>,
                        corner_verts: &mut Vec<i32>,
                        mat_indices: &mut Vec<i32>,
                        sharp_faces: &mut Option<Vec<u8>>,
                        uv_layers: &mut HashMap<String, Vec<[f32; 2]>>,
                        first_uv_name: &mut Option<String>| {
            let Some(cd_off) = bf.dna.field_offset_by_struct("Mesh", cd_field) else {
                return;
            };
            let layers_ptr = bf.read_ptr(mesh_idx, cd_off);
            let totlayer_rel = bf
                .dna
                .field_offset_by_struct("CustomData", "totlayer")
                .unwrap_or(220);
            let totlayer = r_i32(md, cd_off + totlayer_rel).max(0) as usize;
            if totlayer == 0 {
                return;
            }
            let Some(lblk) = bf.resolve(mesh_idx, layers_ptr) else {
                return;
            };
            let lbytes = bf.block_bytes(lblk);
            let lsz = bf
                .dna
                .struct_by_name
                .get("CustomDataLayer")
                .map(|&si| bf.dna.structs[si].size)
                .unwrap_or(112);
            let t_off = bf.dna.field_offset_by_struct("CustomDataLayer", "type").unwrap_or(0);
            let n_off = bf.dna.field_offset_by_struct("CustomDataLayer", "name").unwrap_or(24);
            let d_off = bf.dna.field_offset_by_struct("CustomDataLayer", "data").unwrap_or(96);

            for i in 0..totlayer {
                let lo = i * lsz;
                if lo + lsz > lbytes.len() {
                    break;
                }
                let ls = &lbytes[lo..lo + lsz];
                let ltype = r_i32(ls, t_off);
                let lname = cstr(&ls[n_off..ls.len().min(n_off + 68)]).to_string();
                let dp = bf.read_ptr_slice(ls, d_off);
                let Some(db) = bf.resolve(mesh_idx, dp) else {
                    continue;
                };
                let raw = bf.block_bytes(db);

                if cd_field == "vdata" && (lname == "position" || ltype == 48) && positions.is_empty() && raw.len() >= totvert * 12 {
                    for v in 0..totvert {
                        let o = v * 12;
                        positions.push([r_f32(raw, o), r_f32(raw, o + 4), r_f32(raw, o + 8)]);
                    }
                } else if cd_field == "vdata" && ltype == 0 && positions.is_empty() {
                    // Legacy MVert (20+ bytes, co at +0)
                    let mv_sz = bf.dna.struct_by_name.get("MVert").map(|&si| bf.dna.structs[si].size).unwrap_or(20);
                    if mv_sz >= 12 && raw.len() >= totvert * mv_sz {
                        for v in 0..totvert {
                            let o = v * mv_sz;
                            positions.push([r_f32(raw, o), r_f32(raw, o + 4), r_f32(raw, o + 8)]);
                        }
                    }
                } else if cd_field == "ldata" && lname == ".corner_vert" && corner_verts.is_empty() && raw.len() >= totloop * 4 {
                    for l in 0..totloop {
                        corner_verts.push(r_i32(raw, l * 4));
                    }
                } else if cd_field == "ldata" && ltype == 47 && raw.len() >= totloop * 8 {
                    let mut uvs = Vec::with_capacity(totloop);
                    for l in 0..totloop {
                        let o = l * 8;
                        uvs.push([r_f32(raw, o), 1.0 - r_f32(raw, o + 4)]);
                    }
                    if first_uv_name.is_none() {
                        *first_uv_name = Some(lname.clone());
                    }
                    uv_layers.entry(lname).or_insert(uvs);
                } else if cd_field == "ldata" && ltype == 16 && raw.len() >= totloop * 12 {
                    // Legacy MLoopUV (uv[2] at +0, flag int at +8 -> 12 bytes)
                    let mut uvs = Vec::with_capacity(totloop);
                    for l in 0..totloop {
                        let o = l * 12;
                        uvs.push([r_f32(raw, o), 1.0 - r_f32(raw, o + 4)]);
                    }
                    if first_uv_name.is_none() {
                        *first_uv_name = Some(lname.clone());
                    }
                    uv_layers.entry(lname).or_insert(uvs);
                } else if cd_field == "pdata" && lname == "material_index" && mat_indices.is_empty() && raw.len() >= totpoly * 4 {
                    for p in 0..totpoly {
                        mat_indices.push(r_i32(raw, p * 4));
                    }
                } else if cd_field == "pdata" && lname == "sharp_face" && sharp_faces.is_none() && raw.len() >= totpoly {
                    *sharp_faces = Some(raw[..totpoly].to_vec());
                }
            }
        };

        parse_cd(
            "vdata",
            &mut positions,
            &mut corner_verts,
            &mut mat_indices,
            &mut sharp_faces,
            &mut uv_layers,
            &mut first_uv_name,
        );
        parse_cd(
            "pdata",
            &mut positions,
            &mut corner_verts,
            &mut mat_indices,
            &mut sharp_faces,
            &mut uv_layers,
            &mut first_uv_name,
        );
        parse_cd(
            "ldata",
            &mut positions,
            &mut corner_verts,
            &mut mat_indices,
            &mut sharp_faces,
            &mut uv_layers,
            &mut first_uv_name,
        );
    }

    // Legacy MPoly / MLoop fallback for Blender < 3.4
    if poly_offsets.is_empty() {
        if let Some(mp_off) = bf.dna.field_offset_by_struct("Mesh", "mpoly") {
            let mp_ptr = bf.read_ptr(mesh_idx, mp_off);
            if let Some(mp_blk) = bf.resolve(mesh_idx, mp_ptr) {
                let bytes = bf.block_bytes(mp_blk);
                let sz = bf.dna.struct_by_name.get("MPoly").map(|&si| bf.dna.structs[si].size).unwrap_or(16);
                let ls_off = bf.dna.field_offset_by_struct("MPoly", "loopstart").unwrap_or(0);
                let tl_off = bf.dna.field_offset_by_struct("MPoly", "totloop").unwrap_or(4);
                let mi_off = bf.dna.field_offset_by_struct("MPoly", "mat_nr").unwrap_or(8);
                if bytes.len() >= totpoly * sz {
                    poly_offsets.reserve(totpoly + 1);
                    let need_mi = mat_indices.is_empty();
                    for p in 0..totpoly {
                        let o = p * sz;
                        let ls = r_i32(bytes, o + ls_off);
                        poly_offsets.push(ls);
                        if need_mi {
                            mat_indices.push(r_i16(bytes, o + mi_off) as i32);
                        }
                        if p + 1 == totpoly {
                            let tl = r_i32(bytes, o + tl_off);
                            poly_offsets.push(ls + tl);
                        }
                    }
                }
            }
        }
    }
    if corner_verts.is_empty() {
        if let Some(ml_off) = bf.dna.field_offset_by_struct("Mesh", "mloop") {
            let ml_ptr = bf.read_ptr(mesh_idx, ml_off);
            if let Some(ml_blk) = bf.resolve(mesh_idx, ml_ptr) {
                let bytes = bf.block_bytes(ml_blk);
                let sz = bf.dna.struct_by_name.get("MLoop").map(|&si| bf.dna.structs[si].size).unwrap_or(8);
                if bytes.len() >= totloop * sz {
                    corner_verts.reserve(totloop);
                    for l in 0..totloop {
                        corner_verts.push(r_i32(bytes, l * sz) as i32);
                    }
                }
            }
        }
    }

    if positions.is_empty() || poly_offsets.len() < totpoly + 1 || corner_verts.is_empty() {
        return None;
    }

    let default_uv_name = active_uv.or(default_uv).or(first_uv_name);

    Some(MeshGeom {
        positions,
        poly_offsets,
        corner_verts,
        mat_indices,
        sharp_faces,
        uv_layers,
        default_uv_name,
    })
}

pub fn load_blend_native(src: &Path) -> Result<LoadedScene, String> {
    let bf = BlendFile::open(src)?;
    let blend_dir = src.parent().unwrap_or_else(|| Path::new("."));

    let widgets = collect_pose_widgets(&bf);
    let visible_in_scene = collect_visible_objects(&bf);

    let z_to_y = Mat4::from_cols(
        Vec4::new(1.0, 0.0, 0.0, 0.0),
        Vec4::new(0.0, 0.0, -1.0, 0.0),
        Vec4::new(0.0, 1.0, 0.0, 0.0),
        Vec4::W,
    );

    let ob_type_off = bf.dna.field_offset_by_struct("Object", "type").unwrap_or(416);
    let ob_data_off = bf.dna.field_offset_by_struct("Object", "data").unwrap_or(560);
    let ob_rflag_off = bf
        .dna
        .field_offset_by_struct("Object", "restrictflag")
        .unwrap_or(1084);
    let ob_mat_off = bf.dna.field_offset_by_struct("Object", "mat").unwrap_or(720);
    let ob_matbits_off = bf.dna.field_offset_by_struct("Object", "matbits").unwrap_or(728);
    let ob_totcol_off = bf.dna.field_offset_by_struct("Object", "totcol").unwrap_or(736);

    let me_mat_off = bf.dna.field_offset_by_struct("Mesh", "mat").unwrap_or(424);
    let me_totcol_off = bf.dna.field_offset_by_struct("Mesh", "totcol").unwrap_or(1618);

    // Gather candidate mesh objects (respecting scene visibility & widget filtering first)
    let mut candidate_obs: Vec<usize> = Vec::new();
    for pass_check_vis in [true, false] {
        for (ob_idx, b) in bf.blocks.iter().enumerate() {
            if b.code != *b"OB\x00\x00" {
                continue;
            }
            let d = bf.block_bytes(ob_idx);
            let otype = r_i16(d, ob_type_off);
            if otype != 1 {
                continue; // OB_MESH only
            }
            if widgets.contains(&b.old) {
                continue;
            }
            let lname = bf.id_name(ob_idx).to_lowercase();
            if lname.starts_with("wdg_")
                || lname.starts_with("wgt_")
                || lname.starts_with("hlp_")
                || lname.starts_with("cs_")
            {
                continue;
            }
            if pass_check_vis {
                let rflag = r_i32(d, ob_rflag_off);
                if (rflag & 1 != 0) || (rflag & 4 != 0) {
                    continue;
                }
                if !visible_in_scene.is_empty() && !visible_in_scene.get(&b.old).copied().unwrap_or(false) {
                    continue;
                }
            }
            candidate_obs.push(ob_idx);
        }
        if !candidate_obs.is_empty() {
            break;
        }
    }

    if candidate_obs.is_empty() {
        return Err("No mesh objects found in .blend".into());
    }

    // Deduplicate & cache meshes and materials
    let mut mesh_cache: HashMap<usize, Option<MeshGeom>> = HashMap::new();
    let mut extracted_mats: Vec<ExtractedMat> = Vec::new();
    let mut mat_map: HashMap<usize, usize> = HashMap::new(); // ma_block_idx -> global_mi (usize::MAX for default)

    fn resolve_global_mat(
        bf: &BlendFile,
        ma_block: Option<usize>,
        extracted_mats: &mut Vec<ExtractedMat>,
        mat_map: &mut HashMap<usize, usize>,
    ) -> usize {
        let key = ma_block.unwrap_or(usize::MAX);
        if let Some(&idx) = mat_map.get(&key) {
            return idx;
        }
        let ex = match ma_block {
            Some(mi) => extract_material_by_idx(bf, mi),
            None => ExtractedMat {
                base_color: [0.80, 0.80, 0.80, 1.0],
                roughness: 0.50,
                metallic: 0.0,
                base_img: None,
                rough_img: None,
                metal_img: None,
                uv_name: None,
            },
        };
        let idx = extracted_mats.len();
        extracted_mats.push(ex);
        mat_map.insert(key, idx);
        idx
    }

    let mut world_cache: HashMap<usize, Mat4> = HashMap::new();
    let mut mat_verts: HashMap<usize, Vec<Vertex>> = HashMap::new();

    for ob_idx in candidate_obs {
        let data_ptr = bf.read_ptr(ob_idx, ob_data_off);
        let Some(me_idx) = bf.resolve(ob_idx, data_ptr) else {
            continue;
        };
        if bf.blocks[me_idx].code != *b"ME\x00\x00" {
            continue;
        }

        if !mesh_cache.contains_key(&me_idx) {
            let geom = extract_mesh_geom(&bf, me_idx);
            mesh_cache.insert(me_idx, geom);
        }
        let Some(geom) = mesh_cache.get(&me_idx).and_then(|g| g.as_ref()) else {
            continue;
        };

        // Resolve per-object + per-mesh material slots
        let ob_d = bf.block_bytes(ob_idx);
        let me_d = bf.block_bytes(me_idx);
        let ob_totcol = r_i32(ob_d, ob_totcol_off).max(0) as usize;
        let me_totcol = r_i16(me_d, me_totcol_off).max(0) as usize;
        let n_slots = ob_totcol.max(me_totcol).max(1);

        let ob_mat_blk = bf.resolve(ob_idx, bf.read_ptr(ob_idx, ob_mat_off));
        let ob_bits_blk = bf.resolve(ob_idx, bf.read_ptr(ob_idx, ob_matbits_off));
        let me_mat_blk = bf.resolve(me_idx, bf.read_ptr(me_idx, me_mat_off));

        let mut slot_global_mats = Vec::with_capacity(n_slots);
        for slot in 0..n_slots {
            let use_obj_slot = ob_bits_blk
                .and_then(|bi| bf.block_bytes(bi).get(slot).copied())
                .unwrap_or(0)
                != 0;
            let ob_mptr = ob_mat_blk
                .map(|bi| bf.read_ptr_slice(bf.block_bytes(bi), slot * bf.ptr_size))
                .unwrap_or(0);
            let me_mptr = me_mat_blk
                .map(|bi| bf.read_ptr_slice(bf.block_bytes(bi), slot * bf.ptr_size))
                .unwrap_or(0);
            let chosen_ptr = if use_obj_slot && ob_mptr != 0 {
                ob_mptr
            } else if me_mptr != 0 {
                me_mptr
            } else {
                ob_mptr
            };
            let ma_blk = bf
                .resolve(me_idx, chosen_ptr)
                .filter(|&i| bf.blocks[i].code == *b"MA\x00\x00");
            slot_global_mats.push(resolve_global_mat(
                &bf,
                ma_blk,
                &mut extracted_mats,
                &mut mat_map,
            ));
        }

        // World transform in Y-up
        let world_zup = object_world_mat4(&bf, ob_idx, &mut world_cache, 0);
        let world = z_to_y * world_zup;
        let flip_winding = Mat3::from_mat4(world).determinant() < 0.0;

        // Transform vertex positions to Y-up world space once
        let w_pos: Vec<Vec3> = geom
            .positions
            .iter()
            .map(|p| world.transform_point3(Vec3::from_array(*p)))
            .collect();

        let n_polys = geom.poly_offsets.len() - 1;
        let mut face_norms: Vec<Vec3> = Vec::with_capacity(n_polys);
        let mut face_areas: Vec<f32> = Vec::with_capacity(n_polys);
        let mut vert_faces: Vec<Vec<u32>> = vec![Vec::new(); w_pos.len()];

        for p in 0..n_polys {
            let s = geom.poly_offsets[p].max(0) as usize;
            let e = geom.poly_offsets[p + 1].max(0) as usize;
            if e <= s + 2 || e > geom.corner_verts.len() {
                face_norms.push(Vec3::Y);
                face_areas.push(0.0);
                continue;
            }
            let is_sharp = geom
                .sharp_faces
                .as_ref()
                .and_then(|sf| sf.get(p).copied())
                .unwrap_or(0)
                != 0;
            let v0 = geom.corner_verts[s].max(0) as usize;
            let mut area_vec = Vec3::ZERO;
            for k in (s + 1)..(e - 1) {
                let v1 = geom.corner_verts[k].max(0) as usize;
                let v2 = geom.corner_verts[k + 1].max(0) as usize;
                if v0 < w_pos.len() && v1 < w_pos.len() && v2 < w_pos.len() {
                    let e1 = w_pos[v1] - w_pos[v0];
                    let e2 = w_pos[v2] - w_pos[v0];
                    let c = if flip_winding { e2.cross(e1) } else { e1.cross(e2) };
                    area_vec += c;
                }
            }
            let alen = area_vec.length();
            let fnm = if alen > 1e-8 {
                area_vec / alen
            } else {
                Vec3::Y
            };
            face_norms.push(fnm);
            face_areas.push(alen.max(1e-6));
            if !is_sharp {
                for &vi_raw in &geom.corner_verts[s..e] {
                    let vi = vi_raw.max(0) as usize;
                    if vi < vert_faces.len() {
                        vert_faces[vi].push(p as u32);
                    }
                }
            }
        }

        // Auto-smooth angle threshold (~38 deg) prevents boxy seams & pillow shading
        let cos_crease = 0.788f32;
        let corner_normal = |p: usize, vi: usize| -> [f32; 3] {
            let fnm = face_norms[p];
            let is_sharp = geom
                .sharp_faces
                .as_ref()
                .and_then(|sf| sf.get(p).copied())
                .unwrap_or(0)
                != 0;
            if is_sharp || vi >= vert_faces.len() {
                return fnm.to_array();
            }
            let mut acc = Vec3::ZERO;
            for &op_u in &vert_faces[vi] {
                let op = op_u as usize;
                let onm = face_norms[op];
                if fnm.dot(onm) >= cos_crease {
                    acc += onm * face_areas[op];
                }
            }
            if acc.length_squared() > 1e-10 {
                acc.normalize().to_array()
            } else {
                fnm.to_array()
            }
        };

        let get_uvs = |uv_name: Option<&str>| -> Option<&Vec<[f32; 2]>> {
            uv_name
                .and_then(|n| geom.uv_layers.get(n))
                .or_else(|| {
                    geom.default_uv_name
                        .as_deref()
                        .and_then(|n| geom.uv_layers.get(n))
                })
        };

        for p in 0..n_polys {
            let s = geom.poly_offsets[p].max(0) as usize;
            let e = geom.poly_offsets[p + 1].max(0) as usize;
            if e <= s + 2 || e > geom.corner_verts.len() {
                continue;
            }
            let local_mi = geom.mat_indices.get(p).copied().unwrap_or(0).max(0) as usize;
            let global_mi = slot_global_mats
                .get(local_mi)
                .copied()
                .unwrap_or_else(|| slot_global_mats[0]);
            let uv_slice = get_uvs(extracted_mats[global_mi].uv_name.as_deref());

            let emit_corner = |c_idx: usize| -> Option<Vertex> {
                let vi = geom.corner_verts[c_idx];
                if vi < 0 || (vi as usize) >= w_pos.len() {
                    return None;
                }
                let vu = vi as usize;
                let uv = uv_slice.and_then(|u| u.get(c_idx).copied()).unwrap_or([0.0, 0.0]);
                Some(Vertex {
                    pos: w_pos[vu].to_array(),
                    normal: corner_normal(p, vu),
                    uv,
                })
            };

            let out = mat_verts.entry(global_mi).or_default();
            for k in (s + 1)..(e - 1) {
                let (c0, c1, c2) = if flip_winding {
                    (s, k + 1, k)
                } else {
                    (s, k, k + 1)
                };
                if let (Some(v0), Some(v1), Some(v2)) =
                    (emit_corner(c0), emit_corner(c1), emit_corner(c2))
                {
                    out.push(v0);
                    out.push(v1);
                    out.push(v2);
                }
            }
        }
    }

    if mat_verts.is_empty() {
        return Err("No triangles extracted natively from .blend".into());
    }

    // Gather unique texture decode jobs (skip unused images like nor_gl!)
    let mut tex_refs: Vec<TexRef> = Vec::new();
    let mut tex_dedup: HashMap<(usize, bool, u32), usize> = HashMap::new();
    let mut reg_tex = |img_opt: Option<usize>, is_srgb: bool, max_dim: u32| -> Option<usize> {
        let img = img_opt?;
        let key = (img, is_srgb, max_dim);
        if let Some(&id) = tex_dedup.get(&key) {
            return Some(id);
        }
        let id = tex_refs.len();
        tex_refs.push(TexRef {
            img_block_idx: img,
            is_srgb,
            max_dim,
        });
        tex_dedup.insert(key, id);
        Some(id)
    };

    struct MatTexSlots {
        base_color: [f32; 4],
        roughness: f32,
        metallic: f32,
        base_slot: Option<usize>,
        rough_slot: Option<usize>,
        metal_slot: Option<usize>,
    }

    let mat_slots: Vec<MatTexSlots> = extracted_mats
        .iter()
        .map(|m| MatTexSlots {
            base_color: m.base_color,
            roughness: m.roughness,
            metallic: m.metallic,
            base_slot: reg_tex(m.base_img, true, 1024),
            rough_slot: reg_tex(m.rough_img, false, 512),
            metal_slot: reg_tex(m.metal_img, false, 512),
        })
        .collect();

    // Extract raw packed image bytes before parallel decode
    let raw_blobs: Vec<(Option<Vec<u8>>, bool, u32)> = tex_refs
        .iter()
        .map(|tr| {
            (
                read_packed_image_bytes(&bf, tr.img_block_idx, blend_dir),
                tr.is_srgb,
                tr.max_dim,
            )
        })
        .collect();

    // Parallel decode across CPU cores using std::thread::scope!
    let n_jobs = raw_blobs.len();
    let n_workers = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .min(n_jobs.max(1));

    let decoded_slots: Vec<Option<TextureData>> = if n_jobs <= 1 {
        raw_blobs
            .iter()
            .map(|(opt_bytes, is_srgb, max_dim)| {
                opt_bytes
                    .as_deref()
                    .and_then(|b| decode_and_resize_texture(b, *is_srgb, *max_dim))
            })
            .collect()
    } else {
        let mut results: Vec<Option<TextureData>> = (0..n_jobs).map(|_| None).collect();
        let next_idx = std::sync::atomic::AtomicUsize::new(0);
        let result_ptrs: Vec<std::sync::Mutex<Option<TextureData>>> =
            results.drain(..).map(std::sync::Mutex::new).collect();

        std::thread::scope(|scope| {
            for _ in 0..n_workers {
                scope.spawn(|| {
                    loop {
                        let i = next_idx.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        if i >= n_jobs {
                            break;
                        }
                        let (ref opt_bytes, is_srgb, max_dim) = raw_blobs[i];
                        let td = opt_bytes
                            .as_deref()
                            .and_then(|b| decode_and_resize_texture(b, is_srgb, max_dim));
                        if let Ok(mut guard) = result_ptrs[i].lock() {
                            *guard = td;
                        }
                    }
                });
            }
        });

        result_ptrs
            .into_iter()
            .map(|m| m.into_inner().ok().flatten())
            .collect()
    };

    // Pack final sRGB base textures + linear MR textures per material
    let mut textures: Vec<TextureData> = Vec::new();
    let mut base_remap: HashMap<usize, usize> = HashMap::new();
    let mut final_mats: Vec<MaterialData> = Vec::with_capacity(mat_slots.len());

    for ms in mat_slots {
        let base_tex_idx = if let Some(bi) = ms.base_slot {
            if let Some(&mapped) = base_remap.get(&bi) {
                Some(mapped)
            } else if let Some(Some(td)) = decoded_slots.get(bi) {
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

        let r_td = ms.rough_slot.and_then(|i| decoded_slots.get(i).and_then(|o| o.as_ref()));
        let m_td = ms.metal_slot.and_then(|i| decoded_slots.get(i).and_then(|o| o.as_ref()));
        let mr_tex_idx = pack_mr_texture(r_td, m_td, ms.roughness, ms.metallic).map(|td| {
            let id = textures.len();
            textures.push(td);
            id
        });

        final_mats.push(MaterialData {
            base_color: ms.base_color,
            roughness: ms.roughness,
            metallic: ms.metallic,
            base_tex_idx,
            mr_tex_idx,
        });
    }

    let mut ordered: Vec<(usize, Vec<Vertex>)> = mat_verts.into_iter().collect();
    ordered.sort_by_key(|(mi, _)| *mi);

    let mut parts: Vec<MeshPart> = Vec::with_capacity(ordered.len());
    for (mi, vertices) in ordered {
        let indices: Vec<u32> = (0..vertices.len() as u32).collect();
        let m = &final_mats[mi];
        parts.push(MeshPart {
            vertices,
            indices,
            material: MaterialData {
                base_color: m.base_color,
                roughness: m.roughness,
                metallic: m.metallic,
                base_tex_idx: m.base_tex_idx,
                mr_tex_idx: m.mr_tex_idx,
            },
        });
    }

    let (target, default_distance) = normalize_parts(&mut parts);
    Ok(LoadedScene {
        textures,
        parts,
        target,
        default_distance,
    })
}
