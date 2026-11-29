#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

mod blend_native;
mod model;
mod renderer;
mod thumbnails;

use glam::Vec3;
use gpui::prelude::*;
use gpui::{
    App, Application, Bounds, Context, ExternalPaths, InteractiveElement, IntoElement,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement, Render,
    RenderImage, ScrollWheelEvent, SharedString, Styled, TitlebarOptions, Window, WindowBounds,
    WindowOptions, div, img, px, rgb, rgba, size,
};
use image::{Frame, RgbaImage};
use renderer::Renderer3D;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

struct OrbiqApp {
    renderer: Option<Renderer3D>,
    current_image: Option<Arc<RenderImage>>,
    prev_image: Option<Arc<RenderImage>>,
    error_msg: Option<String>,
    loading_name: Option<String>,
    empty: bool,

    // Camera state
    yaw: f32,
    pitch: f32,
    distance: f32,
    target: Vec3,
    default_target: Vec3,
    default_distance: f32,

    // Sun controls
    sun_enabled: bool,
    sun_angle_deg: f32,

    // Interaction state
    dragging_orbit: bool,
    dragging_pan: bool,
    dragging_slider: bool,
    last_mouse: Option<(f32, f32)>,
    last_vp: (u32, u32),
    dirty: bool,
}

impl OrbiqApp {
    fn new(initial_file: Option<PathBuf>, cx: &mut Context<Self>) -> Self {
        let renderer = Renderer3D::new().ok();
        let mut app = Self {
            renderer,
            current_image: None,
            prev_image: None,
            error_msg: None,
            loading_name: None,
            empty: true,
            yaw: 0.65,
            pitch: 0.35,
            distance: 3.4,
            target: Vec3::new(0.0, 0.85, 0.0),
            default_target: Vec3::new(0.0, 0.85, 0.0),
            default_distance: 3.4,
            sun_enabled: false,
            sun_angle_deg: 45.0,
            dragging_orbit: false,
            dragging_pan: false,
            dragging_slider: false,
            last_mouse: None,
            last_vp: (0, 0),
            dirty: true,
        };
        if let Some(path) = initial_file {
            app.load_file_async(path, cx);
        }
        app
    }

    fn load_file_async(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("Model")
            .to_string();
        self.error_msg = None;
        self.loading_name = Some(name);
        cx.notify();

        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let res = model::load_model(&path);
            let _ = tx.send(res);
        });

        cx.spawn(async move |this, cx| loop {
            match rx.try_recv() {
                Ok(result) => {
                    let _ = this.update(cx, |app, cx| {
                        app.loading_name = None;
                        match result {
                            Ok(scene) => {
                                app.default_target = scene.target;
                                app.default_distance = scene.default_distance;
                                app.target = scene.target;
                                app.distance = scene.default_distance;
                                app.yaw = 0.65;
                                app.pitch = 0.35;
                                if let Some(r) = &mut app.renderer {
                                    r.upload_scene(scene);
                                }
                                app.empty = false;
                                app.dirty = true;
                            }
                            Err(err) => {
                                app.error_msg = Some(err);
                            }
                        }
                        cx.notify();
                    });
                    break;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    cx.background_executor().timer(Duration::from_millis(16)).await;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => break,
            }
        })
        .detach();
    }

    fn reset_camera(&mut self) {
        self.yaw = 0.65;
        self.pitch = 0.35;
        self.distance = self.default_distance;
        self.target = self.default_target;
        self.dirty = true;
    }

    fn ensure_rendered(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.empty {
            return;
        }
        let vp = window.viewport_size();
        let w = (f32::from(vp.width) as u32).max(128);
        let h = (f32::from(vp.height) as u32).max(128);
        if self.last_vp != (w, h) {
            self.last_vp = (w, h);
            self.dirty = true;
        }
        if !self.dirty {
            return;
        }
        self.dirty = false;

        let Some(r) = &mut self.renderer else {
            return;
        };

        let bytes = r.render(
            w,
            h,
            self.yaw,
            self.pitch,
            self.distance,
            self.target,
            self.sun_enabled,
            self.sun_angle_deg,
        );

        if let Some(rgba_img) = RgbaImage::from_raw(w, h, bytes) {
            if let Some(old) = self.prev_image.take() {
                let _ = window.drop_image(old);
            }
            self.prev_image = self.current_image.take();
            let render_img = Arc::new(RenderImage::new(vec![Frame::new(rgba_img)]));
            self.current_image = Some(render_img);
        }
        let _ = cx;
    }
}

