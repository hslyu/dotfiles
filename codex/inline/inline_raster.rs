//! Rust image preparation and indexed SIXEL slices. No child processes on redraw.
use image::{ImageDecoder, ImageReader, Rgb, RgbImage};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::Write;
use std::path::{Path, PathBuf};

pub type CellSize = [u16; 2];
const MAX_PIXELS: u64 = 16_000_000;
const COLORS: usize = 64;

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Metadata {
    pub key: String,
    pub cols: u16,
    pub rows: u16,
    pub cell: CellSize,
}

pub fn valid_cell(cell: CellSize) -> bool {
    cell.into_iter().all(|n| (4..=96).contains(&n))
}

pub fn cache_directory() -> PathBuf {
    std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|home| home.join(".cache")))
        .unwrap_or_else(std::env::temp_dir)
        .join("codex-inline/render")
}

pub fn local_path(source: &str, cwd: &Path) -> Option<PathBuf> {
    let path = if source.starts_with("file:") {
        url::Url::parse(source).ok()?.to_file_path().ok()?
    } else if url::Url::parse(source).is_ok() {
        return None;
    } else if source == "~" {
        dirs::home_dir()?
    } else if let Some(rest) = source.strip_prefix("~/") {
        dirs::home_dir()?.join(rest)
    } else {
        cwd.join(source)
    };
    let path = path.canonicalize().ok()?;
    let stat = path.metadata().ok()?;
    (stat.is_file() && stat.len() <= 32_000_000).then_some(path)
}

fn read_image(path: &Path) -> Option<RgbImage> {
    let mut reader = ImageReader::open(path).ok()?.with_guessed_format().ok()?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(128 * 1024 * 1024);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().ok()?;
    let (width, height) = decoder.dimensions();
    if width == 0 || height == 0 || u64::from(width) * u64::from(height) > MAX_PIXELS {
        return None;
    }
    let orientation = decoder.orientation().ok()?;
    let mut image = image::DynamicImage::from_decoder(decoder).ok()?;
    image.apply_orientation(orientation);
    let rgba = image.into_rgba8();
    Some(RgbImage::from_fn(rgba.width(), rgba.height(), |x, y| {
        let p = rgba.get_pixel(x, y).0;
        Rgb(std::array::from_fn(|i| {
            ((u32::from(p[i]) * u32::from(p[3]) + 255 * (255 - u32::from(p[3])) + 127) / 255) as u8
        }))
    }))
}

impl Metadata {
    pub fn read(directory: &Path, key: &str) -> Option<Self> {
        if key.len() != 16 || !key.bytes().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        let meta: Self =
            serde_json::from_slice(&std::fs::read(directory.join(key).join("media.json")).ok()?)
                .ok()?;
        (meta.key == key
            && (1..=240).contains(&meta.cols)
            && (1..=30).contains(&meta.rows)
            && valid_cell(meta.cell))
        .then_some(meta)
    }
}

pub fn prepare_image(source: &str, cwd: &Path, cols: u16, cell: CellSize) -> Option<Metadata> {
    prepare_image_in(source, cwd, cols, cell, &cache_directory())
}

