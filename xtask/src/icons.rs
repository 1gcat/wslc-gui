use std::fs::{self, File};
use std::io::BufWriter;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow};
use ico::{IconDir, IconDirEntry, IconImage, ResourceType};
use resvg::usvg::{Options, Resolvers, Tree};
use tiny_skia::{Color, FillRule, Paint, PathBuilder, Pixmap, Transform};

const ICO_SIZES: &[u32] = &[16, 24, 32, 48, 64, 128, 256];
const TRAY_SIZE: u32 = 32;

#[derive(Debug, Clone)]
pub struct GeneratedIcons {
    pub app_ico: PathBuf,
    pub tray_healthy: PathBuf,
    pub tray_attention: PathBuf,
    pub tray_error: PathBuf,
    pub tray_idle: PathBuf,
    pub tray_healthy_rgba: PathBuf,
    pub tray_attention_rgba: PathBuf,
    pub tray_error_rgba: PathBuf,
    pub tray_idle_rgba: PathBuf,
}

#[derive(Debug, Clone, Copy)]
struct TrayVariant {
    name: &'static str,
    badge_rgb: (u8, u8, u8),
}

const TRAY_VARIANTS: &[TrayVariant] = &[
    TrayVariant {
        name: "healthy",
        badge_rgb: (0x10, 0xB9, 0x81), // Emerald #10B981
    },
    TrayVariant {
        name: "attention",
        badge_rgb: (0xF5, 0x9E, 0x0B), // Amber #F59E0B
    },
    TrayVariant {
        name: "error",
        badge_rgb: (0xEF, 0x44, 0x44), // Rose #EF4444
    },
    TrayVariant {
        name: "idle",
        badge_rgb: (0x64, 0x74, 0x8B), // Slate #64748B
    },
];

pub fn generate_all_icons(assets_dir: &Path, out_dir: &Path) -> Result<GeneratedIcons> {
    fs::create_dir_all(out_dir)
        .with_context(|| format!("failed to create output directory {}", out_dir.display()))?;

    let logo_tree = load_svg(&assets_dir.join("logo.svg"))?;
    let tray_tree = load_svg(&assets_dir.join("tray-glyph.svg"))?;

    let app_ico = out_dir.join("app.ico");
    write_multi_res_ico(&logo_tree, &app_ico)?;

    let mut png_paths = Vec::with_capacity(TRAY_VARIANTS.len());
    let mut rgba_paths = Vec::with_capacity(TRAY_VARIANTS.len());

    for variant in TRAY_VARIANTS {
        let mut pixmap = render_tree(&tray_tree, TRAY_SIZE)?;
        draw_status_badge(&mut pixmap, variant.badge_rgb)?;

        let png_path = out_dir.join(format!("tray-{}.png", variant.name));
        let png_bytes = pixmap
            .encode_png()
            .with_context(|| format!("failed to encode {}", png_path.display()))?;
        fs::write(&png_path, png_bytes)
            .with_context(|| format!("failed to write {}", png_path.display()))?;

        let rgba_path = out_dir.join(format!("tray-{}.rgba", variant.name));
        let rgba_bytes = pixmap_to_straight_rgba(&pixmap);
        fs::write(&rgba_path, rgba_bytes)
            .with_context(|| format!("failed to write {}", rgba_path.display()))?;

        png_paths.push(png_path);
        rgba_paths.push(rgba_path);
    }

    Ok(GeneratedIcons {
        app_ico,
        tray_healthy: png_paths[0].clone(),
        tray_attention: png_paths[1].clone(),
        tray_error: png_paths[2].clone(),
        tray_idle: png_paths[3].clone(),
        tray_healthy_rgba: rgba_paths[0].clone(),
        tray_attention_rgba: rgba_paths[1].clone(),
        tray_error_rgba: rgba_paths[2].clone(),
        tray_idle_rgba: rgba_paths[3].clone(),
    })
}

pub fn render_svg_png(svg_path: &Path, size: u32, out_path: &Path) -> Result<()> {
    let tree = load_svg(svg_path)?;
    let pixmap = render_tree(&tree, size)?;
    let bytes = pixmap
        .encode_png()
        .with_context(|| format!("failed to encode {}", out_path.display()))?;
    fs::write(out_path, bytes)
        .with_context(|| format!("failed to write {}", out_path.display()))?;
    Ok(())
}

fn load_svg(path: &Path) -> Result<Tree> {
    let data = fs::read(path).with_context(|| format!("failed to read SVG {}", path.display()))?;
    let options = Options::default();
    let resolvers = Resolvers::default();
    Tree::from_data(&data, &options, &resolvers)
        .with_context(|| format!("failed to parse SVG {}", path.display()))
}

