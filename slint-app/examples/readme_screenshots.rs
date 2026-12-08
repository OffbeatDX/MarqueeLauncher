//! Generates the screenshots for `README.md` into `docs/images/` using the real
//! Slint `AppWindow` and `MarqueeWindow` on Slint's headless software renderer.
//!
//! Every game, cover, hero banner, server name, audio device, controller name,
//! and play history shown in the pictures is invented here — nothing comes from
//! a real user library or copyrighted game.
//!
//! Usage (requires `ffmpeg` on PATH for WebP encoding):
//!   cargo run --release -p marquee-slint --example readme_screenshots
//!   cargo run --release -p marquee-slint --example readme_screenshots -- --out path/to/dir

#![cfg_attr(not(test), warn(clippy::undocumented_unsafe_blocks))]

use i_slint_backend_testing::{mock_elapsed_time, TestingBackend, TestingBackendOptions};
use marquee_slint::config::{self, Config, GameEntry, GameStats, ServerProfile};
use marquee_slint::e2e::{cleanup_dir, scratch_dir, TestApp};
use marquee_slint::gamepad::Action;
use marquee_slint::{
    palette, AppWindow, Audio, BindRow, Controls, LiveDevice, MarqueeWindow, Nav, PadProfile,
    Prefs, Recap, Servers, SettingsSlot, Theme,
};
use slint::{
    Color, ComponentHandle, Image, Model, ModelRc, PhysicalSize, Rgba8Pixel, SharedPixelBuffer,
    VecModel,
};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::Rc;
use std::time::Duration;
use uuid::Uuid;

// ---- Procedural cover & banner art ------------------------------------------

type Rgb = [f32; 3];

fn hex(c: u32) -> Rgb {
    [
        ((c >> 16) & 255) as f32 / 255.0,
        ((c >> 8) & 255) as f32 / 255.0,
        (c & 255) as f32 / 255.0,
    ]
}

fn mix(a: Rgb, b: Rgb, t: f32) -> Rgb {
    let t = t.clamp(0.0, 1.0);
    [
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
    ]
}