// WezTerm's f=100 decoder sniffs the encoded format, including JPEG. Keep
// original JPEG bytes: decoding/resizing/re-encoding them as PNG is slower,
// larger, and unnecessary for a client that scales cached images itself.
pub fn prepare_cached_image(
    source: &str,
    cwd: &Path,
    cols: u16,
    cell: CellSize,
) -> Option<Metadata> {
    prepare_cached_image_in(source, cwd, cols, cell, &cache_directory())
}
fn prepare_cached_image_in(
    source: &str,
    cwd: &Path,
    cols: u16,
    cell: CellSize,
    cache: &Path,
) -> Option<Metadata> {
    if !valid_cell(cell) || !(28..=240).contains(&cols) {
        return None;
    }
    let path = local_path(source, cwd)?;
    let reader = ImageReader::open(&path).ok()?.with_guessed_format().ok()?;
    if reader.format() != Some(image::ImageFormat::Jpeg) {
        return prepare_image_in(source, cwd, cols, cell, cache);
    }
    let mut decoder = reader.into_decoder().ok()?;
    if decoder.orientation().ok()? != image::metadata::Orientation::NoTransforms {
        return prepare_image_in(source, cwd, cols, cell, cache);
    }
    let (width, height) = decoder.dimensions();
    if width == 0 || height == 0 || u64::from(width) * u64::from(height) > MAX_PIXELS {
        return None;
    }
    let stat = path.metadata().ok()?;
    if stat.len() > 20_000_000 {
        return prepare_image_in(source, cwd, cols, cell, cache);
    }
    let key = format!(
        "{:x}",
        Sha256::digest(
            format!(
                "jpeg-direct-v1:{path:?}:{:?}:{}:{cols}:{cell:?}",
                stat.modified().ok()?,
                stat.len()
            )
            .as_bytes()
        )
    )[..16]
        .to_string();
    if let Some(meta) = Metadata::read(cache, &key) {
        return Some(meta);
    }
    let scale = 0.7_f64
        .min(f64::from(cols) * f64::from(cell[0]) / f64::from(width))
        .min(30.0 * f64::from(cell[1]) / f64::from(height));
    let meta = Metadata {
        key,
        cols: ((f64::from(width) * scale).round().max(1.0) as u32).div_ceil(u32::from(cell[0]))
            as u16,
        rows: ((f64::from(height) * scale).round().max(1.0) as u32).div_ceil(u32::from(cell[1]))
            as u16,
        cell,
    };
    let directory = cache.join(&meta.key);
    std::fs::create_dir_all(&directory).ok()?;
    let mut encoded = tempfile::NamedTempFile::new_in(&directory).ok()?;
    std::io::copy(&mut std::fs::File::open(path).ok()?, &mut encoded).ok()?;
    encoded.persist(directory.join("image.jpg")).ok()?;
    let mut json = tempfile::NamedTempFile::new_in(&directory).ok()?;
    serde_json::to_writer(&mut json, &meta).ok()?;
    json.persist(directory.join("media.json")).ok()?;
    Some(meta)
}

fn prepare_image_in(
    source: &str,
    cwd: &Path,
    cols: u16,
    cell: CellSize,
    cache: &Path,
) -> Option<Metadata> {
    if !valid_cell(cell) || !(28..=240).contains(&cols) || source.len() > 8192 {
        return None;
    }
    let path = local_path(source, cwd)?;
    let stat = path.metadata().ok()?;
    let identity = format!(
        "rust-v1:{path:?}:{:?}:{}:{cols}:{cell:?}",
        stat.modified().ok()?,
        stat.len()
    );
    let key = format!("{:x}", Sha256::digest(identity.as_bytes()))[..16].to_string();
    if let Some(meta) = Metadata::read(cache, &key) {
        return Some(meta);
    }
    let image = read_image(&path)?;
    let scale = 0.7_f64
        .min(f64::from(cols) * f64::from(cell[0]) / f64::from(image.width()))
        .min(30.0 * f64::from(cell[1]) / f64::from(image.height()));
    let width = (f64::from(image.width()) * scale).round().max(1.0) as u32;
    let height = (f64::from(image.height()) * scale).round().max(1.0) as u32;
    let image =
        image::imageops::resize(&image, width, height, image::imageops::FilterType::Lanczos3);
    let meta = Metadata {
        key,
        cols: width.div_ceil(u32::from(cell[0])) as u16,
        rows: height.div_ceil(u32::from(cell[1])) as u16,
        cell,
    };
    let mut canvas = RgbImage::from_pixel(
        u32::from(meta.cols) * u32::from(cell[0]),
        u32::from(meta.rows) * u32::from(cell[1]),
        Rgb([255; 3]),
    );
    let y = (canvas.height() - height) / 2;
    image::imageops::replace(&mut canvas, &image, 0, i64::from(y));
    let directory = cache.join(&meta.key);
    std::fs::create_dir_all(&directory).ok()?;
    let mut png = tempfile::NamedTempFile::new_in(&directory).ok()?;
    canvas.write_to(&mut png, image::ImageFormat::Png).ok()?;
    png.persist(directory.join("image.png")).ok()?;
    let mut json = tempfile::NamedTempFile::new_in(&directory).ok()?;
    serde_json::to_writer(&mut json, &meta).ok()?;
    json.persist(directory.join("media.json")).ok()?;
    Some(meta)
}

/// A bounded page/image viewport. Pan coordinates cover 0..=1000 of the overflow.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PdfViewSpec {
    pub cols: u16,
    pub rows: u16,
    pub cell: CellSize,
    pub zoom: u16,
    pub x: u16,
    pub y: u16,
}

