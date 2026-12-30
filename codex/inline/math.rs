//! Render a formula on a cache miss. Both the editor and the transcript use this path.
use super::{
    CellSize, FilterType, Metadata, cache_directory, cache_key, imageops, pad, read_image,
    valid_cell,
};
use image::{Rgb, RgbImage};
use std::{
    fs,
    process::{Command, Stdio},
    sync::LazyLock,
};

const TEMPLATE: &str = include_str!("formula.tex");
const SELECTED: (u32, u32) = (0xf8f8f2, 0x282a36);

fn theme() -> (u32, u32) {
    match std::env::var("CODEX_INLINE_MATH_THEME")
        .unwrap_or_default()
        .trim()
        .to_lowercase()
        .as_str()
    {
        "terminal" => (0x282c34, 0xffffff),
        "mint" => (0x282c34, 0x70c0b1),
        "lavender" => (0x332f40, 0xe1c7f5),
        _ => (0x282c34, 0xf0c674),
    }
}

fn allowed(source: &str) -> bool {
    static BLOCKED: LazyLock<regex_lite::Regex> = LazyLock::new(|| {
        regex_lite::Regex::new(r"\\(?:input|include|write|read|openin|openout|catcode|csname|def|let|loop|special|usepackage|documentclass|pdf\w*)(?:[^a-zA-Z]|$)").unwrap()
    });
    source.len() <= 8192 && !BLOCKED.is_match(source)
}

fn raster(source: &str, cols: u16, cell: CellSize, rows: u32) -> Option<(RgbImage, bool)> {
    if !valid_cell(cell) {
        return None;
    }
    let tmp = tempfile::Builder::new().prefix("codex-math-").tempdir().ok()?;
    let dir = tmp.path();
    let style = if rows == 1 { r"\textstyle" } else { r"\displaystyle" };
    fs::write(dir.join("math.tex"), TEMPLATE.replace("%s", &format!("{style} {source}"))).ok()?;
    let run = |name: &str, args: &[&str]| {
        let mut cmd = Command::new(name);
        cmd.args(args)
            .current_dir(dir)
            .env("openin_any", "p")
            .env("openout_any", "p")
            .stdout(Stdio::null());
        super::run_tool(cmd, 12).ok()?.success().then_some(())
    };
    run(
        "pdflatex",
        &["-no-shell-escape", "-interaction=nonstopmode", "-halt-on-error", "math.tex"],
    )?;
    let [w, h] = cell.map(u32::from);
    let dpi = (180.0 * f64::from(h) / 16.0 * 0.7).round_ties_even().to_string();
    run("pdftoppm", &["-singlefile", "-r", &dpi, "-png", "math.pdf", "math"])?;
    let mut image = read_image(&dir.join("math.png"))?;
    let (x, y) = (u32::from(cols.clamp(1, 240)) * w, rows * h);
    let full = image.width() <= x;
    if !full || image.height() > y {
        let scale = (x as f64 / image.width() as f64).min(y as f64 / image.height() as f64);
        let fit = |v| (v as f64 * scale).round().max(1.0) as u32;
        image =
            imageops::resize(&image, fit(image.width()), fit(image.height()), FilterType::Lanczos3);
    }
    let width = image.width().div_ceil(w) * w;
    let height = image.height().div_ceil(h) * h;
    Some((pad(image, width, height, false), full))
}

// Preserve colored TeX accents against the dark theme. Selection uses total ink coverage.
fn tint(image: &mut RgbImage, (bg, ink): (u32, u32), selected: bool) {
    // TeX mostly produces grayscale pixels. Blend each possible shade only once.
    let shades: [[u8; 3]; 256] = std::array::from_fn(|i| {
        let gray = i as u32;
        [16, 8, 0].map(|shift| {
            let paper = (bg >> shift) & 255;
            let text = (ink >> shift) & 255;
            ((paper * gray + text * (255 - gray)) / 255) as u8
        })
    });
    for Rgb(rgb) in image.pixels_mut() {
        let low = *rgb.iter().min().unwrap();
        let high = if selected { low } else { *rgb.iter().max().unwrap() };
        let base = shades[usize::from(high)];
        if low == high {
            *rgb = base;
            continue;
        }
        let lift = (f64::from(high - low) * 0.32).round_ties_even() as u8;
        for (value, shade) in rgb.iter_mut().zip(base) {
            let accent = (f64::from(*value - low) * 0.55).round_ties_even() as u8;
            *value = shade.saturating_add(accent + lift);
        }
    }
}

pub fn draft(source: &str, cols: u16, cell: CellSize) -> Option<RgbImage> {
    if !allowed(source) {
        return None;
    }
    let (mut image, _) = raster(source, cols, cell, 6)?;
    tint(&mut image, theme(), false);
    Some(image)
}

pub fn render(source: &str, cols: u16, cell: CellSize) -> Option<Metadata> {
    let (body, rows) = [("$$", "$$", 30), (r"\[", r"\]", 30), (r"\(", r"\)", 1), ("$", "$", 1)]
        .into_iter()
        .find_map(|(open, close, rows)| {
            Some((source.strip_prefix(open)?.strip_suffix(close)?, rows))
        })?;
    if !allowed(body) {
        return None;
    }
    let cache = cache_directory();
    let colors = theme();
    let [w, h] = cell;
    let selection = |key: &str| cache_key(format!("selected:{key}"));
    let cached = |key: &str| {
        let hit = Metadata::read(&cache, key)?;
        let selected = hit.selected_key.as_ref()?;
        if hit.cell != cell || hit.cols > cols || *selected != selection(key) {
            return None;
        }
        let selected = cache.join(selected);
        (cache.join(key).join("image.png").is_file()
            && selected.join("image.png").is_file()
            && selected.join("media.json").is_file())
        .then_some(hit)
    };
    // Only scaled copies depend on the pane width. Hash the LaTeX once.
    let full = cache_key(format!("math-v4:{cell:?}:{colors:?}:{SELECTED:?}:{source}"));
    if let Some(hit) = cached(&full) {
        return Some(hit);
    }
    let scaled = cache_key(format!("scaled:{full}:{cols}"));
    if let Some(hit) = cached(&scaled) {
        return Some(hit);
    }
    let (mut image, fits) = raster(body, cols, cell, rows)?;
    let width = (image.width() / u32::from(w)) as u16;
    let rows = (image.height() / u32::from(h)) as u16;
    let key = if fits { full } else { scaled };
    let selected = Metadata::new(selection(&key), width, rows, cell);
    let mut highlight = image.clone();
    tint(&mut highlight, SELECTED, true);
    selected.save_png(&cache, &highlight)?;

    let normal = Metadata { key, selected_key: Some(selected.key), ..selected };
    tint(&mut image, colors, false);
    normal.save_png(&cache, &image)?;
    Some(normal)
}
