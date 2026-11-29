use crate::model::{LoadedScene, Vertex};
use glam::{Mat4, Vec3};
use wgpu::util::DeviceExt;

const SHADER_WGSL: &str = r#"
struct Uniforms {
    view_proj: mat4x4<f32>,
    sun_view_proj: mat4x4<f32>,
    cam_pos: vec4<f32>,
    sun_dir: vec4<f32>,      // xyz = normalized dir toward sun, w = sun_enabled (0 or 1)
    base_color: vec4<f32>,   // rgba (linear)
    mat_params: vec4<f32>,   // x = roughness, y = metallic, z = tex_flags (bit0=base, bit1=mr), w = is_ground
};

@group(0) @binding(0) var<uniform> u: Uniforms;
@group(0) @binding(1) var t_color: texture_2d<f32>;
@group(0) @binding(2) var s_color: sampler;
@group(0) @binding(3) var t_shadow: texture_depth_2d;
@group(0) @binding(4) var s_shadow: sampler_comparison;
@group(0) @binding(5) var t_mr: texture_2d<f32>;

struct VsIn {
    @location(0) pos: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) uv: vec2<f32>,
};

struct VsOut {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) world_pos: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) uv: vec2<f32>,
    @location(3) shadow_pos: vec4<f32>,
};

@vertex
fn vs_shadow(@location(0) pos: vec3<f32>) -> @builtin(position) vec4<f32> {
    return u.sun_view_proj * vec4<f32>(pos, 1.0);
}

@vertex
fn vs_main(v: VsIn) -> VsOut {
    var out: VsOut;
    out.clip_pos = u.view_proj * vec4<f32>(v.pos, 1.0);
    out.world_pos = v.pos;
    out.normal = v.normal;
    out.uv = v.uv;
    out.shadow_pos = u.sun_view_proj * vec4<f32>(v.pos, 1.0);
    return out;
}

fn calc_shadow(shadow_pos: vec4<f32>) -> f32 {
    let proj = shadow_pos.xyz / shadow_pos.w;
    let uv = proj.xy * vec2<f32>(0.5, -0.5) + vec2<f32>(0.5, 0.5);
    if (uv.x < 0.0 || uv.x > 1.0 || uv.y < 0.0 || uv.y > 1.0 || proj.z > 1.0) {
        return 1.0;
    }
    let texel = 1.0 / 2048.0;
    var sum = 0.0;
    for (var x = -1; x <= 1; x = x + 1) {
        for (var y = -1; y <= 1; y = y + 1) {
            sum = sum + textureSampleCompare(
                t_shadow,
                s_shadow,
                uv + vec2<f32>(f32(x), f32(y)) * texel,
                proj.z - 0.0015
            );
        }
    }
    return sum / 9.0;
}

// Blender Material Preview / Studio LookDev procedural environment dome
fn sample_studio_env(dir: vec3<f32>, roughness: f32) -> vec3<f32> {
    let d = normalize(dir);
    let up = clamp(d.y * 0.5 + 0.5, 0.0, 1.0);
    // Neutral studio sky-to-ground gradient matching Blender's LookDev HDRI
    let ground = vec3<f32>(0.22, 0.21, 0.20);
    let horizon = vec3<f32>(0.68, 0.70, 0.72);
    let zenith = vec3<f32>(0.85, 0.88, 0.94);
    var env = mix(ground, horizon, smoothstep(0.0, 0.52, up));
    env = mix(env, zenith, smoothstep(0.50, 1.0, up));

    // Soft studio key & rim softboxes for realistic metallic & glossy reflections
    let sharp = mix(28.0, 2.2, roughness * roughness);
    let box1 = pow(max(dot(d, normalize(vec3<f32>(0.55, 0.72, 0.42))), 0.0), sharp) * mix(1.35, 0.25, roughness);
    let box2 = pow(max(dot(d, normalize(vec3<f32>(-0.68, 0.48, -0.55))), 0.0), sharp) * mix(0.85, 0.18, roughness);
    let box3 = pow(max(dot(d, normalize(vec3<f32>(-0.25, 0.85, 0.46))), 0.0), sharp * 0.7) * mix(0.55, 0.15, roughness);
    env = env + vec3<f32>(1.0, 0.98, 0.95) * box1 + vec3<f32>(0.88, 0.93, 1.0) * box2 + vec3<f32>(0.96, 0.96, 0.98) * box3;
    return env;
}

