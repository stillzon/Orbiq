use crate::model::load_model;
use crate::renderer::Renderer3D;
use image::ImageEncoder;
use image::codecs::png::PngEncoder;
use std::fs;
use std::path::Path;
#[cfg(target_os = "linux")]
use std::path::PathBuf;
use std::time::UNIX_EPOCH;

pub const ALL_3D_EXTENSIONS: &[&str] = &[
    "blend", "glb", "gltf", "obj", "stl", "fbx", "dae", "3ds", "ply",
];

#[cfg(target_os = "linux")]
pub const ALL_3D_MIMES: &str = "model/gltf-binary;model/gltf+json;model/obj;model/stl;model/x.stl-binary;model/x.stl-ascii;model/ply;model/fbx;model/vnd.collada+xml;application/x-blender;application/x-3ds;image/x-3ds;";

fn compute_thumbnail_camera(scene: &crate::model::LoadedScene, yaw: f32, pitch: f32) -> (glam::Vec3, f32) {
    let mut min = glam::Vec3::splat(f32::INFINITY);
    let mut max = glam::Vec3::splat(f32::NEG_INFINITY);
    for part in &scene.parts {
        for v in &part.vertices {
            let p = glam::Vec3::from_array(v.pos);
            if p.is_finite() {
                min = min.min(p);
                max = max.max(p);
            }
        }
    }
    if !min.is_finite() || !max.is_finite() {
        return (scene.target, scene.default_distance * 1.18);
    }

    let center = (min + max) * 0.5;
    let cp = pitch.cos();
    let from_target = glam::Vec3::new(cp * yaw.sin(), pitch.sin(), cp * yaw.cos()).normalize();
    let view_dir = -from_target;
    let right = view_dir.cross(glam::Vec3::Y).normalize();
    let cam_up = right.cross(view_dir).normalize();
    let tan_half = (21.0_f32).to_radians().tan() * 0.84;

    let mut req_dist = 1.6_f32;
    for part in &scene.parts {
        let step = (part.vertices.len() / 4096).max(1);
        for v in part.vertices.iter().step_by(step) {
            let d = glam::Vec3::from_array(v.pos) - center;
            let px = d.dot(right).abs();
            let py = d.dot(cam_up).abs();
            let pz = d.dot(from_target);
            req_dist = req_dist.max(px.max(py) / tan_half + pz);
        }
    }

    (center, req_dist)
}

pub fn render_thumbnail_to_png(input: &Path, output: &Path, size: u32) -> Result<(), String> {
    let sz = size.clamp(64, 1024);
    let scene = load_model(input)?;
    let yaw = 0.85_f32;
    let pitch = 0.32_f32;
    let (target, dist) = compute_thumbnail_camera(&scene, yaw, pitch);

    let mut renderer = Renderer3D::new()?;
    renderer.upload_scene(scene);
    let rgba = renderer.render_thumbnail(sz, yaw, pitch, dist, target);

    let mut png_bytes: Vec<u8> = Vec::with_capacity((sz * sz) as usize);
    let encoder = PngEncoder::new(&mut png_bytes);
    encoder
        .write_image(&rgba, sz, sz, image::ExtendedColorType::Rgba8)
        .map_err(|e| format!("PNG encode failed: {e}"))?;

    let final_png = inject_thumb_metadata(png_bytes, input);

    if let Some(parent) = output.parent() {
        if !parent.as_os_str().is_empty() {
            let _ = fs::create_dir_all(parent);
        }
    }
    let tmp = output.with_extension("png.tmp");
    fs::write(&tmp, &final_png).map_err(|e| format!("Failed writing thumbnail: {e}"))?;
    fs::rename(&tmp, output).map_err(|e| format!("Failed saving thumbnail: {e}"))?;
    Ok(())
}