/// Cache the page once for terminals that can crop and scale a placed image.
pub fn prepare_pdf_asset(source: &Path) -> Option<(Metadata, [u32; 2])> {
    let (format, width, height) = image_info(source)?;
    let stat = source.metadata().ok()?;
    let key = format!(
        "{:x}",
        Sha256::digest(format!(
            "pdf-asset-v1:{source:?}:{:?}:{}",
            stat.modified().ok()?,
            stat.len()
        ))
    )[..16]
        .to_string();
    let cache = cache_directory();
    let folder = cache.join(&key);
    let path = folder.join("image.jpg");
    if let Some(meta) = Metadata::read(&cache, &key) {
        let (width, height) = image::image_dimensions(&path).ok()?;
        return Some((meta, [width, height]));
    }
    std::fs::create_dir_all(&folder).ok()?;
    let mut jpeg = tempfile::NamedTempFile::new_in(&folder).ok()?;
    let size = if format == "JPG" || format == "JPEG" {
        let reader = ImageReader::open(source).ok()?.with_guessed_format().ok()?;
        let mut decoder = reader.into_decoder().ok()?;
        if width.max(height) <= 2200
            && decoder.orientation().ok()? == image::metadata::Orientation::NoTransforms
        {
            std::io::copy(&mut std::fs::File::open(source).ok()?, &mut jpeg).ok()?;
            Some([width, height])
        } else {
            None
        }
    } else {
        None
    };
    let size = if let Some(size) = size {
        size
    } else {
        let image = read_image(source)?;
        let image = if width.max(height) > 2200 {
            image::DynamicImage::ImageRgb8(image)
                .resize(2200, 2200, image::imageops::FilterType::Triangle)
                .into_rgb8()
        } else {
            image
        };
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 90)
            .encode_image(&image)
            .ok()?;
        [image.width(), image.height()]
    };
    jpeg.persist(path).ok()?;
    let meta = Metadata {
        key,
        cols: 1,
        rows: 1,
        cell: [8, 16],
    };
    let mut json = tempfile::NamedTempFile::new_in(&folder).ok()?;
    serde_json::to_writer(&mut json, &meta).ok()?;
    json.persist(folder.join("media.json")).ok()?;
    Some((meta, size))
}

pub fn image_info(path: &Path) -> Option<(String, u32, u32)> {
    let reader = ImageReader::open(path).ok()?.with_guessed_format().ok()?;
    let format = reader.format()?;
    let decoder = reader.into_decoder().ok()?;
    let (width, height) = decoder.dimensions();
    (width > 0 && height > 0 && u64::from(width) * u64::from(height) <= MAX_PIXELS).then(|| {
        (
            format.extensions_str()[0].to_ascii_uppercase(),
            width,
            height,
        )
    })
}

pub fn prepare_pdf_view(source: &Path, spec: PdfViewSpec) -> Option<Metadata> {
    if !valid_cell(spec.cell)
        || !(1..=240).contains(&spec.cols)
        || !(1..=30).contains(&spec.rows)
        || !(25..=400).contains(&spec.zoom)
        || spec.x > 1000
        || spec.y > 1000
    {
        return None;
    }
    let width = u32::from(spec.cols) * u32::from(spec.cell[0]);
    let height = u32::from(spec.rows) * u32::from(spec.cell[1]);
    if u64::from(width) * u64::from(height) > MAX_PIXELS {
        return None;
    }
    let stat = source.metadata().ok()?;
    let key = format!(
        "{:x}",
        Sha256::digest(
            format!(
                "pdf-viewport-v1:{source:?}:{:?}:{}:{spec:?}",
                stat.modified().ok()?,
                stat.len()
            )
            .as_bytes()
        )
    )[..16]
        .to_string();
    let cache = cache_directory();
    if let Some(meta) = Metadata::read(&cache, &key) {
        return Some(meta);
    }
    let image = read_image(source)?;
    let scale = (f64::from(width) / f64::from(image.width()))
        .min(f64::from(height) / f64::from(image.height()))
        * f64::from(spec.zoom)
        / 100.0;
    // Crop before scaling: even at 400%, allocation stays bounded by the viewport.
    let crop_width = (f64::from(width) / scale)
        .ceil()
        .max(1.0)
        .min(f64::from(image.width())) as u32;
    let crop_height = (f64::from(height) / scale)
        .ceil()
        .max(1.0)
        .min(f64::from(image.height())) as u32;
    let left = (u64::from(image.width() - crop_width) * u64::from(spec.x) / 1000) as u32;
    let top = (u64::from(image.height() - crop_height) * u64::from(spec.y) / 1000) as u32;
    let crop = image::imageops::crop_imm(&image, left, top, crop_width, crop_height).to_image();
    let scaled_width = (f64::from(image.width()) * scale)
        .round()
        .max(1.0)
        .min(f64::from(width)) as u32;
    let scaled_height = (f64::from(image.height()) * scale)
        .round()
        .max(1.0)
        .min(f64::from(height)) as u32;
    let scaled = image::imageops::resize(
        &crop,
        scaled_width,
        scaled_height,
        image::imageops::FilterType::Triangle,
    );
    let mut canvas = RgbImage::from_pixel(width, height, Rgb([255; 3]));
    image::imageops::replace(
        &mut canvas,
        &scaled,
        i64::from((width - scaled_width) / 2),
        i64::from((height - scaled_height) / 2),
    );
    let directory = cache.join(&key);
    std::fs::create_dir_all(&directory).ok()?;
    let mut jpeg = tempfile::NamedTempFile::new_in(&directory).ok()?;
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 90)
        .encode_image(&canvas)
        .ok()?;
    jpeg.persist(directory.join("image.jpg")).ok()?;
    let meta = Metadata {
        key,
        cols: spec.cols,
        rows: spec.rows,
        cell: spec.cell,
    };
    let mut json = tempfile::NamedTempFile::new_in(&directory).ok()?;
    serde_json::to_writer(&mut json, &meta).ok()?;
    json.persist(directory.join("media.json")).ok()?;
    Some(meta)
}

