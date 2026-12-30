//! Rust image preparation and indexed SIXEL slices. No child processes on redraw.
use image::codecs::jpeg::JpegEncoder;
use image::imageops::{self, FilterType};
use image::{ImageDecoder, ImageReader, Rgb, RgbImage};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::Write;
use std::path::{Path, PathBuf};

pub mod math;

/// Isolate TeX and Poppler from the PTY and always reap a timed-out child.
pub fn run_tool(
    mut cmd: std::process::Command,
    seconds: u64,
) -> std::io::Result<std::process::ExitStatus> {
    use std::process::Stdio;
    use std::time::{Duration, Instant};
    let mut child = cmd.stdin(Stdio::null()).stderr(Stdio::null()).spawn()?;
    let deadline = Instant::now() + Duration::from_secs(seconds);
    while Instant::now() < deadline {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let _ = child.kill();
    child.wait()?;
    Err(std::io::ErrorKind::TimedOut.into())
}

pub type CellSize = [u16; 2];
const MAX_PIXELS: u64 = 16_000_000;
const COLORS: usize = 64;

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Metadata {
    pub key: String,
    pub cols: u16,
    pub rows: u16,
    pub cell: CellSize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selected_key: Option<String>,
}

pub fn valid_cell(cell: CellSize) -> bool {
    cell.into_iter().all(|n| (4..=96).contains(&n))
}

pub fn cache_key(token: String) -> String {
    format!("{:x}", Sha256::digest(token))[..16].to_owned()
}

fn valid_size(width: u32, height: u32) -> bool {
    (1..=MAX_PIXELS).contains(&(u64::from(width) * u64::from(height)))
}

pub fn cache_directory() -> PathBuf {
    std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|home| home.join(".cache")))
        .unwrap_or_else(std::env::temp_dir)
        .join("codex-inline/render")
}

#[derive(Clone, PartialEq, Eq, Hash)]
pub struct LocalImage {
    path: PathBuf,
    modified: std::time::SystemTime,
    len: u64,
}

impl LocalImage {
    pub fn resolve(source: &str, cwd: &Path) -> Option<Self> {
        if source.len() > 8192 {
            return None;
        }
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
        if !stat.is_file() || stat.len() > 32_000_000 {
            return None;
        }
        Some(Self { path, modified: stat.modified().ok()?, len: stat.len() })
    }
}

fn read_image(path: &Path) -> Option<RgbImage> {
    let mut reader = ImageReader::open(path).ok()?.with_guessed_format().ok()?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(128 * 1024 * 1024);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().ok()?;
    let (width, height) = decoder.dimensions();
    if !valid_size(width, height) {
        return None;
    }
    let orientation = decoder.orientation().ok()?;
    let mut image = image::DynamicImage::from_decoder(decoder).ok()?;
    image.apply_orientation(orientation);
    if let image::DynamicImage::ImageRgb8(rgb) = image {
        return Some(rgb);
    }
    let rgba = image.into_rgba8();
    Some(RgbImage::from_fn(rgba.width(), rgba.height(), |x, y| {
        let p = rgba.get_pixel(x, y).0;
        Rgb(std::array::from_fn(|i| {
            ((u32::from(p[i]) * u32::from(p[3]) + 255 * (255 - u32::from(p[3])) + 127) / 255) as u8
        }))
    }))
}

// Transcript images align left. The PDF viewport centers both axes.
fn pad(image: RgbImage, width: u32, height: u32, center: bool) -> RgbImage {
    if image.dimensions() == (width, height) {
        return image;
    }
    let x = if center { (width - image.width()) / 2 } else { 0 };
    let y = (height - image.height()) / 2;
    let mut canvas = RgbImage::from_pixel(width, height, Rgb([255; 3]));
    imageops::replace(&mut canvas, &image, x.into(), y.into());
    canvas
}

impl Metadata {
    fn new(key: String, cols: u16, rows: u16, cell: CellSize) -> Self {
        Self { key, cols, rows, cell, selected_key: None }
    }

