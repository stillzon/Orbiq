# Orbiq

**Instant, zero-bloat 3D model viewer.**

Stop opening heavy 3D software just to look at a single file. Right-click any 3D model, open it in Orbiq, and orbit around it in under a second.

Built in native **Rust** with **GPUI** and **wgpu**, Orbiq gives you a clean dark canvas with zero clutter—just your model, smooth 360° orbit controls, and a single sun toggle to preview real-time shadows from any angle.

## Supported Formats

- **Direct:** `.glb`, `.gltf`, `.obj` (with `.mtl`), `.stl`
- **Auto-converted (via `assimp` / `blender`):** `.fbx`, `.blend`, `.ply`, `.dae`, `.3ds`

## Controls

- **Left-drag:** Orbit around the model
- **Right-drag:** Pan
- **Scroll wheel:** Zoom
- **Sun button (☀) / Slider:** Toggle directional sunlight with real-time soft shadows and adjust sun angle (`0°–360°`)
- **Drag & Drop:** Drop any supported 3D file directly onto the window

## Install

Download from [**Releases**](../../releases/latest):
- **Windows:** `Orbiq.exe` (run directly or use *Open with*)
- **Linux:** Extract `Orbiq-linux-x86_64.tar.gz` and run `./install.sh` to register **Open With → Orbiq** and 3D file associations.

## Build from Source

```bash
cargo build --release
```