impl Render for OrbiqApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.ensure_rendered(window, cx);

        let slider_pct = (self.sun_angle_deg / 360.0).clamp(0.0, 1.0);
        let slider_w: f32 = 188.0;
        let thumb_x = slider_pct * (slider_w - 14.0);
        let sun_on = self.sun_enabled;

        div()
            .id("orbiq-root")
            .size_full()
            .relative()
            .bg(rgb(0x07080c))
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _win, cx| {
                if let Some(first) = paths.paths().first() {
                    this.load_file_async(first.clone(), cx);
                }
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, ev: &MouseDownEvent, _win, cx| {
                    if ev.click_count >= 2 && !this.dragging_slider {
                        this.reset_camera();
                        cx.notify();
                        return;
                    }
                    if !this.dragging_slider {
                        this.dragging_orbit = true;
                        this.last_mouse = Some((f32::from(ev.position.x), f32::from(ev.position.y)));
                    }
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, ev: &MouseDownEvent, _win, _cx| {
                    this.dragging_pan = true;
                    this.last_mouse = Some((f32::from(ev.position.x), f32::from(ev.position.y)));
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _ev: &MouseUpEvent, _win, _cx| {
                    this.dragging_orbit = false;
                    this.dragging_slider = false;
                    this.last_mouse = None;
                }),
            )
            .on_mouse_up(
                MouseButton::Right,
                cx.listener(|this, _ev: &MouseUpEvent, _win, _cx| {
                    this.dragging_pan = false;
                    this.last_mouse = None;
                }),
            )
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, win, cx| {
                let mx = f32::from(ev.position.x);
                let my = f32::from(ev.position.y);

                if this.dragging_slider {
                    let vp = win.viewport_size();
                    let center_x = f32::from(vp.width) * 0.5;
                    let track_left = center_x - 116.0;
                    let ratio = ((mx - track_left) / 188.0).clamp(0.0, 1.0);
                    this.sun_angle_deg = ratio * 360.0;
                    this.sun_enabled = true;
                    this.dirty = true;
                    cx.notify();
                    return;
                }

                if let Some((lx, ly)) = this.last_mouse {
                    let dx = mx - lx;
                    let dy = my - ly;
                    if this.dragging_orbit {
                        this.yaw -= dx * 0.008;
                        this.pitch = (this.pitch + dy * 0.008).clamp(-1.45, 1.45);
                        this.dirty = true;
                        cx.notify();
                    } else if this.dragging_pan {
                        let right = Vec3::new(this.yaw.cos(), 0.0, -this.yaw.sin());
                        let up = Vec3::Y;
                        let pan_scale = this.distance * 0.0018;
                        this.target -= right * (dx * pan_scale);
                        this.target += up * (dy * pan_scale);
                        this.dirty = true;
                        cx.notify();
                    }
                }
                this.last_mouse = Some((mx, my));
            }))
            .on_scroll_wheel(cx.listener(|this, ev: &ScrollWheelEvent, _win, cx| {
                let delta = ev.delta.pixel_delta(px(16.0));
                let dy = f32::from(delta.y);
                this.distance = (this.distance * (1.0 - dy * 0.0025)).clamp(0.4, 25.0);
                this.dirty = true;
                cx.notify();
            }))
            // 3D Viewport Image
            .children(self.current_image.as_ref().map(|img_arc| {
                img(img_arc.clone()).id("viewport-img").size_full()
            }))
            // Instant loading overlay (window opens immediately!)
            .children(self.loading_name.as_ref().map(|name| {
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        div()
                            .px(px(18.0))
                            .py(px(10.0))
                            .rounded_full()
                            .bg(rgba(0x12151dd8))
                            .border_1()
                            .border_color(rgba(0xffffff1a))
                            .text_color(rgba(0xe6ecf5cc))
                            .text_sm()
                            .child(format!("Loading {name}...")),
                    )
            }))
            // Empty / Drop prompt when no model is loaded
            .when(self.empty && self.loading_name.is_none(), |parent| {
                parent.child(
                    div()
                        .size_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_color(rgba(0xe6ecf555))
                        .text_sm()
                        .child("Drop a 3D model here or Open With → Orbiq"),
                )
            })
            // Error toast if loading failed
            .children(self.error_msg.as_ref().map(|err| {
                div()
                    .absolute()
                    .top(px(18.0))
                    .left_0()
                    .right_0()
                    .flex()
                    .justify_center()
                    .child(
                        div()
                            .px(px(16.0))
                            .py(px(8.0))
                            .rounded_full()
                            .bg(rgba(0xff4d6628))
                            .border_1()
                            .border_color(rgba(0xff6b8066))
                            .text_color(rgb(0xffb8c2))
                            .text_xs()
                            .child(err.clone()),
                    )
            }))
            // Bottom floating control pill: [Slider] [Sun Button]
            .child(
                div()
                    .absolute()
                    .bottom(px(28.0))
                    .left_0()
                    .right_0()
                    .flex()
                    .justify_center()
                    .child(
                        div()
                            .id("sun-pill")
                            .flex()
                            .items_center()
                            .gap(px(14.0))
                            .pl(px(18.0))
                            .pr(px(10.0))
                            .py(px(8.0))
                            .rounded_full()
                            .bg(rgba(0x12151dc8))
                            .border_1()
                            .border_color(rgba(0xffffff1a))
                            // Sun angle slider
                            .child(
                                div()
                                    .id("sun-slider-track")
                                    .w(px(slider_w))
                                    .h(px(24.0))
                                    .flex()
                                    .items_center()
                                    .relative()
                                    .cursor_pointer()
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, ev: &MouseDownEvent, win, cx| {
                                            cx.stop_propagation();
                                            this.dragging_slider = true;
                                            this.dragging_orbit = false;
                                            let vp = win.viewport_size();
                                            let center_x = f32::from(vp.width) * 0.5;
                                            let track_left = center_x - 116.0;
                                            let mx = f32::from(ev.position.x);
                                            let ratio = ((mx - track_left) / 188.0).clamp(0.0, 1.0);
                                            this.sun_angle_deg = ratio * 360.0;
                                            this.sun_enabled = true;
                                            this.dirty = true;
                                            cx.notify();
                                        }),
                                    )
                                    .child(
                                        div()
                                            .w_full()
                                            .h(px(6.0))
                                            .rounded_full()
                                            .bg(if sun_on { rgba(0xffffff24) } else { rgba(0xffffff16) })
                                            .child(
                                                div()
                                                    .w(px(thumb_x + 7.0))
                                                    .h_full()
                                                    .rounded_full()
                                                    .bg(if sun_on { rgba(0xffd27d99) } else { rgba(0xffffff22) }),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .absolute()
                                            .left(px(thumb_x))
                                            .w(px(16.0))
                                            .h(px(16.0))
                                            .rounded_full()
                                            .bg(if sun_on { rgb(0xffd27d) } else { rgb(0xd0d7e2) }),
                                    ),
                            )
                            // Sun toggle button
                            .child(
                                div()
                                    .id("sun-toggle-btn")
                                    .w(px(36.0))
                                    .h(px(36.0))
                                    .rounded_full()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .cursor_pointer()
                                    .bg(if sun_on { rgba(0xffd07038) } else { rgba(0xffffff12) })
                                    .border_1()
                                    .border_color(if sun_on { rgba(0xffd07090) } else { rgba(0xffffff22) })
                                    .text_color(if sun_on { rgb(0xffd67a) } else { rgba(0xe6ecf5b0) })
                                    .text_base()
                                    .child("☀")
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _ev: &MouseDownEvent, _win, cx| {
                                            cx.stop_propagation();
                                            this.sun_enabled = !this.sun_enabled;
                                            this.dirty = true;
                                            cx.notify();
                                        }),
                                    ),
                            ),
                    ),
            )
    }
}