pub struct Raster {
    width: usize,
    height: usize,
    pub cell: CellSize,
    palette: Vec<[u8; 3]>,
    indices: Vec<u8>,
}

#[derive(Clone)]
struct Bin {
    rgb: [u8; 3],
    count: u32,
    index: usize,
}

fn bucket(rgb: &[u8]) -> usize {
    (usize::from(rgb[0] >> 3) << 10) | (usize::from(rgb[1] >> 3) << 5) | usize::from(rgb[2] >> 3)
}

// Weighted median cut preserves chart/text colors without per-frame quantization.
fn indexed(image: &RgbImage) -> (Vec<[u8; 3]>, Vec<u8>) {
    let mut histogram = vec![[0_u32; 4]; 32768];
    for rgb in image.as_raw().chunks_exact(3) {
        let entry = &mut histogram[bucket(rgb)];
        entry[0] += u32::from(rgb[0]);
        entry[1] += u32::from(rgb[1]);
        entry[2] += u32::from(rgb[2]);
        entry[3] += 1;
    }
    let bins: Vec<Bin> = histogram
        .iter()
        .enumerate()
        .filter(|(_, b)| b[3] != 0)
        .map(|(index, b)| Bin {
            rgb: std::array::from_fn(|i| (b[i] / b[3]) as u8),
            count: b[3],
            index,
        })
        .collect();
    let mut boxes = vec![bins];
    while boxes.len() < COLORS {
        let candidate = boxes
            .iter()
            .enumerate()
            .filter(|(_, b)| b.len() > 1)
            .map(|(i, b)| {
                let ranges: [u8; 3] = std::array::from_fn(|c| {
                    b.iter().map(|p| p.rgb[c]).max().unwrap_or(0)
                        - b.iter().map(|p| p.rgb[c]).min().unwrap_or(0)
                });
                let channel = (0..3).max_by_key(|&c| ranges[c]).unwrap_or(0);
                let count: u64 = b.iter().map(|p| u64::from(p.count)).sum();
                (i, channel, u64::from(ranges[channel]) * count)
            })
            .max_by_key(|&(_, _, score)| score);
        let Some((i, channel, _)) = candidate else {
            break;
        };
        let mut b = boxes.swap_remove(i);
        b.sort_unstable_by_key(|p| p.rgb[channel]);
        let half = b.iter().map(|p| u64::from(p.count)).sum::<u64>() / 2;
        let mut weight = 0;
        let split = b
            .iter()
            .position(|p| {
                weight += u64::from(p.count);
                weight >= half
            })
            .map(|i| i + 1)
            .unwrap_or(1)
            .clamp(1, b.len() - 1);
        let right = b.split_off(split);
        boxes.push(b);
        boxes.push(right);
    }
    let palette: Vec<[u8; 3]> = boxes
        .iter()
        .map(|b| {
            let count: u64 = b.iter().map(|p| u64::from(p.count)).sum();
            std::array::from_fn(|c| {
                (b.iter()
                    .map(|p| u64::from(p.rgb[c]) * u64::from(p.count))
                    .sum::<u64>()
                    / count.max(1)) as u8
            })
        })
        .collect();
    let mut lookup = vec![0_u8; 32768];
    for b in boxes.iter().flatten() {
        lookup[b.index] = palette
            .iter()
            .enumerate()
            .min_by_key(|(_, p)| {
                (0..3)
                    .map(|c| (i32::from(b.rgb[c]) - i32::from(p[c])).pow(2))
                    .sum::<i32>()
            })
            .map(|(i, _)| i as u8)
            .unwrap_or(0);
    }
    (
        palette,
        image
            .as_raw()
            .chunks_exact(3)
            .map(|rgb| lookup[bucket(rgb)])
            .collect(),
    )
}