/// Writes a Freedesktop-compatible PNG into `~/.cache/thumbnails/large/<md5>.png` on Linux
/// (used by KDE Dolphin, GNOME Files, etc.) when missing or stale.
#[cfg(target_os = "linux")]
pub fn cache_freedesktop_thumbnail(input: &Path) -> Result<PathBuf, String> {
    let abs = fs::canonicalize(input).unwrap_or_else(|_| input.to_path_buf());
    let uri = path_to_file_uri(&abs);
    let hash = md5_hex(uri.as_bytes());
    let base = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))
        .ok_or_else(|| "Missing HOME".to_string())?;
    let out = base.join("thumbnails").join("large").join(format!("{hash}.png"));

    // Skip if cached thumbnail is newer than or matches file mtime
    if let (Ok(in_meta), Ok(out_meta)) = (fs::metadata(&abs), fs::metadata(&out)) {
        if let (Ok(it), Ok(ot)) = (in_meta.modified(), out_meta.modified()) {
            if ot >= it {
                return Ok(out);
            }
        }
    }

    render_thumbnail_to_png(&abs, &out, 256)?;
    Ok(out)
}

#[cfg(target_os = "linux")]
pub fn cache_folder_thumbnails(dir: &Path) -> Result<(usize, usize), String> {
    let mut ok_count = 0usize;
    let mut err_count = 0usize;
    let entries = fs::read_dir(dir).map_err(|e| format!("Failed to read dir: {e}"))?;
    for entry in entries.flatten() {
        let p = entry.path();
        if !p.is_file() {
            continue;
        }
        let ext = p
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if ALL_3D_EXTENSIONS.contains(&ext.as_str()) {
            match cache_freedesktop_thumbnail(&p) {
                Ok(_) => ok_count += 1,
                Err(_) => err_count += 1,
            }
        }
    }
    Ok((ok_count, err_count))
}

fn path_to_file_uri(path: &Path) -> String {
    let abs = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let s = abs.to_string_lossy();
    let mut out = String::from("file://");
    for b in s.as_bytes() {
        match b {
            b'A'..=b'Z'
            | b'a'..=b'z'
            | b'0'..=b'9'
            | b'-'
            | b'_'
            | b'.'
            | b'~'
            | b'/'
            | b'!'
            | b'$'
            | b'&'
            | b'\''
            | b'('
            | b')'
            | b'*'
            | b'+'
            | b','
            | b';'
            | b'='
            | b':'
            | b'@' => {
                out.push(*b as char);
            }
            _ => {
                out.push_str(&format!("%{:02X}", b));
            }
        }
    }
    out
}

fn inject_thumb_metadata(png: Vec<u8>, input: &Path) -> Vec<u8> {
    // Locate IEND chunk near the end so we insert Freedesktop tEXt chunks cleanly
    if png.len() < 20 {
        return png;
    }
    let iend_marker = b"\x00\x00\x00\x00IEND";
    let Some(pos) = png.windows(iend_marker.len()).rposition(|w| w == iend_marker) else {
        return png;
    };

    let uri = path_to_file_uri(input);
    let mtime = fs::metadata(input)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs().to_string())
        .unwrap_or_else(|| "0".to_string());

    let mut out = Vec::with_capacity(png.len() + 256);
    out.extend_from_slice(&png[..pos]);
    push_text_chunk(&mut out, "Software", "Orbiq");
    push_text_chunk(&mut out, "Thumb::URI", &uri);
    push_text_chunk(&mut out, "Thumb::MTime", &mtime);
    out.extend_from_slice(&png[pos..]);
    out
}

fn push_text_chunk(buf: &mut Vec<u8>, key: &str, val: &str) {
    let mut payload = Vec::with_capacity(key.len() + 1 + val.len());
    payload.extend_from_slice(key.as_bytes());
    payload.push(0);
    payload.extend_from_slice(val.as_bytes());

    let len = payload.len() as u32;
    buf.extend_from_slice(&len.to_be_bytes());
    buf.extend_from_slice(b"tEXt");
    buf.extend_from_slice(&payload);

    let mut crc_input = Vec::with_capacity(4 + payload.len());
    crc_input.extend_from_slice(b"tEXt");
    crc_input.extend_from_slice(&payload);
    buf.extend_from_slice(&crc32(&crc_input).to_be_bytes());
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xedb8_8320 & mask);
        }
    }
    !crc
}