fn render_tree(tree: &Tree, target_size: u32) -> Result<Pixmap> {
    let mut pixmap = Pixmap::new(target_size, target_size)
        .ok_or_else(|| anyhow!("failed to allocate {target_size}x{target_size} pixmap"))?;

    let svg_size = tree.size();
    let scale_x = target_size as f32 / svg_size.width();
    let scale_y = target_size as f32 / svg_size.height();
    let scale = scale_x.min(scale_y);
    let offset_x = (target_size as f32 - svg_size.width() * scale) * 0.5;
    let offset_y = (target_size as f32 - svg_size.height() * scale) * 0.5;
    let transform = Transform::from_scale(scale, scale).post_translate(offset_x, offset_y);

    resvg::render(tree, transform, &mut pixmap.as_mut());
    Ok(pixmap)
}

fn write_multi_res_ico(tree: &Tree, out_path: &Path) -> Result<()> {
    let mut icon_dir = IconDir::new(ResourceType::Icon);
    for &size in ICO_SIZES {
        let pixmap = render_tree(tree, size)?;
        let rgba = pixmap_to_straight_rgba(&pixmap);
        let image = IconImage::from_rgba_data(size, size, rgba);
        let entry = IconDirEntry::encode(&image)
            .with_context(|| format!("failed to encode {size}x{size} ICO frame"))?;
        icon_dir.add_entry(entry);
    }

    let file =
        File::create(out_path).with_context(|| format!("failed to create {}", out_path.display()))?;
    let writer = BufWriter::new(file);
    icon_dir
        .write(writer)
        .with_context(|| format!("failed to write ICO {}", out_path.display()))?;
    Ok(())
}

fn draw_status_badge(pixmap: &mut Pixmap, (r, g, b): (u8, u8, u8)) -> Result<()> {
    let center = 23.5_f32;
    fill_circle(pixmap, center, center, 6.8, Color::from_rgba8(0x0F, 0x17, 0x2A, 0xFF))?;
    fill_circle(pixmap, center, center, 4.8, Color::from_rgba8(r, g, b, 0xFF))?;
    Ok(())
}

fn fill_circle(pixmap: &mut Pixmap, cx: f32, cy: f32, radius: f32, color: Color) -> Result<()> {
    let path = PathBuilder::from_circle(cx, cy, radius)
        .ok_or_else(|| anyhow!("failed to construct circle path ({cx}, {cy}, r={radius})"))?;
    let mut paint = Paint::default();
    paint.set_color(color);
    paint.anti_alias = true;
    pixmap.fill_path(
        &path,
        &paint,
        FillRule::Winding,
        Transform::identity(),
        None,
    );
    Ok(())
}

fn pixmap_to_straight_rgba(pixmap: &Pixmap) -> Vec<u8> {
    let mut out = Vec::with_capacity(pixmap.data().len());
    for px in pixmap.pixels() {
        let straight = px.demultiply();
        out.push(straight.red());
        out.push(straight.green());
        out.push(straight.blue());
        out.push(straight.alpha());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_valid_multi_res_ico_and_four_tray_pngs_and_rgbas() {
        let tmp = tempfile::tempdir().unwrap();
        let res = generate_all_icons(Path::new("../assets"), tmp.path()).unwrap();
        assert!(res.app_ico.exists());
        let ico_dir = ico::IconDir::read(std::fs::File::open(&res.app_ico).unwrap()).unwrap();
        let widths: Vec<u32> = ico_dir.entries().iter().map(|e| e.width()).collect();
        assert_eq!(widths, vec![16, 24, 32, 48, 64, 128, 256]);
        for p in [
            &res.tray_healthy,
            &res.tray_attention,
            &res.tray_error,
            &res.tray_idle,
        ] {
            assert!(p.exists(), "missing tray PNG: {}", p.display());
            let bytes = std::fs::read(p).unwrap();
            assert!(bytes.len() > 100);
            assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");
        }
        for p in [
            &res.tray_healthy_rgba,
            &res.tray_attention_rgba,
            &res.tray_error_rgba,
            &res.tray_idle_rgba,
        ] {
            assert!(p.exists(), "missing tray RGBA: {}", p.display());
            assert_eq!(std::fs::metadata(p).unwrap().len(), 32 * 32 * 4);
        }
        // Distinct badge colors must yield distinct RGBA buffers.
        let healthy = std::fs::read(&res.tray_healthy_rgba).unwrap();
        let error = std::fs::read(&res.tray_error_rgba).unwrap();
        assert_ne!(healthy, error);
    }
}
