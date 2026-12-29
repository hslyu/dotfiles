//! Render a formula on a cache miss. Both the editor and the transcript use this path.
use super::{
    CellSize, FilterType, Metadata, cache_directory, cache_key, imageops, pad, read_image,
    valid_cell,
};
use image::{Rgb, RgbImage};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::Write,
    path::Path,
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
    fs::write(dir.join("math.tex"), TEMPLATE.replace("%s", source)).ok()?;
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
    for Rgb(rgb) in image.pixels_mut() {
        let low = *rgb.iter().min().unwrap();
        let high = if selected { low } else { *rgb.iter().max().unwrap() };
        let lift = (f64::from(high - low) * 0.32).round_ties_even() as u32;
        for (value, shift) in rgb.iter_mut().zip([16, 8, 0]) {
            let base = ((bg >> shift) & 255) * u32::from(high)
                + ((ink >> shift) & 255) * u32::from(255 - high);
            let accent = if selected {
                0
            } else {
                (f64::from(*value - low) * 0.55).round_ties_even() as u32
            };
            *value = (base / 255 + accent + lift).min(255) as u8;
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

#[derive(Serialize, Deserialize)]
pub struct Formula {
    #[serde(flatten)]
    pub media: Metadata,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selected_key: Option<String>,
}

impl Formula {
    fn save(&self, cache: &Path, image: &RgbImage) -> Option<()> {
        let dir = cache.join(&self.media.key);
        fs::create_dir_all(&dir).ok()?;
        let mut file = tempfile::NamedTempFile::new_in(&dir).ok()?;
        image.write_to(&mut file, image::ImageFormat::Png).ok()?;
        file.persist(dir.join("image.png")).ok()?;
        let mut json = tempfile::NamedTempFile::new_in(&dir).ok()?;
        json.write_all(&serde_json::to_vec(self).ok()?).ok()?;
        json.persist(dir.join("media.json")).ok()?;
        Some(())
    }
}

pub fn display(source: &str, cols: u16, cell: CellSize) -> Option<Formula> {
    let body = source
        .strip_prefix("$$")
        .and_then(|s| s.strip_suffix("$$"))
        .or_else(|| source.strip_prefix(r"\[")?.strip_suffix(r"\]"))?;
    if !allowed(body) {
        return None;
    }
    let cache = cache_directory();
    let colors @ (bg, ink) = theme();
    let [w, h] = cell;
    // Keep v3 keys stable, including the original delimiters and the selection colors.
    let key = |width| {
        cache_key(format!(
            "v3:display_math:{width}:({w}, {h}):0.7:#{bg:06x}:#{ink:06x}:('#{:06x}', '#{:06x}'):{source}",
            SELECTED.0, SELECTED.1
        ))
    };
    let selection = |key: &str| cache_key(format!("selected:{key}"));
    let cached = |key: &str| {
        let dir = cache.join(key);
        let hit: Formula = serde_json::from_slice(&fs::read(dir.join("media.json")).ok()?).ok()?;
        let selected = hit.selected_key.as_ref()?;
        (hit.media.valid_for(key)
            && hit.media.cell == cell
            && hit.media.cols <= cols
            && *selected == selection(key)
            && dir.join("image.png").is_file()
            && cache.join(selected).join("image.png").is_file()
            && cache.join(selected).join("media.json").is_file())
        .then_some(hit)
    };
    let full = key(240);
    if let Some(hit) = cached(&full).or_else(|| if cols < 240 { cached(&key(cols)) } else { None })
    {
        return Some(hit);
    }
    let (mut image, fits) = raster(body, cols, cell, 30)?;
    let width = (image.width() / u32::from(w)) as u16;
    let rows = (image.height() / u32::from(h)) as u16;
    let key = if fits { full } else { key(cols) };
    let media = Metadata { key: selection(&key), cols: width, rows, cell };
    let mut result = Formula { media, selected_key: None };
    let mut selected = image.clone();
    tint(&mut selected, SELECTED, true);
    result.save(&cache, &selected)?;
    result.selected_key = Some(std::mem::replace(&mut result.media.key, key));
    tint(&mut image, colors, false);
    result.save(&cache, &image)?;
    Some(result)
}