fn handle_cli() -> Option<i32> {
    let args: Vec<String> = std::env::args().collect();
    let Some(flag) = args.get(1).map(|s| s.as_str()) else {
        return None;
    };

    match flag {
        "--thumbnail" | "--thumb" => {
            let Some(in_p) = args.get(2) else {
                eprintln!("Usage: orbiq --thumbnail <input> <output.png> [size]");
                return Some(2);
            };
            let Some(out_p) = args.get(3) else {
                eprintln!("Usage: orbiq --thumbnail <input> <output.png> [size]");
                return Some(2);
            };
            let size = args
                .get(4)
                .and_then(|s| s.parse::<u32>().ok())
                .unwrap_or(256);
            match thumbnails::render_thumbnail_to_png(Path::new(in_p), Path::new(out_p), size) {
                Ok(()) => Some(0),
                Err(e) => {
                    eprintln!("Thumbnail error: {e}");
                    Some(1)
                }
            }
        }
        #[cfg(target_os = "linux")]
        "--cache-thumbnails" => {
            let dir = args.get(2).map(PathBuf::from).unwrap_or_else(|| {
                std::env::var_os("HOME")
                    .map(|h| PathBuf::from(h).join("Desktop"))
                    .unwrap_or_else(|| PathBuf::from("."))
            });
            match thumbnails::cache_folder_thumbnails(&dir) {
                Ok((ok, err)) => {
                    println!("Cached {ok} thumbnails ({err} failed) in {}", dir.display());
                    Some(if ok > 0 || err == 0 { 0 } else { 1 })
                }
                Err(e) => {
                    eprintln!("Error: {e}");
                    Some(1)
                }
            }
        }
        "--install-thumbnails" => match thumbnails::install_thumbnails() {
            Ok(msg) => {
                println!("{msg}");
                Some(0)
            }
            Err(e) => {
                eprintln!("Install thumbnails failed: {e}");
                Some(1)
            }
        },
        "--uninstall-thumbnails" => match thumbnails::uninstall_thumbnails() {
            Ok(msg) => {
                println!("{msg}");
                Some(0)
            }
            Err(e) => {
                eprintln!("Uninstall thumbnails failed: {e}");
                Some(1)
            }
        },
        "--help" | "-h" => {
            println!("Orbiq - Instant 3D model viewer");
            println!("Usage:");
            println!("  orbiq [model-file]");
            println!("  orbiq --thumbnail <input> <output.png> [size]");
            println!("  orbiq --install-thumbnails");
            println!("  orbiq --uninstall-thumbnails");
            #[cfg(target_os = "linux")]
            println!("  orbiq --cache-thumbnails [folder]");
            Some(0)
        }
        _ => None,
    }
}

fn main() {
    if let Some(code) = handle_cli() {
        std::process::exit(code);
    }

    std::thread::spawn(|| {
        thumbnails::ensure_thumbnails_registered_silent();
    });

    let file_arg = std::env::args().nth(1).map(PathBuf::from);
    let title: SharedString = match &file_arg {
        Some(p) => {
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("Model");
            format!("Orbiq — {name}").into()
        }
        None => "Orbiq".into(),
    };

    Application::new().run(move |cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(1160.0), px(740.0)), cx);
        let opts = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions {
                title: Some(title.clone()),
                ..Default::default()
            }),
            ..Default::default()
        };

        let file_for_win = file_arg.clone();
        cx.open_window(opts, move |_win, cx| {
            cx.new(move |cx| OrbiqApp::new(file_for_win, cx))
        })
        .expect("Failed to open Orbiq window");
    });
}