// Khronos PBR Neutral tone mapper (preserves exact Blender Material Preview hues & crisp whites)
fn pbr_neutral_tonemap(color_in: vec3<f32>) -> vec3<f32> {
    let start_compression = 0.8 - 0.04;
    let desaturation = 0.15;
    let x = min(color_in.r, min(color_in.g, color_in.b));
    var offset = 0.04;
    if (x < 0.08) {
        offset = x - 6.25 * x * x;
    }
    var color = color_in - vec3<f32>(offset);
    let peak = max(color.r, max(color.g, color.b));
    if (peak < start_compression) {
        return max(color, vec3<f32>(0.0));
    }
    let d = 1.0 - start_compression;
    let new_peak = 1.0 - d * d / (peak + d - start_compression);
    color = color * (new_peak / peak);
    let g = 1.0 - 1.0 / (desaturation * (peak - new_peak) + 1.0);
    return clamp(mix(color, vec3<f32>(new_peak), g), vec3<f32>(0.0), vec3<f32>(1.0));
}

fn ggx_spec(N: vec3<f32>, V: vec3<f32>, L: vec3<f32>, roughness: f32, F0: vec3<f32>) -> vec3<f32> {
    let H = normalize(V + L);
    let ndh = max(dot(N, H), 0.0);
    let ndl = max(dot(N, L), 0.0);
    let ndv = max(dot(N, V), 0.001);
    let vdh = max(dot(V, H), 0.0);

    let a = roughness * roughness;
    let a2 = a * a;
    let denom = ndh * ndh * (a2 - 1.0) + 1.0;
    let D = a2 / max(3.14159265 * denom * denom, 0.0001);

    let k = (roughness + 1.0) * (roughness + 1.0) / 8.0;
    let gv = ndv / (ndv * (1.0 - k) + k);
    let gl = ndl / (ndl * (1.0 - k) + k);
    let G = gv * gl;

    let F = F0 + (vec3<f32>(1.0) - F0) * pow(1.0 - vdh, 5.0);
    return (D * G * F) / max(4.0 * ndv * ndl, 0.001) * ndl;
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let shadow = calc_shadow(in.shadow_pos);

    // Ground shadow-catcher plane (only rendered when sun is ON)
    if (u.mat_params.w > 0.5) {
        let dist = length(in.world_pos.xz);
        let fade = 1.0 - smoothstep(1.8, 5.5, dist);
        let alpha = (1.0 - shadow) * 0.50 * fade;
        return vec4<f32>(0.0, 0.0, 0.0, alpha);
    }

    let flags = u32(u.mat_params.z + 0.5);
    var albedo = u.base_color.rgb;
    if ((flags & 1u) != 0u) {
        let tex_col = textureSample(t_color, s_color, in.uv);
        albedo = albedo * tex_col.rgb;
    }

    var roughness = clamp(u.mat_params.x, 0.06, 1.0);
    var metallic = clamp(u.mat_params.y, 0.0, 1.0);
    if ((flags & 2u) != 0u) {
        let mr = textureSample(t_mr, s_color, in.uv);
        roughness = clamp(mr.g, 0.06, 1.0);
        metallic = clamp(mr.b, 0.0, 1.0);
    }

    var N = normalize(in.normal);
    let V = normalize(u.cam_pos.xyz - in.world_pos);
    if (dot(N, V) < 0.0) {
        N = -N;
    }

    let nov = max(dot(N, V), 0.0);
    let F0 = mix(vec3<f32>(0.04), albedo, metallic);
    let F_env = F0 + (max(vec3<f32>(1.0 - roughness), F0) - F0) * pow(1.0 - nov, 5.0);
    let kD = (vec3<f32>(1.0) - F_env) * (1.0 - metallic);
    let R = reflect(-V, N);

    // Studio IBL diffuse irradiance + specular reflection (Blender Material Preview look)
    let env_diff = sample_studio_env(N, 0.95);
    let env_spec = sample_studio_env(R, roughness);

    var lit = vec3<f32>(0.0);

    if (u.sun_dir.w > 0.5) {
        // Directional Sun ON + balanced studio ambient so shadows are soft & colors stay accurate
        let L = normalize(u.sun_dir.xyz);
        let ndl = max(dot(N, L), 0.0);
        let sun_col = vec3<f32>(1.0, 0.97, 0.92) * 2.15;
        let direct_diff = (albedo * (1.0 - metallic) / 3.14159265) * ndl;
        let direct_spec = ggx_spec(N, V, L, roughness, F0);
        let direct = (direct_diff + direct_spec) * sun_col * shadow;
        let ibl = (kD * albedo * env_diff + F_env * env_spec * mix(0.85, 0.25, roughness)) * 0.42;
        lit = ibl + direct;
    } else {
        // Sun OFF: Exact neutral Blender Material Preview (Viewport Shading) studio lighting
        let ibl = (kD * albedo * env_diff * 0.92 + F_env * env_spec * mix(0.95, 0.30, roughness));
        let l1 = normalize(vec3<f32>(0.55, 0.80, 0.65));
        let l2 = normalize(vec3<f32>(-0.70, 0.45, -0.55));
        let d1 = max(dot(N, l1), 0.0) * 0.55;
        let d2 = max(dot(N, l2), 0.0) * 0.35;
        let direct_diff = albedo * (1.0 - metallic) * (d1 + d2) * 0.42;
        let direct_spec = (ggx_spec(N, V, l1, roughness, F0) * 0.65 + ggx_spec(N, V, l2, roughness, F0) * 0.35);
        lit = ibl + direct_diff + direct_spec;
    }

    return vec4<f32>(pbr_neutral_tonemap(lit), 1.0);
}
"#;