    // Publish the metadata only once the corresponding pixels are in place.
    fn save(
        &self,
        cache: &Path,
        name: &str,
        encode: impl FnOnce(&mut std::fs::File) -> Option<()>,
    ) -> Option<()> {
        let dir = cache.join(&self.key);
        std::fs::create_dir_all(&dir).ok()?;
        let mut file = tempfile::NamedTempFile::new_in(&dir).ok()?;
        encode(file.as_file_mut())?;
        file.persist(dir.join(name)).ok()?;
        let mut json = tempfile::NamedTempFile::new_in(&dir).ok()?;
        json.write_all(&serde_json::to_vec(self).ok()?).ok()?;
        json.persist(dir.join("media.json")).ok()?;
        Some(())
    }

    fn save_png(&self, cache: &Path, image: &RgbImage) -> Option<()> {
        self.save(cache, "image.png", |file| image.write_to(file, image::ImageFormat::Png).ok())
    }

    fn save_jpeg(&self, cache: &Path, image: &RgbImage) -> Option<()> {
        self.save(cache, "image.jpg", |file| {
            JpegEncoder::new_with_quality(file, 90).encode_image(image).ok()
        })
    }

    fn copy_jpeg(&self, cache: &Path, source: &Path) -> Option<()> {
        self.save(cache, "image.jpg", |file| {
            std::io::copy(&mut std::fs::File::open(source).ok()?, file).ok()?;
            Some(())
        })
    }

    pub fn read(directory: &Path, key: &str) -> Option<Self> {
        if key.len() != 16 || !key.bytes().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        let meta: Self =
            serde_json::from_slice(&std::fs::read(directory.join(key).join("media.json")).ok()?)
                .ok()?;
        meta.valid_for(key).then_some(meta)
    }

    pub fn image_path(&self, directory: &Path) -> (PathBuf, bool) {
        let folder = directory.join(&self.key);
        let jpeg = folder.join("image.jpg");
        if jpeg.is_file() {
            (jpeg, true)
        } else {
            (folder.join("image.png"), false)
        }
    }

    fn valid_for(&self, key: &str) -> bool {
        self.key == key
            && (1..=240).contains(&self.cols)
            && (1..=30).contains(&self.rows)
            && valid_cell(self.cell)
    }
}

// WezTerm and the PDF painter can reuse JPEGs without EXIF rotation.
fn direct_jpeg(path: &Path) -> Option<(u32, u32)> {
    let reader = ImageReader::open(path).ok()?.with_guessed_format().ok()?;
    if reader.format() != Some(image::ImageFormat::Jpeg) {
        return None;
    }
    let mut decoder = reader.into_decoder().ok()?;
    (decoder.orientation().ok()? == image::metadata::Orientation::NoTransforms)
        .then(|| decoder.dimensions())
}