#[cfg(target_os = "linux")]
fn md5_hex(data: &[u8]) -> String {
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5,
        9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10,
        15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    const K: [u32; 64] = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613,
        0xfd469501, 0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193,
        0xa679438e, 0x49b40821, 0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d,
        0x02441453, 0xd8a1e681, 0xe7d3fbc8, 0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed,
        0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a, 0xfffa3942, 0x8771f681, 0x6d9d6122,
        0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70, 0x289b7ec6, 0xeaa127fa,
        0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665, 0xf4292244,
        0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
        0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb,
        0xeb86d391,
    ];

    let mut msg = data.to_vec();
    let bit_len = (data.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_le_bytes());

    let (mut a0, mut b0, mut c0, mut d0) = (0x67452301u32, 0xefcdab89u32, 0x98badcfeu32, 0x10325476u32);
    for chunk in msg.chunks_exact(64) {
        let mut m = [0u32; 16];
        for i in 0..16 {
            m[i] = u32::from_le_bytes(chunk[i * 4..i * 4 + 4].try_into().unwrap());
        }
        let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
        for i in 0..64 {
            let (f, g) = match i {
                0..=15 => ((b & c) | ((!b) & d), i),
                16..=31 => ((d & b) | ((!d) & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | (!d)), (7 * i) % 16),
            };
            let temp = d;
            d = c;
            c = b;
            let sum = a.wrapping_add(f).wrapping_add(K[i]).wrapping_add(m[g]);
            b = b.wrapping_add(sum.rotate_left(S[i]));
            a = temp;
        }
        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }
    let mut digest = [0u8; 16];
    digest[0..4].copy_from_slice(&a0.to_le_bytes());
    digest[4..8].copy_from_slice(&b0.to_le_bytes());
    digest[8..12].copy_from_slice(&c0.to_le_bytes());
    digest[12..16].copy_from_slice(&d0.to_le_bytes());
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(target_os = "linux")]
pub fn install_thumbnails() -> Result<String, String> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or_else(|| "HOME not set".to_string())?;
    let exe = std::env::current_exe()
        .ok()
        .filter(|p| p.exists())
        .unwrap_or_else(|| home.join(".local/bin/orbiq"));
    let exe_str = exe.to_string_lossy();

    let thumb_dir = home.join(".local/share/thumbnailers");
    fs::create_dir_all(&thumb_dir).map_err(|e| format!("Failed creating thumbnailers dir: {e}"))?;
    let thumb_file = thumb_dir.join("orbiq.thumbnailer");
    let thumb_cfg = format!(
        "[Thumbnailer Entry]\nTryExec={exe_str}\nExec={exe_str} --thumbnail %i %o %s\nMimeType={ALL_3D_MIMES}\n"
    );
    fs::write(&thumb_file, thumb_cfg).map_err(|e| format!("Failed writing thumbnailer: {e}"))?;

    let mime_dir = home.join(".local/share/mime/packages");
    fs::create_dir_all(&mime_dir).map_err(|e| format!("Failed creating mime dir: {e}"))?;
    let mime_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<mime-info xmlns="http://www.freedesktop.org/standards/shared-mime-info">
  <mime-type type="model/gltf-binary">
    <comment>glTF Binary 3D model</comment>
    <glob pattern="*.glb" weight="80"/>
  </mime-type>
  <mime-type type="model/gltf+json">
    <comment>glTF 3D model</comment>
    <glob pattern="*.gltf" weight="80"/>
  </mime-type>
  <mime-type type="model/obj">
    <comment>Wavefront OBJ 3D model</comment>
    <glob pattern="*.obj" weight="80"/>
  </mime-type>
  <mime-type type="model/stl">
    <comment>STL 3D model</comment>
    <glob pattern="*.stl" weight="80"/>
  </mime-type>
  <mime-type type="application/x-blender">
    <comment>Blender 3D scene</comment>
    <glob pattern="*.blend" weight="80"/>
  </mime-type>
  <mime-type type="model/fbx">
    <comment>Autodesk FBX 3D model</comment>
    <glob pattern="*.fbx" weight="80"/>
    <magic priority="80">
      <match type="string" value="Kaydara FBX Binary" offset="0"/>
      <match type="string" value="; FBX" offset="0"/>
    </magic>
  </mime-type>
  <mime-type type="model/ply">
    <comment>Stanford PLY 3D model</comment>
    <glob pattern="*.ply" weight="80"/>
  </mime-type>
  <mime-type type="model/vnd.collada+xml">
    <comment>COLLADA 3D model</comment>
    <glob pattern="*.dae" weight="80"/>
  </mime-type>
  <mime-type type="application/x-3ds">
    <comment>Autodesk 3DS model</comment>
    <glob pattern="*.3ds" weight="80"/>
  </mime-type>