fn add(a: Rgb, b: Rgb) -> Rgb {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

fn scale(a: Rgb, k: f32) -> Rgb {
    [a[0] * k, a[1] * k, a[2] * k]
}

fn ramp(stops: &[Rgb], t: f32) -> Rgb {
    let t = t.clamp(0.0, 1.0) * (stops.len() - 1) as f32;
    let i = (t.floor() as usize).min(stops.len() - 2);
    mix(stops[i], stops[i + 1], t - i as f32)
}

fn sstep(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn hash(x: i32, y: i32, seed: u32) -> f32 {
    let mut h = (x as u32).wrapping_mul(0x8da6_b343)
        ^ (y as u32).wrapping_mul(0xd816_3841)
        ^ seed.wrapping_mul(0xcb1a_b31f);
    h ^= h >> 13;
    h = h.wrapping_mul(0x5bd1_e995);
    h ^= h >> 15;
    (h & 0x00ff_ffff) as f32 / 16_777_216.0
}

fn smooth(t: f32) -> f32 {
    t * t * t * (t * (t * 6.0 - 15.0) + 10.0)
}

fn noise(x: f32, y: f32, seed: u32) -> f32 {
    let (xi, yi) = (x.floor() as i32, y.floor() as i32);
    let (xf, yf) = (smooth(x - x.floor()), smooth(y - y.floor()));
    let a = hash(xi, yi, seed);
    let b = hash(xi + 1, yi, seed);
    let c = hash(xi, yi + 1, seed);
    let d = hash(xi + 1, yi + 1, seed);
    let top = a + (b - a) * xf;
    let bot = c + (d - c) * xf;
    top + (bot - top) * yf
}

fn fbm(x: f32, y: f32, octaves: u32, seed: u32) -> f32 {
    let (mut v, mut amp, mut f, mut sum) = (0.0, 0.5, 1.0, 0.0);
    for o in 0..octaves {
        v += amp * noise(x * f, y * f, seed.wrapping_add(o * 101));
        sum += amp;
        amp *= 0.5;
        f *= 2.03;
    }
    v / sum
}

#[derive(Clone, Copy)]
enum ArtStyle {
    Sunset,
    Aurora,
    Bauhaus,
    Nebula,
    Topo,
    Orb,
    Rings,
    Waves,
}

fn render_art(w: u32, h: u32, style: ArtStyle, pal_hex: &[u32], seed: u32) -> image::RgbaImage {
    let pal: Vec<Rgb> = pal_hex.iter().map(|&c| hex(c)).collect();
    let aspect = w as f32 / h as f32;
    let mut rnd = seed.wrapping_mul(2_654_435_761) | 1;
    let mut next = move || {
        rnd ^= rnd << 13;
        rnd ^= rnd >> 17;
        rnd ^= rnd << 5;
        (rnd & 0xffff) as f32 / 65_536.0
    };
    let blobs: Vec<(f32, f32, f32, usize)> = (0..7)
        .map(|i| (next(), next(), 0.20 + 0.26 * next(), i % pal.len().max(1)))
        .collect();
    let cells: Vec<(u32, u32, usize, usize)> = (0..12)
        .map(|_| {
            (
                (next() * 6.0) as u32,
                (next() * 4.0) as u32,
                (next() * 100.0) as usize,
                (next() * 100.0) as usize,
            )
        })
        .collect();

    image::RgbaImage::from_fn(w, h, |px, py| {
        let u = px as f32 / w as f32;
        let v = py as f32 / h as f32;
        // Aspect-corrected coordinates centred at (cx, cy).
        let (cx, cy) = if aspect > 1.2 {
            (0.64, 0.44)
        } else {
            (0.50, 0.44)
        };
        let dx = (u - cx) * aspect;
        let dy = v - cy;

        let mut c: Rgb = match style {
            ArtStyle::Sunset => {
                let cloud = fbm(u * 3.5, v * 10.0, 4, seed) - 0.5;
                let mut col = ramp(&[pal[0], pal[1], pal[2]], v * 1.15 + cloud * 0.08);
                let r = (dx * dx + dy * dy).sqrt();
                let sun_r = 0.23;
                let glow = (-r * 2.6).exp();
                col = add(col, scale(pal[3], glow * 0.65));
                if r < sun_r {
                    let stripe = if dy > 0.04 {
                        let s = ((dy - 0.04) * 32.0).fract();
                        sstep(0.18, 0.28, s)
                    } else {
                        1.0
                    };
                    let sun_col = mix(pal[3], pal[4], ((dy / sun_r) + 1.0) * 0.5);
                    let edge = 1.0 - sstep(sun_r - 0.01, sun_r, r);
                    col = mix(col, sun_col, edge * stripe);
                }
                for (i, ridge_col) in pal[5..].iter().enumerate() {
                    let base = 0.62 + i as f32 * 0.11;
                    let freq = 2.6 + i as f32 * 1.3;
                    let amp = 0.09 - i as f32 * 0.015;
                    let h_line = base
                        + (fbm(u * freq + i as f32 * 3.1, 0.5, 4, seed + i as u32 * 19) - 0.5)
                            * amp
                            * 2.2;
                    let m = sstep(h_line - 0.004, h_line + 0.004, v);
                    col = mix(col, *ridge_col, m);
                }
                col
            }
            ArtStyle::Aurora => {
                let wx = u + 0.22 * (fbm(u * 2.2, v * 2.2, 4, seed) - 0.5);
                let wy = v + 0.22 * (fbm(u * 2.2 + 7.0, v * 2.2 + 3.0, 4, seed + 17) - 0.5);
                let mut col = mix(pal[0], pal[1], (wx * 0.5 + wy * 0.6).clamp(0.0, 1.0));
                for &(bx, by, br, pi) in &blobs {
                    let d = ((wx - bx).powi(2) + (wy - by).powi(2)).sqrt();
                    let k = (-((d / br).powi(2)) * 1.8).exp();
                    col = mix(col, pal[pi], k * 0.68);
                }
                // Luminous ribbon across the upper right.
                let rib = ((wy - 0.38 - 0.14 * (wx * 4.5 + 0.8).sin()).abs() * 9.0).clamp(0.0, 1.0);
                let rib_glow = (-rib * 2.8).exp();
                col = add(col, scale(pal[pal.len() - 1], rib_glow * 0.55));
                col
            }
            ArtStyle::Bauhaus => {
                let cols = if aspect > 1.2 { 5.0 } else { 3.0 };
                let rows = 3.0;
                let gx = (u * cols).floor() as u32;
                let gy = (v * rows).floor() as u32;
                let fx = (u * cols).fract();
                let fy = (v * rows).fract();
                let idx = ((gy * 7 + gx * 3) as usize) % cells.len();
                let (shape, rot, c1, c2) = cells[idx];
                let (rx, ry) = match rot % 4 {
                    0 => (fx, fy),
                    1 => (1.0 - fy, fx),
                    2 => (1.0 - fx, 1.0 - fy),
                    _ => (fy, 1.0 - fx),
                };
                let bg = pal[c1 % pal.len()];
                let fg = pal[(c2 + 1 + usize::from(c2 % pal.len() == c1 % pal.len())) % pal.len()];
                let hit = match shape % 5 {
                    0 => ((rx - 0.5).powi(2) + (ry - 0.5).powi(2)).sqrt() < 0.36,
                    1 => (rx * rx + ry * ry).sqrt() < 0.88,
                    2 => rx + ry < 1.0,
                    3 => rx < 0.5,
                    _ => ((ry * 5.0).floor() as i32) % 2 == 0,
                };
                let mut col = if hit { fg } else { bg };
                // Subtle diagonal vignette so text on the left stays legible.
                let vig = if aspect > 1.2 {
                    sstep(0.0, 0.72, u) * 0.72 + 0.28
                } else {
                    0.92
                };
                col = scale(col, vig);
                col
            }
            ArtStyle::Nebula => {
                let n1 = fbm(u * 3.0 * aspect, v * 3.0, 5, seed);
                let n2 = fbm(
                    u * 5.2 * aspect + n1 * 1.4,
                    v * 5.2 + n1 * 1.2,
                    4,
                    seed + 33,
                );
                let mut col = pal[0];
                col = mix(col, pal[1], sstep(0.28, 0.72, n1));
                col = mix(col, pal[2], sstep(0.38, 0.80, n2) * 0.85);
                col = add(col, scale(pal[3], sstep(0.55, 0.92, n1 * n2 * 1.8) * 0.9));
                // Starfield.
                let star = hash(px as i32, py as i32, seed + 99);
                if star > 0.9965 {
                    let b = (star - 0.9965) / 0.0035;
                    col = add(col, [b * 0.95, b * 0.96, b]);
                }
                col
            }
            ArtStyle::Topo => {
                let elev = fbm(u * 3.4 * aspect, v * 3.4, 5, seed);
                let mut col = mix(pal[0], pal[1], elev);
                let bands = (elev * 15.0).fract();
                let line = 1.0 - sstep(0.0, 0.055, bands.min(1.0 - bands));
                let major = if ((elev * 15.0).floor() as i32) % 3 == 0 {
                    1.0
                } else {
                    0.48
                };
                col = mix(col, pal[2], line * major);
                let glow = (-((dx * dx + dy * dy).sqrt()) * 1.6).exp();
                col = add(col, scale(pal[3], glow * 0.22));
                col
            }
            ArtStyle::Orb => {
                let mut col = ramp(&[pal[0], pal[1]], (v * 0.9 + u * 0.2).clamp(0.0, 1.0));
                let r = (dx * dx + dy * dy).sqrt();
                let orb_r = 0.28;
                // Soft ambient halo behind sphere.
                col = add(col, scale(pal[2], (-r * 2.4).exp() * 0.5));
                if r < orb_r {
                    let nx = dx / orb_r;
                    let ny = dy / orb_r;
                    let nz = (1.0 - (nx * nx + ny * ny)).max(0.0).sqrt();
                    let lx = -0.45_f32;
                    let ly = -0.52_f32;
                    let lz = 0.72_f32;
                    let diff = (nx * lx + ny * ly + nz * lz).max(0.0);
                    let spec = diff.powf(18.0);
                    let rim = (1.0 - nz).powf(3.0);
                    let body = mix(pal[1], pal[2], diff.powf(0.8));
                    let lit = add(
                        add(body, scale(pal[3], spec * 0.85)),
                        scale(pal[3], rim * 0.35),
                    );
                    let edge = 1.0 - sstep(orb_r - 0.008, orb_r, r);
                    col = mix(col, lit, edge);
                }
                col
            }
            ArtStyle::Rings => {
                let mut col = mix(pal[0], pal[1], v);
                let r = (dx * dx + dy * dy).sqrt();
                let ring = ((r * 16.0).sin() * 0.5 + 0.5).powf(5.0);
                let fade = (-r * 1.4).exp();
                col = mix(col, pal[2], ring * fade * 0.78);
                let core = (-r * 4.0).exp();
                col = add(col, scale(pal[3], core * 0.75));
                col
            }
            ArtStyle::Waves => {
                let mut col = pal[0];
                for (i, wcol) in pal[1..].iter().enumerate() {
                    let y0 = 0.24 + i as f32 * 0.17;
                    let wave = 0.06 * (u * 5.2 + i as f32 * 1.35).sin()
                        + 0.03 * (u * 10.5 - i as f32 * 0.8).cos();
                    let m = sstep(y0 + wave - 0.005, y0 + wave + 0.005, v);
                    col = mix(col, *wcol, m);
                }
                col
            }
        };

        // Subtle film grain so gradients never band.
        let grain = (hash(px as i32, py as i32, seed + 777) - 0.5) * 0.025;
        c = [
            (c[0] + grain).clamp(0.0, 1.0),
            (c[1] + grain).clamp(0.0, 1.0),
            (c[2] + grain).clamp(0.0, 1.0),
        ];
        image::Rgba([
            (c[0] * 255.0).round() as u8,
            (c[1] * 255.0).round() as u8,
            (c[2] * 255.0).round() as u8,
            255,
        ])
    })
}

fn rgba_to_slint(img: &image::RgbaImage) -> Image {
    let buf =
        SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(img.as_raw(), img.width(), img.height());
    Image::from_rgba8(buf)
}

fn settle_ui() {
    mock_elapsed_time(Duration::from_millis(25));
    mock_elapsed_time(Duration::from_millis(850));
}

fn save_webp(rgba: &[u8], w: u32, h: u32, out_webp: &Path, scratch: &Path) {
    let tmp_png = scratch.join("frame.png");
    let img = image::RgbaImage::from_raw(w, h, rgba.to_vec()).expect("valid snapshot RGBA buffer");
    img.save(&tmp_png).expect("write temporary PNG");

    let status = Command::new("ffmpeg")
        .args([
            "-y",
            "-loglevel",
            "error",
            "-i",
            tmp_png.to_str().unwrap(),
            "-c:v",
            "libwebp",
            "-quality",
            "94",
            "-compression_level",
            "6",
            out_webp.to_str().unwrap(),
        ])
        .status()
        .expect("run ffmpeg (make sure ffmpeg is on PATH)");
    assert!(
        status.success(),
        "ffmpeg failed encoding {}",
        out_webp.display()
    );
    let _ = std::fs::remove_file(&tmp_png);
    let size = std::fs::metadata(out_webp).map(|m| m.len()).unwrap_or(0);
    println!("wrote {} ({w}x{h}, {} KB)", out_webp.display(), size / 1024);
}

struct FixtureGame {
    name: &'static str,
    kind: &'static str,
    favorite: bool,
    style: ArtStyle,
    palette: &'static [u32],
    seed: u32,
    launches: u32,
    play_secs: u64,
    last_session: u64,
    longest: u64,
    days_ago: u64,
}

const FIXTURES: &[FixtureGame] = &[
    FixtureGame {
        name: "Starlight Pulse DX",
        kind: "spice",
        favorite: true,
        style: ArtStyle::Sunset,
        palette: &[
            0x0d102b, 0x3b185f, 0xa12568, 0xffb347, 0xff4d8d, 0x261242, 0x160c2b, 0x090814,
        ],
        seed: 101,
        launches: 42,
        play_secs: 67_200,
        last_session: 2_700,
        longest: 5_700,
        days_ago: 0,
    },
    FixtureGame {
        name: "Kinetic Horizon",
        kind: "spice",
        favorite: true,
        style: ArtStyle::Aurora,
        palette: &[0x081226, 0x112b4a, 0x1ec8c8, 0x6f4cff, 0x38f2d8],
        seed: 202,
        launches: 31,
        play_secs: 51_300,
        last_session: 2_100,
        longest: 4_800,
        days_ago: 1,
    },
    FixtureGame {
        name: "Chroma Drift",
        kind: "sega",
        favorite: true,
        style: ArtStyle::Bauhaus,
        palette: &[0x14213d, 0xe63946, 0xf4a261, 0x2a9d8f, 0xf1faee],
        seed: 303,
        launches: 26,
        play_secs: 39_900,
        last_session: 1_920,
        longest: 4_200,
        days_ago: 2,
    },
    FixtureGame {
        name: "Orbital Cadence",
        kind: "steam",
        favorite: false,
        style: ArtStyle::Nebula,
        palette: &[0x070816, 0x2d1458, 0xc22b8e, 0xff8fe0],
        seed: 404,
        launches: 19,
        play_secs: 33_600,
        last_session: 2_400,
        longest: 3_900,
        days_ago: 3,
    },
    FixtureGame {
        name: "Velvet Overdrive",
        kind: "spice",
        favorite: false,
        style: ArtStyle::Topo,
        palette: &[0x081c20, 0x0f3b3e, 0x43e8b7, 0x1bc99b],
        seed: 505,
        launches: 15,
        play_secs: 24_600,
        last_session: 1_500,
        longest: 3_300,
        days_ago: 5,
    },
    FixtureGame {
        name: "Solaris Beat",
        kind: "sega",
        favorite: false,
        style: ArtStyle::Orb,
        palette: &[0x1b1208, 0x4a290b, 0xf5a623, 0xfff0b3],
        seed: 606,
        launches: 12,
        play_secs: 18_600,
        last_session: 1_320,
        longest: 2_700,
        days_ago: 7,
    },
    FixtureGame {
        name: "Midnight Vector",
        kind: "steam",
        favorite: false,
        style: ArtStyle::Rings,
        palette: &[0x071024, 0x10224a, 0x4ca6ff, 0xa8e0ff],
        seed: 707,
        launches: 11,
        play_secs: 16_500,
        last_session: 1_200,
        longest: 2_400,
        days_ago: 9,
    },
    FixtureGame {
        name: "Paper Lanterns",
        kind: "generic",
        favorite: false,
        style: ArtStyle::Waves,
        palette: &[0x181326, 0x3b234a, 0x8f2d56, 0xd81159, 0xffbc42],
        seed: 808,
        launches: 7,
        play_secs: 9_900,
        last_session: 960,
        longest: 1_800,
        days_ago: 12,
    },
];

fn apply_focus_visuals(app: &AppWindow, banners: &[(Image, Option<(Color, Color)>)], idx: usize) {
    app.set_focused_index(idx as i32);
    app.invoke_focus_changed();
    let (banner_img, accents) = &banners[idx];
    app.set_backdrop_flip(false);
    app.set_backdrop_dir_a(0.0);
    app.set_backdrop_a(banner_img.clone());
    app.set_backdrop_has(true);
    app.set_hero_banner(banner_img.clone());
    app.set_hero_has_banner(true);
    let theme = app.global::<Theme>();
    if let Some((a, b)) = *accents {
        theme.set_accent_a(a);
        theme.set_accent_b(b);
    }
    settle_ui();
    // Re-apply after settle in case the async hero worker wrote fallback colors.
    if let Some((a, b)) = *accents {
        theme.set_accent_a(a);
        theme.set_accent_b(b);
    }
}

fn snap_app(app: &AppWindow, w: u32, h: u32, out_webp: &Path, scratch: &Path) {
    app.window().set_size(PhysicalSize::new(w, h));
    app.set_viewport_w(w as i32);
    app.set_viewport_h(h as i32);
    settle_ui();
    let snap = app.window().take_snapshot().expect("AppWindow snapshot");
    save_webp(
        snap.as_bytes(),
        snap.width(),
        snap.height(),
        out_webp,
        scratch,
    );
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let out_dir = args
        .windows(2)
        .find(|w| w[0] == "--out")
        .map(|w| PathBuf::from(&w[1]))
        .unwrap_or_else(|| {
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("..")
                .join("docs")
                .join("images")
        });
    std::fs::create_dir_all(&out_dir).expect("create docs/images");

    slint::platform::set_platform(Box::new(TestingBackend::new(TestingBackendOptions {
        mock_time: true,
        threading: true,
        renderer_name: Some("software".into()),
    })))
    .expect("init Slint headless software backend");

    let dir = scratch_dir("readme_media");
    let art_dir = dir.join("art");
    std::fs::create_dir_all(&art_dir).unwrap();

    // Generate procedural covers & banners and compute exact accent palettes.
    let mut cover_imgs: Vec<Image> = Vec::with_capacity(FIXTURES.len());
    let mut banner_data: Vec<(Image, Option<(Color, Color)>)> = Vec::with_capacity(FIXTURES.len());
    let mut games = Vec::with_capacity(FIXTURES.len());

    let spice_server = ServerProfile {
        id: Uuid::new_v4(),
        name: "Home Cabinet".into(),
        url: "http://cabinet.local:8083/".into(),
        pcbid: "01234567890123456789".into(),
        segatools: false,
        keychip: String::new(),
    };
    let sega_server = ServerProfile {
        id: Uuid::new_v4(),
        name: "Local ALL.Net".into(),
        url: "http://allnet.local:8080/".into(),
        pcbid: String::new(),
        segatools: true,
        keychip: "A69E-01A12345678".into(),
    };

    let now_unix: u64 = marquee_slint::clock::now_unix() as u64;
    let mut cfg = Config::default();
    cfg.settings.sort_mode = "manual".into();
    cfg.settings.fullscreen = true;
    cfg.settings.attract = false;
    cfg.settings.second_screen = true;
    cfg.settings.touch_routing = true;
    cfg.library.servers = vec![spice_server.clone(), sega_server.clone()];

    for (i, f) in FIXTURES.iter().enumerate() {
        let cover_rgba = render_art(540, 720, f.style, f.palette, f.seed);
        let banner_rgba = render_art(1600, 900, f.style, f.palette, f.seed + 50);

        let cover_path = art_dir.join(format!("cover_{i}.png"));
        let banner_path = art_dir.join(format!("banner_{i}.png"));
        cover_rgba.save(&cover_path).unwrap();
        banner_rgba.save(&banner_path).unwrap();

        let accents = palette::accents(banner_rgba.as_raw(), 1600, 900)
            .map(|(a, b)| {
                (
                    Color::from_rgb_u8(a.0, a.1, a.2),
                    Color::from_rgb_u8(b.0, b.1, b.2),
                )
            })
            .or_else(|| {
                let c1 = f.palette[f.palette.len().saturating_sub(2)];
                let r = ((c1 >> 16) & 255) as u8;
                let g = ((c1 >> 8) & 255) as u8;
                let b = (c1 & 255) as u8;
                Some((
                    Color::from_rgb_u8(r, g, b),
                    Color::from_rgb_u8(
                        r.saturating_sub(30),
                        g.saturating_sub(65),
                        b.saturating_add(15),
                    ),
                ))
            });
        cover_imgs.push(rgba_to_slint(&cover_rgba));
        banner_data.push((rgba_to_slint(&banner_rgba), accents));

        let mut g = GameEntry {
            id: Uuid::new_v4(),
            name: f.name.into(),
            favorite: f.favorite,
            icon_path: cover_path.to_str().unwrap().into(),
            banner: Some(banner_path.to_str().unwrap().into()),
            ..GameEntry::default()
        };
        match f.kind {
            "spice" => {
                g.folder = format!(r"D:\Arcade\{}", f.name.replace(' ', ""));
                g.exe = "spice64.exe".into();
                g.server_id = Some(spice_server.id);
                g.args = vec!["-iidxsounddevice asio -iidxasio \"Marquee ASIO\"".into()];
            }
            "sega" => {
                g.segatools = true;
                g.folder = format!(r"D:\Arcade\{}", f.name.replace(' ', ""));
                g.exe = "start.bat".into();
                g.server_id = Some(sega_server.id);
            }
            "steam" => {
                g.steam_appid = 900_000 + i as u32;
            }
            _ => {
                g.generic = true;
                g.exe = format!(r"D:\Games\{}.exe", f.name.replace(' ', ""));
            }
        }

        cfg.stats.games.insert(
            g.id,
            GameStats {
                launch_count: f.launches,
                play_seconds: f.play_secs,
                last_played: now_unix - f.days_ago * 86_400,
                last_session: f.last_session,
                longest_session: f.longest,
                ..GameStats::default()
            },
        );
        games.push(g);
    }

    // Seed believable 20-week daily activity for the heatmap and 12-day streak.
    let today_day = now_unix / 86_400;
    for d in 0..140u64 {
        let day = today_day - d;
        let secs = if d < 12 {
            1_800 + ((d * 733 + 500) % 4_200)
        } else if (d * 37 + 11) % 5 < 3 {
            900 + ((d * 1_193) % 5_400)
        } else {
            0
        };
        if secs > 0 {
            // Day key formatted YYYY-MM-DD using civil date math.
            let z = day as i64 + 719_468;
            let era = z.div_euclid(146_097);
            let doe = z - era * 146_097;
            let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
            let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
            let mp = (5 * doy + 2) / 153;
            let dd = doy - (153 * mp + 2) / 5 + 1;
            let mm = if mp < 10 { mp + 3 } else { mp - 9 };
            let yy = yoe + era * 400 + i64::from(mm <= 2);
            let key = format!("{yy:04}-{mm:02}-{dd:02}");
            let target_id = games[(d as usize) % games.len()].id;
            if let Some(gs) = cfg.stats.games.get_mut(&target_id) {
                gs.days.insert(key, secs);
            }
        }
    }

    cfg.library.games = games;

    config::set_config_dir_override(Some(dir.clone()));
    cfg.save_settings().unwrap();
    cfg.save_library().unwrap();
    cfg.save_stats().unwrap();
    config::flush_saves();
    config::set_config_dir_override(None);

    let t = TestApp::mount(dir.clone()).expect("mount showcase app");
    t.app.set_clock_text("20:42".into());
    t.app.set_now_unix(now_unix as i32);
    t.app.set_app_version("2026.12.7.1".into());
    t.app
        .global::<marquee_slint::About>()
        .set_version("2026.12.7.1".into());

    // Populate server reachability & general prefs up front so every shot shows live server status.
    let srvs = t.app.global::<Servers>();
    srvs.set_health(ModelRc::from(Rc::new(VecModel::from(vec![1, 1]))));
    srvs.set_ping_ms(ModelRc::from(Rc::new(VecModel::from(vec![4, 2]))));

    // Patch every tile's real cover image into the live games model.
    let games_model = t.app.get_games();
    for (i, img) in cover_imgs.iter().enumerate() {
        if let Some(mut row) = games_model.row_data(i) {
            row.cover = img.clone();
            row.has_cover = true;
            games_model.set_row_data(i, row);
        }
    }

    // 1. Hero shot: Main carousel (Dark theme, Starlight Pulse DX).
    apply_focus_visuals(&t.app, &banner_data, 0);
    snap_app(&t.app, 1600, 900, &out_dir.join("carousel.webp"), &dir);

    // 2. Play Stats panel (over Kinetic Horizon).
    apply_focus_visuals(&t.app, &banner_data, 1);
    t.app.invoke_open_stats();
    snap_app(&t.app, 1600, 900, &out_dir.join("stats.webp"), &dir);
    t.app.set_stats_open(false);
    settle_ui();

    // 3. Controls panel (over Chroma Drift, with live arcade controller + binds).
    apply_focus_visuals(&t.app, &banner_data, 2);
    let ctrl = t.app.global::<Controls>();
    ctrl.set_elevated(true);
    ctrl.set_force_stop_hotkey("Ctrl+Shift+Escape".into());
    ctrl.set_live_devices(ModelRc::from(Rc::new(VecModel::from(vec![LiveDevice {
        id: "hid-arcade-deck".into(),
        name: "Arcade Deck Controller".into(),
        added: true,
        buttons: ModelRc::from(Rc::new(VecModel::from(vec![
            true, false, false, true, false, false, false, false, false, false, false, false,
        ]))),
        axes: ModelRc::from(Rc::new(VecModel::from(vec![0.35_f32, -0.18_f32]))),
    }]))));
    let bind = |action: &str, label: &str, pretty: &str| BindRow {
        action: action.into(),
        label: label.into(),
        pretty: pretty.into(),
        bound: !pretty.is_empty(),
    };
    ctrl.set_pad_profiles(ModelRc::from(Rc::new(VecModel::from(vec![PadProfile {
        id: "hid-arcade-deck".into(),
        name: "Arcade Deck Controller".into(),
        relative_axis: true,
        nav: ModelRc::from(Rc::new(VecModel::from(vec![
            bind("nav_left", "Browse left", "Axis X- (spin)"),
            bind("nav_right", "Browse right", "Axis X+ (spin)"),
            bind("nav_up", "Up", "D-Pad Up"),
            bind("nav_down", "Down", "D-Pad Down"),
            bind("launch", "Launch / Select", "Button 1"),
            bind("back", "Back / Cancel", "Button 2"),
        ]))),
        game: ModelRc::from(Rc::new(VecModel::from(vec![
            bind("favorite", "Favorite", "Button 4"),
            bind("stop", "Stop game", "Button 9"),
        ]))),
        app: ModelRc::from(Rc::new(VecModel::from(vec![
            bind("settings", "Settings", "Button 10"),
            bind("stats", "Stats", "Button 8"),
        ]))),
    }]))));
    ctrl.set_pad_connected(ModelRc::from(Rc::new(VecModel::from(vec![true]))));
    ctrl.set_expanded_pad_id("hid-arcade-deck".into());
    ctrl.set_kb_expanded(false);
    t.app.set_controls_open(true);
    snap_app(&t.app, 1600, 900, &out_dir.join("controls.webp"), &dir);
    t.app.set_controls_open(false);
    settle_ui();

    // 4. Settings panel (over Velvet Overdrive, showcasing Marquee ASIO + Servers).
    apply_focus_visuals(&t.app, &banner_data, 4);
    let audio = t.app.global::<Audio>();
    audio.set_available(true);
    audio.set_registered(true);
    audio.set_reg_status("Installed (2026.12.7.1)".into());
    audio.set_reg_action("".into());
    audio.set_driver_options(ModelRc::from(Rc::new(VecModel::from(vec![
        "USB Audio ASIO".into(),
        "Studio Interface ASIO".into(),
    ]))));
    audio.set_driver_index(0);
    audio.set_buffer_options(ModelRc::from(Rc::new(VecModel::from(vec![
        "Auto".into(),
        "16".into(),
        "32".into(),
        "64".into(),
        "128".into(),
        "256".into(),
    ]))));
    audio.set_buffer_index(0);
    audio.set_mirror_options(ModelRc::from(Rc::new(VecModel::from(vec![
        "Off".into(),
        "CABLE Input (VB-Audio Virtual Cable)".into(),
    ]))));
    audio.set_mirror_index(1);
    audio.set_output_volume(100);
    audio.set_loopback_volume(85);
    audio.set_last_session("44.1 kHz · 128 frames · 0 dropouts".into());

    let prefs = t.app.global::<Prefs>();
    prefs.set_touch_routing_available(true);
    prefs.set_touch_routing(true);
    prefs.set_spice_version("2026-12-01".into());

    t.app.set_settings_open(true);
    settle_ui();
    // Walk controller focus down to LoopbackVolume so both ASIO faders and the
    // last-session line sit cleanly inside the Settings panel.
    for _ in 0..36 {
        t.send_pad_action(Action::NavDown, true);
        if t.app.global::<Nav>().get_settings() == SettingsSlot::LoopbackVolume {
            break;
        }
    }
    snap_app(&t.app, 1600, 900, &out_dir.join("settings.webp"), &dir);
    t.app.set_settings_open(false);
    settle_ui();

    // 5. Session Recap overlay (over Orbital Cadence).
    apply_focus_visuals(&t.app, &banner_data, 3);
    let recap = t.app.global::<Recap>();
    recap.set_game("Orbital Cadence".into());
    recap.set_session_secs(2_700);
    recap.set_total_secs(36_300);
    recap.set_plays(20);
    recap.set_longest_secs(3_900);
    recap.set_new_record(true);
    recap.set_milestone("10 hours played".into());
    recap.set_next_milestone("5 plays to 25 plays".into());
    let heat: Vec<i32> = (0..140)
        .map(|i| match (i * 19 + 7) % 11 {
            0..=3 => 0,
            4..=6 => 1,
            7..=8 => 2,
            9 => 3,
            _ => 4,
        })
        .collect();
    recap.set_heat(ModelRc::from(Rc::new(VecModel::from(heat))));
    recap.invoke_open();
    snap_app(&t.app, 1600, 900, &out_dir.join("recap.webp"), &dir);
    recap.set_shown(false);
    settle_ui();

    // 6. Light theme (Solaris Beat focused, warm amber accent).
    let light_idx = (0..prefs.get_theme_names().row_count())
        .find(|&i| {
            prefs
                .get_theme_names()
                .row_data(i)
                .is_some_and(|s| s.to_ascii_lowercase().contains("light"))
        })
        .unwrap_or(1) as i32;
    prefs.invoke_theme_selected(light_idx);
    apply_focus_visuals(&t.app, &banner_data, 5);
    t.app
        .global::<Theme>()
        .set_accent_a(Color::from_rgb_u8(0xe0, 0x8a, 0x1e));
    t.app
        .global::<Theme>()
        .set_accent_b(Color::from_rgb_u8(0xc7, 0x4b, 0x16));
    snap_app(
        &t.app,
        1600,
        900,
        &out_dir.join("carousel-light.webp"),
        &dir,
    );

    // Restore dark theme before rendering the subscreen window.
    prefs.invoke_theme_selected(0);
    apply_focus_visuals(&t.app, &banner_data, 0);

    // 7. Second-screen touchscreen Quick Launch window (MarqueeWindow).
    let marquee = MarqueeWindow::new().expect("create MarqueeWindow");
    marquee.global::<Theme>().set_dark(true);
    if let Some((a, b)) = banner_data[0].1 {
        marquee.global::<Theme>().set_accent_a(a);
        marquee.global::<Theme>().set_accent_b(b);
    }
    marquee.set_games(t.app.get_games());
    marquee.set_warming(false);
    marquee.set_clock_text("20:42".into());
    marquee.set_show_volume(true);
    marquee.set_output_volume(100);
    marquee.set_loopback_volume(85);
    marquee.set_loopback_enabled(true);
    marquee.window().set_size(PhysicalSize::new(1280, 720));
    settle_ui();
    let msnap = marquee
        .window()
        .take_snapshot()
        .expect("MarqueeWindow snapshot");
    save_webp(
        msnap.as_bytes(),
        msnap.width(),
        msnap.height(),
        &out_dir.join("subscreen.webp"),
        &dir,
    );

    drop(marquee);
    drop(t);
    cleanup_dir(&dir);
}