impl LocalImage {
    pub fn prepare(&self, cols: u16, cell: CellSize, direct: bool) -> Option<Metadata> {
        if !valid_cell(cell) || !(28..=240).contains(&cols) {
            return None;
        }
        let cache = cache_directory();
        let jpeg = if direct && self.len <= 20_000_000 {
            direct_jpeg(&self.path)
        } else {
            None
        };
        let (version, file) = if jpeg.is_some() {
            ("jpeg-direct-v1", "image.jpg")
        } else {
            ("rust-v1", "image.png")
        };
        let key = cache_key(format!(
            "{version}:{:?}:{:?}:{}:{cols}:{cell:?}",
            self.path, self.modified, self.len
        ));
        if let Some(meta) = Metadata::read(&cache, &key)
            && cache.join(&key).join(file).is_file()
        {
            return Some(meta);
        }

        let (image, (w, h)) = if let Some(dimensions) = jpeg {
            (None, dimensions)
        } else {
            let image = read_image(&self.path)?;
            let dimensions = image.dimensions();
            (Some(image), dimensions)
        };
        if !valid_size(w, h) {
            return None;
        }
        let scale = 0.7_f64
            .min(f64::from(cols) * f64::from(cell[0]) / f64::from(w))
            .min(30.0 * f64::from(cell[1]) / f64::from(h));
        let width = (f64::from(w) * scale).round().max(1.0) as u32;
        let height = (f64::from(h) * scale).round().max(1.0) as u32;
        let [cw, ch] = cell.map(u32::from);
        let meta = Metadata::new(key, width.div_ceil(cw) as u16, height.div_ceil(ch) as u16, cell);
        if let Some(image) = image {
            let image = imageops::resize(&image, width, height, FilterType::Lanczos3);
            let canvas = pad(image, u32::from(meta.cols) * cw, u32::from(meta.rows) * ch, false);
            meta.save_png(&cache, &canvas)?;
        } else {
            meta.copy_jpeg(&cache, &self.path)?;
        }
        Some(meta)
    }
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
    let stat = source.metadata().ok()?;
    let key =
        cache_key(format!("pdf-asset-v1:{source:?}:{:?}:{}", stat.modified().ok()?, stat.len()));
    let cache = cache_directory();
    if let Some(meta) = Metadata::read(&cache, &key) {
        let (width, height) = image::image_dimensions(cache.join(&key).join("image.jpg")).ok()?;
        return Some((meta, [width, height]));
    }
    let meta = Metadata::new(key, 1, 1, [8, 16]);
    let direct = direct_jpeg(source).filter(|&(w, h)| w.max(h) <= 2200 && valid_size(w, h));
    let size = if let Some((width, height)) = direct {
        meta.copy_jpeg(&cache, source)?;
        [width, height]
    } else {
        let image = read_image(source)?;
        let image = if image.width().max(image.height()) > 2200 {
            image::DynamicImage::ImageRgb8(image)
                .resize(2200, 2200, FilterType::Triangle)
                .into_rgb8()
        } else {
            image
        };
        meta.save_jpeg(&cache, &image)?;
        [image.width(), image.height()]
    };
    Some((meta, size))
}