impl Raster {
    pub fn load(directory: &Path, key: &str, cell: CellSize) -> Option<Self> {
        let meta = Metadata::read(directory, key)?;
        let jpeg = directory.join(key).join("image.jpg");
        let direct = jpeg.is_file();
        let image = read_image(&if direct {
            jpeg
        } else {
            directory.join(key).join("image.png")
        })?;
        if (!direct
            && (image.width() != u32::from(meta.cols) * u32::from(meta.cell[0])
                || image.height() != u32::from(meta.rows) * u32::from(meta.cell[1])))
            || !valid_cell(cell)
        {
            return None;
        }
        let width = u32::from(meta.cols) * u32::from(cell[0]);
        let height = u32::from(meta.rows) * u32::from(cell[1]);
        if u64::from(width) * u64::from(height) > MAX_PIXELS {
            return None;
        }
        let image = if meta.cell == cell && !direct {
            image
        } else {
            image::imageops::resize(&image, width, height, image::imageops::FilterType::Triangle)
        };
        Some(Self::new(&image, cell))
    }

    fn new(image: &RgbImage, cell: CellSize) -> Self {
        let (palette, indices) = indexed(image);
        Self {
            width: image.width() as usize,
            height: image.height() as usize,
            cell,
            palette,
            indices,
        }
    }

    pub fn bytes(&self) -> usize {
        self.indices.len() + self.palette.len() * 3
    }

    pub fn slice(&self, left: u16, top: u16, cols: u16, rows: u16, tmux: bool) -> Option<Vec<u8>> {
        if left >= 240 || top >= 30 || rows == 0 || rows > 30 || cols == 0 || cols > 240 {
            return None;
        }
        let start = usize::from(top) * usize::from(self.cell[1]);
        let end = (start + usize::from(rows) * usize::from(self.cell[1])).min(self.height);
        let mut height = end.checked_sub(start)?;
        // Native tmux rounds even a partial SIXEL band to six decoded pixels.
        if tmux {
            height -= height % 6;
        }
        if height == 0 {
            return None;
        }
        let left = usize::from(left) * usize::from(self.cell[0]);
        let width = (usize::from(cols) * usize::from(self.cell[0])).min(self.width.checked_sub(left)?);
        if width == 0 {
            return None;
        }
        let mut output = Vec::with_capacity(width * height / 4);
        write!(output, "\x1bP0;1;0q\"1;1;{width};{height}").ok()?;
        for (i, rgb) in self.palette.iter().enumerate() {
            write!(
                output,
                "#{i};2;{};{};{}",
                (u32::from(rgb[0]) * 100 + 127) / 255,
                (u32::from(rgb[1]) * 100 + 127) / 255,
                (u32::from(rgb[2]) * 100 + 127) / 255
            )
            .ok()?;
        }
        let mut planes = vec![0_u8; self.palette.len() * width];
        for y in (0..height).step_by(6) {
            if y != 0 {
                output.push(b'-');
            }
            let mut active = [false; COLORS];
            for dy in 0..6.min(height - y) {
                let offset = (start + y + dy) * self.width + left;
                for (x, &color) in self.indices[offset..offset + width].iter().enumerate() {
                    let color = usize::from(color);
                    active[color] = true;
                    planes[color * width + x] |= 1 << dy;
                }
            }
            let mut first = true;
            for (color, used) in active.into_iter().enumerate() {
                if !used {
                    continue;
                }
                if !first {
                    output.push(b'$');
                }
                first = false;
                write!(output, "#{color}").ok()?;
                let plane = &mut planes[color * width..(color + 1) * width];
                let end = plane.iter().rposition(|&v| v != 0).map_or(0, |i| i + 1);
                let mut x = 0;
                while x < end {
                    let value = plane[x];
                    let mut count = 1;
                    while x + count < end && plane[x + count] == value {
                        count += 1;
                    }
                    if count > 3 {
                        write!(output, "!{count}").ok()?;
                        output.push(63 + value);
                    } else {
                        output.extend(std::iter::repeat_n(63 + value, count));
                    }
                    x += count;
                }
                plane.fill(0);
            }
        }
        output.extend_from_slice(b"\x1b\\");
        Some(output)
    }
}
