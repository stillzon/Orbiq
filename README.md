<div align="center">
  <img src="assets/orbiq.svg" alt="Orbiq Logo" width="92" height="92" />
  <h1>Orbiq</h1>
  <p><strong>Instant, zero-bloat 3D model viewer with native <code>.blend</code> support &amp; auto thumbnails.</strong></p>

  <p>
    <a href="https://github.com/stillzon/Orbiq/releases/latest"><img src="https://img.shields.io/github/v/release/stillzon/Orbiq?style=flat-square&color=f97316" alt="Latest Release" /></a>
    <img src="https://img.shields.io/badge/Built%20with-Rust%20%2B%20GPUI%20%2B%20wgpu-111827?style=flat-square&logo=rust" alt="Rust + GPUI + wgpu" />
    <img src="https://img.shields.io/badge/Platforms-Windows%20%7C%20Linux-2563eb?style=flat-square" alt="Platforms" />
    <a href="LICENSE"><img src="https://img.shields.io/badge/License-MIT-16a34a?style=flat-square" alt="MIT License" /></a>
  </p>

  <p>
    Stop waiting for heavy 3D software just to inspect a file.<br/>
    Open <code>.blend</code>, <code>.glb</code>, <code>.obj</code>, and <code>.stl</code> scenes in under a second — even without Blender installed.
  </p>

  <p>
    <a href="https://github.com/stillzon/Orbiq/releases/latest"><strong>Download Windows (.exe)</strong></a> &nbsp;•&nbsp;
    <a href="https://github.com/stillzon/Orbiq/releases/latest"><strong>Download Linux (.tar.gz)</strong></a>
  </p>
</div>

<p align="center">
  <img src="assets/preview.png" alt="Orbiq 3D Viewer Screenshot" width="860" />
</p>

---

## Why Orbiq?

- **Native Pure-Rust `.blend` Reader:** Parses Zstd-compressed `.blend` files (Blender 3.x / 4.x / 5.x `LargeBHead8` & `AttributeStorage`) directly in Rust — **no Blender launch required**.
- **Near-Instant Repeat Opens (`OBQF` Cache):** First open is already faster than Blender; subsequent opens load pre-decoded geometry and GPU textures in **10–32 ms**.
- **Blender Viewport Shading Look:** Studio IBL lighting, **Khronos PBR Neutral** tone mapping, metallic/roughness PBR maps, `4x MSAA`, and real-time `2048×2048` soft directional sun shadows.
- **Automatic File Manager Thumbnails:** Generates transparent PNG thumbnails for Windows File Explorer (`IThumbnailProvider` embedded directly in `Orbiq.exe`) and Linux file managers (`.thumbnailer` + `--cache-thumbnails`).

---

## Speed vs Blender

Tested on real packed Blender 5.2 scenes:

| Scene | Blender GUI | Orbiq (no cache) | Orbiq (cached) |
| :--- | :---: | :---: | :---: |
| **Coffee Cart (`14 MB`)** | `7.84s` | **`0.31s`** | **`0.01s`** |
| **Ship Pinnace (`277 MB`)** | `4.23s` | **`1.62s`** | **`0.03s`** |

---

## Supported Formats

| Formats | Loader |
| :--- | :--- |
| **`.blend`** | Native Rust parser (Zstd + SDNA + PBR + packed textures, with Blender CLI fallback if needed) |
| **`.glb`, `.gltf`** | Native Rust (`gltf`) |
| **`.obj` (+ `.mtl`)** | Native Rust (`tobj`) |
| **`.stl`** | Native Rust (`stl_io`) |
| **`.fbx`, `.dae`, `.3ds`, `.ply`** | Auto-converted via `assimp` (when installed) |

---

## Install & File Manager Thumbnails

Download from [**Releases**](https://github.com/stillzon/Orbiq/releases/latest):

- **Windows (`Orbiq.exe`):**
  - Run `Orbiq.exe` once — it automatically extracts and registers its embedded Explorer thumbnail handler (`HKCU`, no admin rights needed) for all supported 3D formats.
- **Linux (`Orbiq-linux-x86_64.tar.gz`):**
  - Extract and run `./install.sh` to install `orbiq`, MIME associations, and Freedesktop `.thumbnailer` (Nautilus, Thunar, Nemo).
  - For **KDE Dolphin**, enable **Show Previews** (`⋯ → View → Show Previews`) and run `orbiq --cache-thumbnails <folder>` to pre-populate thumbnails.

### CLI Usage

```bash
orbiq <model-file>                              # Open in viewer
orbiq --thumbnail <input> <output.png> [size]   # Render transparent PNG thumbnail (64–1024)
orbiq --install-thumbnails                      # Register OS thumbnail handler
orbiq --cache-thumbnails [folder]               # Pre-generate Linux thumbnail cache
```

---

## Controls

- **Left-drag:** Orbit around the model
- **Right-drag:** Pan
- **Scroll wheel:** Zoom
- **Double-click:** Reset camera
- **Sun button (`☀`) / Slider:** Toggle real-time directional shadows and adjust sun angle (`0°–360°`)
- **Drag & Drop:** Drop any supported 3D file onto the window

---

## Build from Source

```bash
cargo build --release
```

*(Requires Rust stable; `zstd` crate builds natively on Linux and Windows MinGW.)*

---

## License

Licensed under the [**MIT License**](LICENSE) — free to use, modify, and distribute for personal or commercial projects.