</mime-info>
"#;
    fs::write(mime_dir.join("orbiq-3d.xml"), mime_xml)
        .map_err(|e| format!("Failed writing MIME definitions: {e}"))?;

    let _ = std::process::Command::new("update-mime-database")
        .arg(home.join(".local/share/mime"))
        .output();
    let _ = std::process::Command::new("update-desktop-database")
        .arg(home.join(".local/share/applications"))
        .output();

    Ok(format!(
        "Installed Freedesktop thumbnailer at {}\nMIME database updated for: {}",
        thumb_file.display(),
        ALL_3D_EXTENSIONS.join(", ")
    ))
}

#[cfg(target_os = "linux")]
pub fn uninstall_thumbnails() -> Result<String, String> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or_else(|| "HOME not set".to_string())?;
    let thumb_file = home.join(".local/share/thumbnailers/orbiq.thumbnailer");
    if thumb_file.exists() {
        fs::remove_file(&thumb_file).map_err(|e| format!("Failed removing thumbnailer: {e}"))?;
    }
    Ok("Removed Orbiq thumbnailer.".into())
}

#[cfg(target_os = "windows")]
const CLSID_ORBIQ_THUMB: &str = "{E4B9D2A1-7F3C-4B8E-9A1D-2C5E8F0B4A10}";

#[cfg(target_os = "windows")]
const IID_ITHUMBNAIL_PROVIDER_SHELLEX: &str = "{e357fccd-a995-4576-b01f-234630154e96}";

#[cfg(target_os = "windows")]
const EMBEDDED_THUMB_DLL: &[u8] = include_bytes!("../dist/orbiq_thumb.dll");

#[cfg(target_os = "windows")]
fn windows_thumb_dll_path() -> Result<std::path::PathBuf, String> {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(std::path::PathBuf::from)
        .or_else(|| {
            std::env::current_exe()
                .ok()
                .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        })
        .ok_or_else(|| "Missing LOCALAPPDATA".to_string())?;
    Ok(base.join("Orbiq").join("orbiq_thumb.dll"))
}