pub fn image_info(path: &Path) -> Option<(String, u32, u32)> {
    let reader = ImageReader::open(path).ok()?.with_guessed_format().ok()?;
    let format = reader.format()?;
    let decoder = reader.into_decoder().ok()?;
    let (width, height) = decoder.dimensions();
    valid_size(width, height)
        .then(|| (format.extensions_str()[0].to_ascii_uppercase(), width, height))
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
    if !valid_size(width, height) {
        return None;
    }
    let stat = source.metadata().ok()?;
    let key = cache_key(format!(
        "pdf-viewport-v1:{source:?}:{:?}:{}:{spec:?}",
        stat.modified().ok()?,
        stat.len()
    ));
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
    let axis = |source: u32, target: u32, pan: u16| {
        let crop = (f64::from(target) / scale).ceil().clamp(1., f64::from(source)) as u32;
        let start = (u64::from(source - crop) * u64::from(pan) / 1000) as u32;
        let scaled = (f64::from(source) * scale).round().clamp(1., f64::from(target)) as u32;
        (start, crop, scaled)
    };
    let (left, crop_width, scaled_width) = axis(image.width(), width, spec.x);
    let (top, crop_height, scaled_height) = axis(image.height(), height, spec.y);
    let crop = imageops::crop_imm(&image, left, top, crop_width, crop_height).to_image();
    let scaled = imageops::resize(&crop, scaled_width, scaled_height, FilterType::Triangle);
    let canvas = pad(scaled, width, height, true);
    let meta = Metadata::new(key, spec.cols, spec.rows, spec.cell);
    meta.save_jpeg(&cache, &canvas)?;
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

fn bucket(rgb: &[u8; 3]) -> usize {
    (usize::from(rgb[0] >> 3) << 10) | (usize::from(rgb[1] >> 3) << 5) | usize::from(rgb[2] >> 3)
}

// Weighted median cut preserves chart/text colors without per-frame quantization.
fn indexed(image: &RgbImage) -> (Vec<[u8; 3]>, Vec<u8>) {
    let mut histogram = vec![[0_u32; 4]; 32768];
    let (pixels, _) = image.as_raw().as_chunks::<3>();
    for rgb in pixels {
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
    // Only the two new boxes change their priority after each split.
    let scored = |bins: Vec<Bin>| {
        let mut lo = [255; 3];
        let mut hi = [0; 3];
        let mut count = 0_u64;
        for bin in &bins {
            count += u64::from(bin.count);
            for c in 0..3 {
                lo[c] = lo[c].min(bin.rgb[c]);
                hi[c] = hi[c].max(bin.rgb[c]);
            }
        }
        let channel = (0..3).max_by_key(|&c| hi[c] - lo[c]).unwrap_or(0);
        let score = u64::from(hi[channel] - lo[channel]) * count;
        (bins, channel, score, count)
    };
    let mut boxes = vec![scored(bins)];
    while boxes.len() < COLORS {
        let Some((i, _)) = boxes
            .iter()
            .enumerate()
            .filter(|(_, (bins, ..))| bins.len() > 1)
            .max_by_key(|(_, (_, _, score, _))| *score)
        else {
            break;
        };
        let (mut b, channel, _, count) = boxes.swap_remove(i);
        b.sort_unstable_by_key(|p| p.rgb[channel]);
        let half = count / 2;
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
        boxes.push(scored(b));
        boxes.push(scored(right));
    }
    let palette: Vec<[u8; 3]> = boxes
        .iter()
        .map(|(b, _, _, count)| {
            std::array::from_fn(|c| {
                (b.iter().map(|p| u64::from(p.rgb[c]) * u64::from(p.count)).sum::<u64>()
                    / (*count).max(1)) as u8
            })
        })
        .collect();
    let mut lookup = vec![0_u8; 32768];
    for b in boxes.iter().flat_map(|(bins, ..)| bins) {
        lookup[b.index] = palette
            .iter()
            .enumerate()
            .min_by_key(|(_, p)| {
                (0..3).map(|c| (i32::from(b.rgb[c]) - i32::from(p[c])).pow(2)).sum::<i32>()
            })
            .map(|(i, _)| i as u8)
            .unwrap_or(0);
    }
    (palette, pixels.iter().map(|rgb| lookup[bucket(rgb)]).collect())
}

impl Raster {
    pub fn load(directory: &Path, key: &str, cell: CellSize) -> Option<Self> {
        let meta = Metadata::read(directory, key)?;
        let (path, direct) = meta.image_path(directory);
        let image = read_image(&path)?;
        if (!direct
            && (image.width() != u32::from(meta.cols) * u32::from(meta.cell[0])
                || image.height() != u32::from(meta.rows) * u32::from(meta.cell[1])))
            || !valid_cell(cell)
        {
            return None;
        }
        let width = u32::from(meta.cols) * u32::from(cell[0]);
        let height = u32::from(meta.rows) * u32::from(cell[1]);
        if !valid_size(width, height) {
            return None;
        }
        let image = if image.dimensions() == (width, height) {
            image
        } else {
            imageops::resize(&image, width, height, FilterType::Triangle)
        };
        Some(Self::new(&image, cell))
    }

    pub fn new(image: &RgbImage, cell: CellSize) -> Self {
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
        let width =
            (usize::from(cols) * usize::from(self.cell[0])).min(self.width.checked_sub(left)?);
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
                for run in plane[..end].chunk_by(|a, b| a == b) {
                    let value = 63 + run[0];
                    let count = run.len();
                    if count > 3 {
                        output.push(b'!');
                        output.extend_from_slice(itoa::Buffer::new().format(count).as_bytes());
                        output.push(value);
                    } else {
                        output.resize(output.len() + count, value);
                    }
                }
                plane.fill(0);
            }
        }
        output.extend_from_slice(b"\x1b\\");
        Some(output)
    }
}