#[repr(C)]
#[derive(Copy, Clone, bytemuck::Pod, bytemuck::Zeroable)]
struct Uniforms {
    view_proj: [[f32; 4]; 4],
    sun_view_proj: [[f32; 4]; 4],
    cam_pos: [f32; 4],
    sun_dir: [f32; 4],
    base_color: [f32; 4],
    mat_params: [f32; 4],
}

struct GpuPart {
    vbuf: wgpu::Buffer,
    ibuf: wgpu::Buffer,
    index_count: u32,
    uniform_buf: wgpu::Buffer,
    bind_group: wgpu::BindGroup,
    shadow_bind_group: wgpu::BindGroup,
    base_color: [f32; 4],
    roughness: f32,
    metallic: f32,
    tex_flags: f32,
}

pub struct Renderer3D {
    device: wgpu::Device,
    queue: wgpu::Queue,
    main_pipeline: wgpu::RenderPipeline,
    shadow_pipeline: wgpu::RenderPipeline,
    bgl: wgpu::BindGroupLayout,
    shadow_bgl: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    shadow_view: wgpu::TextureView,
    shadow_sampler: wgpu::Sampler,
    white_tex_view: wgpu::TextureView,
    parts: Vec<GpuPart>,
    ground_part: GpuPart,
    width: u32,
    height: u32,
    msaa_view: Option<wgpu::TextureView>,
    color_tex: Option<wgpu::Texture>,
    color_view: Option<wgpu::TextureView>,
    depth_view: Option<wgpu::TextureView>,
    readback_buf: Option<wgpu::Buffer>,
    padded_bytes_per_row: u32,
}