#[cfg(target_os = "windows")]
pub fn install_thumbnails() -> Result<String, String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let exe = std::env::current_exe().map_err(|e| format!("current_exe failed: {e}"))?;
    let exe_str = exe.to_string_lossy().into_owned();
    let dll = windows_thumb_dll_path()?;
    if let Some(parent) = dll.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let need_write = fs::read(&dll)
        .map(|existing| existing != EMBEDDED_THUMB_DLL)
        .unwrap_or(true);
    if need_write {
        let tmp = dll.with_extension("dll.tmp");
        if fs::write(&tmp, EMBEDDED_THUMB_DLL).is_ok() {
            let _ = fs::rename(&tmp, &dll);
        }
        if !dll.is_file() {
            return Err(format!("Failed writing {}", dll.display()));
        }
    }
    let dll_str = dll.to_string_lossy();

    let run_reg = |args: &[&str]| -> Result<(), String> {
        let out = std::process::Command::new("reg")
            .args(args)
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map_err(|e| format!("reg.exe failed: {e}"))?;
        if !out.status.success() {
            return Err(format!(
                "reg {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            ));
        }
        Ok(())
    };

    run_reg(&[
        "add",
        "HKCU\\Software\\Orbiq",
        "/v",
        "ExePath",
        "/t",
        "REG_SZ",
        "/d",
        &exe_str,
        "/f",
    ])?;
    run_reg(&[
        "add",
        "HKCU\\Software\\Orbiq",
        "/v",
        "RegVersion",
        "/t",
        "REG_SZ",
        "/d",
        "3",
        "/f",
    ])?;

    // Register COM Thumbnail Provider with DisableProcessIsolation=1 so Explorer
    // allows spawning Orbiq.exe and GPU rendering without prevhost.exe sandbox denial
    let clsid_key = format!("HKCU\\Software\\Classes\\CLSID\\{CLSID_ORBIQ_THUMB}");
    let inproc_key = format!("{clsid_key}\\InprocServer32");
    run_reg(&["add", &clsid_key, "/ve", "/t", "REG_SZ", "/d", "Orbiq 3D Thumbnail Provider", "/f"])?;
    run_reg(&["add", &clsid_key, "/v", "DisableProcessIsolation", "/t", "REG_DWORD", "/d", "1", "/f"])?;
    run_reg(&["add", &inproc_key, "/ve", "/t", "REG_SZ", "/d", &dll_str, "/f"])?;
    run_reg(&["add", &inproc_key, "/v", "ThreadingModel", "/t", "REG_SZ", "/d", "Apartment", "/f"])?;

    // Register "Open With -> Orbiq" application & ProgID (both with ThumbnailProvider ShellEx!)
    let open_cmd = format!("\"{exe_str}\" \"%1\"");
    let icon_val = format!("\"{exe_str}\",0");
    let app_key = "HKCU\\Software\\Classes\\Applications\\Orbiq.exe";
    run_reg(&["add", app_key, "/v", "FriendlyAppName", "/t", "REG_SZ", "/d", "Orbiq", "/f"])?;
    run_reg(&["add", &format!("{app_key}\\DefaultIcon"), "/ve", "/t", "REG_SZ", "/d", &icon_val, "/f"])?;
    run_reg(&["add", &format!("{app_key}\\shell\\open"), "/v", "FriendlyAppName", "/t", "REG_SZ", "/d", "Orbiq", "/f"])?;
    run_reg(&["add", &format!("{app_key}\\shell\\open\\command"), "/ve", "/t", "REG_SZ", "/d", &open_cmd, "/f"])?;
    run_reg(&[
        "add",
        &format!("{app_key}\\ShellEx\\{IID_ITHUMBNAIL_PROVIDER_SHELLEX}"),
        "/ve",
        "/t",
        "REG_SZ",
        "/d",
        CLSID_ORBIQ_THUMB,
        "/f",
    ])?;

    let prog_key = "HKCU\\Software\\Classes\\Orbiq.Model";
    run_reg(&["add", prog_key, "/ve", "/t", "REG_SZ", "/d", "Orbiq 3D Model", "/f"])?;
    run_reg(&["add", &format!("{prog_key}\\DefaultIcon"), "/ve", "/t", "REG_SZ", "/d", &icon_val, "/f"])?;
    run_reg(&["add", &format!("{prog_key}\\shell\\open\\command"), "/ve", "/t", "REG_SZ", "/d", &open_cmd, "/f"])?;
    run_reg(&[
        "add",
        &format!("{prog_key}\\ShellEx\\{IID_ITHUMBNAIL_PROVIDER_SHELLEX}"),
        "/ve",
        "/t",
        "REG_SZ",
        "/d",
        CLSID_ORBIQ_THUMB,
        "/f",
    ])?;

    for ext in ALL_3D_EXTENSIONS {
        let shellex = format!(
            "HKCU\\Software\\Classes\\.{ext}\\ShellEx\\{IID_ITHUMBNAIL_PROVIDER_SHELLEX}"
        );
        run_reg(&["add", &shellex, "/ve", "/t", "REG_SZ", "/d", CLSID_ORBIQ_THUMB, "/f"])?;

        let sys_assoc = format!(
            "HKCU\\Software\\Classes\\SystemFileAssociations\\.{ext}\\ShellEx\\{IID_ITHUMBNAIL_PROVIDER_SHELLEX}"
        );
        run_reg(&["add", &sys_assoc, "/ve", "/t", "REG_SZ", "/d", CLSID_ORBIQ_THUMB, "/f"])?;

        // Show Orbiq in Windows "Open With" menu for every 3D format
        let open_with_progids = format!("HKCU\\Software\\Classes\\.{ext}\\OpenWithProgids");
        run_reg(&["add", &open_with_progids, "/v", "Orbiq.Model", "/t", "REG_NONE", "/f"])?;

        let supported = format!("{app_key}\\SupportedTypes");
        run_reg(&["add", &supported, "/v", &format!(".{ext}"), "/t", "REG_SZ", "/d", "", "/f"])?;
    }

    // Notify Windows Explorer directly via SHChangeNotify(SHCNE_ASSOCCHANGED)
    #[link(name = "shell32")]
    unsafe extern "system" {
        fn SHChangeNotify(wEventId: i32, uFlags: u32, dwItem1: *const u8, dwItem2: *const u8);
    }
    unsafe {
        SHChangeNotify(0x0800_0000, 0x0000, std::ptr::null(), std::ptr::null());
    }

    // Notify Windows Explorer to refresh file associations & thumbnail cache
    let _ = std::process::Command::new("ie4uinit.exe")
        .arg("-show")
        .creation_flags(CREATE_NO_WINDOW)
        .output();
    let _ = std::process::Command::new("ie4uinit.exe")
        .arg("-ClearIconCache")
        .creation_flags(CREATE_NO_WINDOW)
        .output();

    Ok(format!(
        "Registered Windows Explorer thumbnails ({}) for: {}",
        dll.display(),
        ALL_3D_EXTENSIONS.join(", ")
    ))
}

#[cfg(target_os = "windows")]
pub fn uninstall_thumbnails() -> Result<String, String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    for ext in ALL_3D_EXTENSIONS {
        let shellex = format!(
            "HKCU\\Software\\Classes\\.{ext}\\ShellEx\\{IID_ITHUMBNAIL_PROVIDER_SHELLEX}"
        );
        let _ = std::process::Command::new("reg")
            .args(["delete", &shellex, "/f"])
            .creation_flags(CREATE_NO_WINDOW)
            .output();
    }
    let clsid_key = format!("HKCU\\Software\\Classes\\CLSID\\{CLSID_ORBIQ_THUMB}");
    let _ = std::process::Command::new("reg")
        .args(["delete", &clsid_key, "/f"])
        .creation_flags(CREATE_NO_WINDOW)
        .output();
    Ok("Unregistered Orbiq Windows Explorer thumbnail provider.".into())
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
pub fn install_thumbnails() -> Result<String, String> {
    Err("Automatic thumbnail installer is only implemented for Linux and Windows.".into())
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
pub fn uninstall_thumbnails() -> Result<String, String> {
    Err("Automatic thumbnail uninstaller is only implemented for Linux and Windows.".into())
}

pub fn ensure_thumbnails_registered_silent() {
    #[cfg(target_os = "linux")]
    {
        if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
            let thumb_file = home.join(".local/share/thumbnailers/orbiq.thumbnailer");
            let exe = std::env::current_exe()
                .ok()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default();
            let up_to_date = fs::read_to_string(&thumb_file)
                .map(|s| !exe.is_empty() && s.contains(&format!("TryExec={exe}")))
                .unwrap_or(false);
            if !up_to_date {
                let _ = install_thumbnails();
            }
        }
    }
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let Ok(exe) = std::env::current_exe() else { return };
        let exe_str = exe.to_string_lossy();
        let Ok(dll) = windows_thumb_dll_path() else { return };
        let dll_ok = dll.is_file()
            && fs::metadata(&dll)
                .map(|m| m.len() == EMBEDDED_THUMB_DLL.len() as u64)
                .unwrap_or(false);
        let reg_ok = std::process::Command::new("reg")
            .args(["query", "HKCU\\Software\\Orbiq", "/v", "ExePath"])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map(|o| {
                o.status.success()
                    && String::from_utf8_lossy(&o.stdout).contains(exe_str.as_ref())
            })
            .unwrap_or(false);
        let ver_ok = std::process::Command::new("reg")
            .args(["query", "HKCU\\Software\\Orbiq", "/v", "RegVersion"])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map(|o| {
                o.status.success()
                    && String::from_utf8_lossy(&o.stdout).contains("REG_SZ    3")
            })
            .unwrap_or(false);
        if !dll_ok || !reg_ok || !ver_ok {
            let _ = install_thumbnails();
        }
    }
}