impl Renderer3D {
    pub fn new() -> Result<Self, String> {
        let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor::default());
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface: None,
            force_fallback_adapter: false,
        }))
        .ok_or("No suitable GPU adapter found")?;

        let (device, queue) = pollster::block_on(adapter.request_device(
            &wgpu::DeviceDescriptor {
                label: Some("orbiq-device"),
                required_features: wgpu::Features::empty(),
                required_limits: wgpu::Limits::default(),
                memory_hints: Default::default(),
            },
            None,
        ))
        .map_err(|e| format!("GPU device error: {e}"))?;

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("orbiq-shader"),
            source: wgpu::ShaderSource::Wgsl(SHADER_WGSL.into()),
        });

        let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("orbiq-bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX | wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Depth,
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 4,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Comparison),
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 5,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
            ],
        });

        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("orbiq-pl"),
            bind_group_layouts: &[&bgl],
            push_constant_ranges: &[],
        });

        let shadow_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("orbiq-shadow-bgl"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });

        let shadow_pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("orbiq-shadow-pl"),
            bind_group_layouts: &[&shadow_bgl],
            push_constant_ranges: &[],
        });

        let vertex_layout = wgpu::VertexBufferLayout {
            array_stride: std::mem::size_of::<Vertex>() as u64,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &[
                wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x3, offset: 0, shader_location: 0 },
                wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x3, offset: 12, shader_location: 1 },
                wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x2, offset: 24, shader_location: 2 },
            ],
        };

        let main_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("orbiq-main-pipe"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                buffers: &[vertex_layout.clone()],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                targets: &[Some(wgpu::ColorTargetState {
                    format: wgpu::TextureFormat::Rgba8UnormSrgb,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: Default::default(),
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                cull_mode: None,
                ..Default::default()
            },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: wgpu::TextureFormat::Depth32Float,
                depth_write_enabled: true,
                depth_compare: wgpu::CompareFunction::Less,
                stencil: Default::default(),
                bias: Default::default(),
            }),
            multisample: wgpu::MultisampleState {
                count: 4,
                mask: !0,
                alpha_to_coverage_enabled: false,
            },
            multiview: None,
            cache: None,
        });

        let shadow_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("orbiq-shadow-pipe"),
            layout: Some(&shadow_pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_shadow"),
                buffers: &[vertex_layout],
                compilation_options: Default::default(),
            },
            fragment: None,
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                cull_mode: None,
                ..Default::default()
            },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: wgpu::TextureFormat::Depth32Float,
                depth_write_enabled: true,
                depth_compare: wgpu::CompareFunction::Less,
                stencil: Default::default(),
                bias: Default::default(),
            }),
            multisample: Default::default(),
            multiview: None,
            cache: None,
        });

        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::FilterMode::Linear,
            address_mode_u: wgpu::AddressMode::Repeat,
            address_mode_v: wgpu::AddressMode::Repeat,
            ..Default::default()
        });

        let shadow_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("orbiq-shadow-map"),
            size: wgpu::Extent3d { width: 2048, height: 2048, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Depth32Float,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let shadow_view = shadow_tex.create_view(&Default::default());
        let shadow_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            compare: Some(wgpu::CompareFunction::LessEqual),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });

        let white_tex = device.create_texture_with_data(
            &queue,
            &wgpu::TextureDescriptor {
                label: Some("white-1x1"),
                size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            },
            wgpu::util::TextureDataOrder::LayerMajor,
            &[255, 255, 255, 255],
        );
        let white_tex_view = white_tex.create_view(&Default::default());

        let s = 12.0;
        let g_verts = [
            Vertex { pos: [-s, 0.0, -s], normal: [0.0, 1.0, 0.0], uv: [0.0, 0.0] },
            Vertex { pos: [ s, 0.0, -s], normal: [0.0, 1.0, 0.0], uv: [1.0, 0.0] },
            Vertex { pos: [ s, 0.0,  s], normal: [0.0, 1.0, 0.0], uv: [1.0, 1.0] },
            Vertex { pos: [-s, 0.0,  s], normal: [0.0, 1.0, 0.0], uv: [0.0, 1.0] },
        ];
        let g_idx: [u32; 6] = [0, 2, 1, 0, 3, 2];
        let ground_part = Self::build_gpu_part(
            &device,
            &bgl,
            &shadow_bgl,
            &sampler,
            &shadow_view,
            &shadow_sampler,
            &white_tex_view,
            &white_tex_view,
            &g_verts,
            &g_idx,
            [1.0; 4],
            1.0,
            0.0,
            0.0,
        );

        Ok(Self {
            device,
            queue,
            main_pipeline,
            shadow_pipeline,
            bgl,
            shadow_bgl,
            sampler,
            shadow_view,
            shadow_sampler,
            white_tex_view,
            parts: Vec::new(),
            ground_part,
            width: 0,
            height: 0,
            msaa_view: None,
            color_tex: None,
            color_view: None,
            depth_view: None,
            readback_buf: None,
            padded_bytes_per_row: 0,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn build_gpu_part(
        device: &wgpu::Device,
        bgl: &wgpu::BindGroupLayout,
        shadow_bgl: &wgpu::BindGroupLayout,
        sampler: &wgpu::Sampler,
        shadow_view: &wgpu::TextureView,
        shadow_sampler: &wgpu::Sampler,
        base_tex_view: &wgpu::TextureView,
        mr_tex_view: &wgpu::TextureView,
        vertices: &[Vertex],
        indices: &[u32],
        base_color: [f32; 4],
        roughness: f32,
        metallic: f32,
        tex_flags: f32,
    ) -> GpuPart {
        let vbuf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: None,
            contents: bytemuck::cast_slice(vertices),
            usage: wgpu::BufferUsages::VERTEX,
        });
        let ibuf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: None,
            contents: bytemuck::cast_slice(indices),
            usage: wgpu::BufferUsages::INDEX,
        });
        let uniform_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: std::mem::size_of::<Uniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: bgl,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: uniform_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(base_tex_view) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(sampler) },
                wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(shadow_view) },
                wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::Sampler(shadow_sampler) },
                wgpu::BindGroupEntry { binding: 5, resource: wgpu::BindingResource::TextureView(mr_tex_view) },
            ],
        });

        let shadow_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: shadow_bgl,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: uniform_buf.as_entire_binding(),
            }],
        });

        GpuPart {
            vbuf,
            ibuf,
            index_count: indices.len() as u32,
            uniform_buf,
            bind_group,
            shadow_bind_group,
            base_color,
            roughness,
            metallic,
            tex_flags,
        }
    }

    pub fn upload_scene(&mut self, scene: LoadedScene) {
        self.parts.clear();

        let uploaded_views: Vec<wgpu::TextureView> = scene
            .textures
            .into_iter()
            .map(|td| {
                let format = if td.is_srgb {
                    wgpu::TextureFormat::Rgba8UnormSrgb
                } else {
                    wgpu::TextureFormat::Rgba8Unorm
                };
                let tex = self.device.create_texture_with_data(
                    &self.queue,
                    &wgpu::TextureDescriptor {
                        label: None,
                        size: wgpu::Extent3d {
                            width: td.width.max(1),
                            height: td.height.max(1),
                            depth_or_array_layers: 1,
                        },
                        mip_level_count: 1,
                        sample_count: 1,
                        dimension: wgpu::TextureDimension::D2,
                        format,
                        usage: wgpu::TextureUsages::TEXTURE_BINDING,
                        view_formats: &[],
                    },
                    wgpu::util::TextureDataOrder::LayerMajor,
                    &td.rgba,
                );
                tex.create_view(&Default::default())
            })
            .collect();

        for part in scene.parts {
            let mut flags = 0u32;
            let base_view = match part.material.base_tex_idx.and_then(|i| uploaded_views.get(i)) {
                Some(v) => {
                    flags |= 1;
                    v
                }
                None => &self.white_tex_view,
            };
            let mr_view = match part.material.mr_tex_idx.and_then(|i| uploaded_views.get(i)) {
                Some(v) => {
                    flags |= 2;
                    v
                }
                None => &self.white_tex_view,
            };

            let gpu = Self::build_gpu_part(
                &self.device,
                &self.bgl,
                &self.shadow_bgl,
                &self.sampler,
                &self.shadow_view,
                &self.shadow_sampler,
                base_view,
                mr_view,
                &part.vertices,
                &part.indices,
                part.material.base_color,
                part.material.roughness,
                part.material.metallic,
                flags as f32,
            );
            self.parts.push(gpu);
        }
    }

    fn ensure_targets(&mut self, width: u32, height: u32) {
        if self.width == width && self.height == height && self.color_tex.is_some() {
            return;
        }
        self.width = width;
        self.height = height;

        let msaa_tex = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("orbiq-msaa"),
            size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 4,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8UnormSrgb,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });

        let color_tex = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("orbiq-color"),
            size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8UnormSrgb,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });

        let depth_tex = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("orbiq-depth"),
            size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 4,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Depth32Float,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });

        let unpadded = width * 4;
        let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let padded = ((unpadded + align - 1) / align) * align;

        let readback_buf = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("orbiq-readback"),
            size: (padded * height) as u64,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });

        self.msaa_view = Some(msaa_tex.create_view(&Default::default()));
        self.color_view = Some(color_tex.create_view(&Default::default()));
        self.color_tex = Some(color_tex);
        self.depth_view = Some(depth_tex.create_view(&Default::default()));
        self.readback_buf = Some(readback_buf);
        self.padded_bytes_per_row = padded;
    }

    pub fn render(
        &mut self,
        width: u32,
        height: u32,
        yaw: f32,
        pitch: f32,
        distance: f32,
        target: Vec3,
        sun_enabled: bool,
        sun_angle_deg: f32,
    ) -> Vec<u8> {
        self.render_internal(
            width,
            height,
            yaw,
            pitch,
            distance,
            target,
            sun_enabled,
            sun_angle_deg,
            false,
        )
    }

    pub fn render_thumbnail(
        &mut self,
        size: u32,
        yaw: f32,
        pitch: f32,
        distance: f32,
        target: Vec3,
    ) -> Vec<u8> {
        self.render_internal(size, size, yaw, pitch, distance, target, false, 50.0, true)
    }

    fn render_internal(
        &mut self,
        width: u32,
        height: u32,
        yaw: f32,
        pitch: f32,
        distance: f32,
        target: Vec3,
        sun_enabled: bool,
        sun_angle_deg: f32,
        transparent_bg: bool,
    ) -> Vec<u8> {
        let w = width.max(64);
        let h = height.max(64);
        self.ensure_targets(w, h);

        let cp = pitch.cos();
        let cam_pos = target + Vec3::new(
            distance * cp * yaw.sin(),
            distance * pitch.sin(),
            distance * cp * yaw.cos(),
        );

        let view = Mat4::look_at_rh(cam_pos, target, Vec3::Y);
        let proj = Mat4::perspective_rh(42.0_f32.to_radians(), w as f32 / h as f32, 0.05, 200.0);
        let view_proj = proj * view;

        let sun_rad = sun_angle_deg.to_radians();
        let sun_dir = Vec3::new(sun_rad.cos() * 8.0, 6.0, sun_rad.sin() * 8.0).normalize();
        let sun_view = Mat4::look_at_rh(sun_dir * 10.0, Vec3::new(0.0, 0.7, 0.0), Vec3::Y);
        let sun_proj = Mat4::orthographic_rh(-2.8, 2.8, -2.8, 2.8, 0.5, 25.0);
        let sun_view_proj = sun_proj * sun_view;

        let sun_flag = if sun_enabled { 1.0 } else { 0.0 };

        for part in &self.parts {
            let u = Uniforms {
                view_proj: view_proj.to_cols_array_2d(),
                sun_view_proj: sun_view_proj.to_cols_array_2d(),
                cam_pos: [cam_pos.x, cam_pos.y, cam_pos.z, 1.0],
                sun_dir: [sun_dir.x, sun_dir.y, sun_dir.z, sun_flag],
                base_color: part.base_color,
                mat_params: [part.roughness, part.metallic, part.tex_flags, 0.0],
            };
            self.queue.write_buffer(&part.uniform_buf, 0, bytemuck::bytes_of(&u));
        }

        let ground_u = Uniforms {
            view_proj: view_proj.to_cols_array_2d(),
            sun_view_proj: sun_view_proj.to_cols_array_2d(),
            cam_pos: [cam_pos.x, cam_pos.y, cam_pos.z, 1.0],
            sun_dir: [sun_dir.x, sun_dir.y, sun_dir.z, sun_flag],
            base_color: [1.0; 4],
            mat_params: [1.0, 0.0, 0.0, 1.0],
        };
        self.queue.write_buffer(&self.ground_part.uniform_buf, 0, bytemuck::bytes_of(&ground_u));

        let msaa_view = self.msaa_view.as_ref().unwrap();
        let color_tex = self.color_tex.as_ref().unwrap();
        let color_view = self.color_view.as_ref().unwrap();
        let depth_view = self.depth_view.as_ref().unwrap();
        let readback_buf = self.readback_buf.as_ref().unwrap();

        let mut encoder = self.device.create_command_encoder(&Default::default());

        if sun_enabled {
            let mut spass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("shadow-pass"),
                color_attachments: &[],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &self.shadow_view,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.0),
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                ..Default::default()
            });
            spass.set_pipeline(&self.shadow_pipeline);
            for part in &self.parts {
                spass.set_bind_group(0, &part.shadow_bind_group, &[]);
                spass.set_vertex_buffer(0, part.vbuf.slice(..));
                spass.set_index_buffer(part.ibuf.slice(..), wgpu::IndexFormat::Uint32);
                spass.draw_indexed(0..part.index_count, 0, 0..1);
            }
        }

        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("main-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: msaa_view,
                    resolve_target: Some(color_view),
                    ops: wgpu::Operations {
                        load: if transparent_bg {
                            wgpu::LoadOp::Clear(wgpu::Color { r: 0.0, g: 0.0, b: 0.0, a: 0.0 })
                        } else {
                            // True linear #07080c matching GPUI canvas
                            wgpu::LoadOp::Clear(wgpu::Color { r: 0.0021, g: 0.0025, b: 0.0044, a: 1.0 })
                        },
                        store: wgpu::StoreOp::Discard,
                    },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: depth_view,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.0),
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                ..Default::default()
            });
            pass.set_pipeline(&self.main_pipeline);

            if sun_enabled {
                pass.set_bind_group(0, &self.ground_part.bind_group, &[]);
                pass.set_vertex_buffer(0, self.ground_part.vbuf.slice(..));
                pass.set_index_buffer(self.ground_part.ibuf.slice(..), wgpu::IndexFormat::Uint32);
                pass.draw_indexed(0..self.ground_part.index_count, 0, 0..1);
            }

            for part in &self.parts {
                pass.set_bind_group(0, &part.bind_group, &[]);
                pass.set_vertex_buffer(0, part.vbuf.slice(..));
                pass.set_index_buffer(part.ibuf.slice(..), wgpu::IndexFormat::Uint32);
                pass.draw_indexed(0..part.index_count, 0, 0..1);
            }
        }

        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: color_tex,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: readback_buf,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(self.padded_bytes_per_row),
                    rows_per_image: Some(h),
                },
            },
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );

        self.queue.submit(std::iter::once(encoder.finish()));

        let slice = readback_buf.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |res| {
            let _ = tx.send(res);
        });
        self.device.poll(wgpu::Maintain::Wait);
        let _ = rx.recv();

        let data = slice.get_mapped_range();
        let unpadded = (w * 4) as usize;
        let padded = self.padded_bytes_per_row as usize;
        let mut rgba = Vec::with_capacity(unpadded * h as usize);
        for row in 0..h as usize {
            let start = row * padded;
            rgba.extend_from_slice(&data[start..start + unpadded]);
        }
        drop(data);
        readback_buf.unmap();

        if transparent_bg {
            // Un-premultiply 4x MSAA edge coverage on transparent background for crisp halo-free PNGs
            for px in rgba.chunks_exact_mut(4) {
                let a = px[3];
                if a > 0 && a < 255 {
                    let inv = 255.0 / (a as f32);
                    px[0] = ((px[0] as f32 * inv).round()).clamp(0.0, 255.0) as u8;
                    px[1] = ((px[1] as f32 * inv).round()).clamp(0.0, 255.0) as u8;
                    px[2] = ((px[2] as f32 * inv).round()).clamp(0.0, 255.0) as u8;
                }
            }
        }

        rgba
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{MaterialData, MeshPart};

    #[test]
    fn test_render_with_and_without_sun() {
        let mut r = Renderer3D::new().expect("Renderer3D::new failed");
        let scene = LoadedScene {
            textures: Vec::new(),
            parts: vec![MeshPart {
                vertices: vec![
                    Vertex { pos: [-0.5, 0.0, 0.0], normal: [0.0, 1.0, 0.0], uv: [0.0, 0.0] },
                    Vertex { pos: [ 0.5, 0.0, 0.0], normal: [0.0, 1.0, 0.0], uv: [1.0, 0.0] },
                    Vertex { pos: [ 0.0, 1.0, 0.0], normal: [0.0, 1.0, 0.0], uv: [0.5, 1.0] },
                ],
                indices: vec![0, 1, 2],
                material: MaterialData {
                    base_color: [0.8, 0.8, 0.8, 1.0],
                    roughness: 0.5,
                    metallic: 0.1,
                    base_tex_idx: None,
                    mr_tex_idx: None,
                },
            }],
            target: Vec3::new(0.0, 0.5, 0.0),
            default_distance: 3.0,
        };
        r.upload_scene(scene);
        let off = r.render(256, 256, 0.5, 0.3, 3.0, Vec3::new(0.0, 0.5, 0.0), false, 45.0);
        assert_eq!(off.len(), 256 * 256 * 4);
        let on = r.render(256, 256, 0.5, 0.3, 3.0, Vec3::new(0.0, 0.5, 0.0), true, 135.0);
        assert_eq!(on.len(), 256 * 256 * 4);
    }

    #[test]
    fn test_blend_ship_and_cart_speed_and_render() {
        let home = std::env::var("HOME").unwrap_or_default();
        for (name, out_png) in [
            ("Coffee_Cart_CC0.blend", "/tmp/orbiq_cart_v3.png"),
            ("Ship_Pinnace_CC0.blend", "/tmp/orbiq_ship_v3.png"),
        ] {
            let p = std::path::PathBuf::from(&home).join("Desktop").join(name);
            if !p.exists() {
                continue;
            }
            let t0 = std::time::Instant::now();
            let scene = crate::model::load_model(&p).expect("load_model failed");
            let cold = t0.elapsed();
            let n_tex = scene.textures.len();
            let n_parts = scene.parts.len();
            let target = scene.target;
            let dist = scene.default_distance;
            assert!(n_tex > 0, "{name} should have textures");
            assert!(n_parts > 0, "{name} should have parts");

            let t1 = std::time::Instant::now();
            let _cached = crate::model::load_model(&p).expect("cached load_model failed");
            let warm = t1.elapsed();
            println!("{name}: cold={cold:.2?}, warm(OBQF)={warm:.2?}, parts={n_parts}, textures={n_tex}");

            let mut r = Renderer3D::new().expect("Renderer3D::new failed");
            r.upload_scene(scene);
            let pixels = r.render(960, 600, 0.85, 0.32, dist, target, false, 50.0);
            let img = image::RgbaImage::from_raw(960, 600, pixels).unwrap();
            let _ = img.save(out_png);
        }
    }
}
