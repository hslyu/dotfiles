//! Client-side image storage. Only placement commands cross SSH on warm frames.
use super::{Media, Placement};
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::io::Write;
use std::path::Path;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

const QUERY_ID: u32 = 0xCD180001;
const BUDGET: usize = 64 * 1024 * 1024;
static CONFIRMED_CLIENT: AtomicU64 = AtomicU64::new(0);
static SHOWING: AtomicBool = AtomicBool::new(false);
static FOCUSED: AtomicBool = AtomicBool::new(true);
static WAKE: OnceLock<Box<dyn Fn() + Send + Sync>> = OnceLock::new();

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct Context {
    pub client: u64,
    pub x: u16,
    pub y: u16,
    pub width: u16,
    pub height: u16,
    pub visible: bool,
}

impl Context {
    // Fail closed for ambiguous client coordinates (multiple clients, zoomed
    // viewports, linked windows, or disabled passthrough). Native SIXEL remains
    // available in those cases. pane_top already includes a top pane border.
    pub(super) fn parse(fields: &[&str]) -> Option<Self> {
        let [
            term,
            attached,
            linked,
            active,
            in_mode,
            left,
            top,
            pw,
            ph,
            ww,
            wh,
            cw,
            ch,
            status,
            status_position,
            tty,
            pid,
            pane_active,
            client_flags,
            passthrough,
        ] = fields
        else {
            return None;
        };
        if *term != "wezterm"
            || *attached != "1"
            || *linked != "0"
            || !matches!(*passthrough, "on" | "all")
        {
            return None;
        }
        let number = |text: &str| text.parse::<u16>().ok();
        let (ww, wh, cw, ch) = (number(ww)?, number(wh)?, number(cw)?, number(ch)?);
        let status_rows = match *status {
            "off" | "0" => 0,
            "on" => 1,
            s => number(s)?,
        };
        if ww != cw || wh.checked_add(status_rows)? != ch {
            return None;
        }
        let x = number(left)?;
        let y = number(top)?.checked_add(if *status_position == "top" {
            status_rows
        } else {
            0
        })?;
        let width = number(pw)?;
        let height = number(ph)?;
        if x.checked_add(width)? > cw
            || y.checked_add(height)? > ch
            || tty.is_empty()
            || pid.is_empty()
        {
            return None;
        }
        let mut hash = std::collections::hash_map::DefaultHasher::new();
        (tty, pid).hash(&mut hash);
        Some(Self {
            client: hash.finish().max(1),
            x,
            y,
            width,
            height,
            visible: *active == "1"
                && *in_mode == "0"
                && *pane_active == "1"
                && client_flags.split(',').any(|flag| flag == "focused"),
        })
    }

    pub(super) fn confirmed(self) -> bool {
        CONFIRMED_CLIENT.load(Ordering::Relaxed) == self.client
    }
}

pub(super) fn probe_query(context: Option<Context>) -> Vec<u8> {
    let Some(_) = context else { return Vec::new() };
    if std::env::var("CODEX_INLINE_MEDIA").ok().as_deref() != Some("1")
        || std::env::var("CODEX_INLINE_PROTOCOL").ok().as_deref() == Some("sixel")
    {
        return Vec::new();
    }
    let mut query = Vec::new();
    passthrough(
        &mut query,
        format!("\x1b_Ga=q,t=d,f=24,s=1,v=1,i={QUERY_ID};AAAA\x1b\\").as_bytes(),
    );
    // This ID is reserved solely for the query and never stores an image.
    query
}

fn response() -> Vec<u8> {
    format!("\x1b_Gi={QUERY_ID};OK\x1b\\").into_bytes()
}

pub(super) fn observe_probe(buffer: &[u8], context: Option<Context>) -> bool {
    if probe_responses(buffer)
        .iter()
        .any(|(_, _, success)| *success)
    {
        if let Some(context) = context {
            CONFIRMED_CLIENT.store(context.client, Ordering::Relaxed);
        }
        true
    } else {
        false
    }
}

pub(crate) fn filter_probe(buffer: &[u8]) -> Vec<u8> {
    // Remove only our complete APC reply. Preserve keys, paste and incomplete
    // escape sequences for the existing startup input replay parser.
    let mut result = Vec::with_capacity(buffer.len());
    let mut previous = 0;
    for (start, end, _) in probe_responses(buffer) {
        result.extend_from_slice(&buffer[previous..start]);
        previous = end;
    }
    result.extend_from_slice(&buffer[previous..]);
    result
}

fn probe_responses(buffer: &[u8]) -> Vec<(usize, usize, bool)> {
    let prefix = format!("\x1b_Gi={QUERY_ID};").into_bytes();
    let mut result = Vec::new();
    let mut paste = false;
    let mut i = 0;
    while i < buffer.len() {
        if buffer[i..].starts_with(b"\x1b[200~") {
            paste = true;
            i += 6;
        } else if buffer[i..].starts_with(b"\x1b[201~") {
            paste = false;
            i += 6;
        } else if !paste
            && buffer[i..].starts_with(&prefix)
            && let Some(end) = buffer[i + prefix.len()..buffer.len().min(i + 256)]
                .windows(2)
                .position(|p| p == b"\x1b\\")
        {
            let end = i + prefix.len() + end + 2;
            result.push((i, end, buffer[i..end] == response()));
            i = end;
        } else {
            i += 1;
        }
    }
    result
}

pub(super) fn invalidate_changed_client(context: Option<Context>) {
    let confirmed = CONFIRMED_CLIENT.load(Ordering::Relaxed);
    if confirmed != 0 && context.is_none_or(|c| c.client != confirmed) {
        // A reply from the previous physical terminal cannot establish the
        // capability or cache contents of a newly attached client.
        CONFIRMED_CLIENT.store(0, Ordering::Relaxed);
    }
}

pub(crate) fn set_wake(callback: impl Fn() + Send + Sync + 'static) {
    let _ = WAKE.set(Box::new(callback));
}
pub(crate) fn set_focused(focused: bool) {
    FOCUSED.store(focused, Ordering::Relaxed);
    // Returning focus is drawn once the observer has fresh pane coordinates.
    // An immediate wake would commit a blank image frame from stale visibility.
    if !focused && let Some(wake) = WAKE.get() {
        wake();
    }
}
pub(super) fn focused() -> bool {
    FOCUSED.load(Ordering::Relaxed)
}
pub(super) fn tick() {
    if SHOWING.load(Ordering::Relaxed)
        && let Some(wake) = WAKE.get()
    {
        wake();
    }
}

fn passthrough(output: &mut Vec<u8>, command: &[u8]) {
    output.extend_from_slice(b"\x1bPtmux;");
    for &byte in command {
        output.push(byte);
        if byte == 0x1b {
            output.push(byte);
        }
    }
    output.extend_from_slice(b"\x1b\\");
}

pub(super) fn sync(writer: &mut impl Write, begin: bool) -> std::io::Result<()> {
    let mut output = Vec::new();
    passthrough(
        &mut output,
        if begin {
            b"\x1b[?2026h"
        } else {
            b"\x1b[?2026l"
        },
    );
    writer.write_all(&output)
}

fn base64(bytes: &[u8]) -> String {
    const TABLE: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut result = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for b in bytes.chunks(3) {
        let n = (u32::from(b[0]) << 16)
            | (u32::from(*b.get(1).unwrap_or(&0)) << 8)
            | u32::from(*b.get(2).unwrap_or(&0));
        for (i, shift) in [18, 12, 6, 0].into_iter().enumerate() {
            result.push(if i > b.len() {
                '='
            } else {
                TABLE[((n >> shift) & 63) as usize] as char
            });
        }
    }
    result
}

fn delete(output: &mut Vec<u8>, id: u32, placement: Option<u32>, data: bool) {
    let placement = placement.map(|p| format!(",p={p}")).unwrap_or_default();
    passthrough(
        output,
        format!(
            "\x1b_Ga=d,d={},i={id}{placement},q=2\x1b\\",
            if data { 'I' } else { 'i' }
        )
        .as_bytes(),
    );
}

struct Asset {
    id: u32,
    meta: Media,
    bytes: usize,
    age: u64,
    size: [u32; 2],
    direct: bool,
}
pub(super) struct Cache {
    client: u64,
    assets: HashMap<String, Asset>,
    placements: HashSet<(u32, u32)>,
    next_id: u32,
    age: u64,
    bytes: usize,
}
impl Default for Cache {
    fn default() -> Self {
        // Distinct from Codex's transcript/pet IDs and from other live Codex
        // processes sharing the same physical terminal.
        Self {
            client: 0,
            assets: HashMap::new(),
            placements: HashSet::new(),
            next_id: 0xD0000000 | ((std::process::id() & 0xffff) << 12),
            age: 0,
            bytes: 0,
        }
    }
}
impl Cache {
    pub(super) fn retire(&self, context: Context) -> Vec<u8> {
        let mut output = Vec::new();
        if context.client == self.client {
            // Remove images before tmux applies text insert/delete/scroll
            // operations. WezTerm's recorded placement rows do not follow all
            // of those cell moves, leaving orphaned image strips otherwise.
            let ids: HashSet<_> = self.placements.iter().map(|(id, _)| *id).collect();
            for id in ids {
                delete(&mut output, id, None, false);
            }
        }
        output
    }
    fn upload(&mut self, directory: &Path, key: &str, output: &mut Vec<u8>) -> Option<()> {
        if self.assets.contains_key(key) {
            return Some(());
        }
        let meta = Media::read(directory, key)?;
        let jpeg = directory.join(key).join("image.jpg");
        let direct = jpeg.is_file();
        let path = if direct {
            jpeg
        } else {
            directory.join(key).join("image.png")
        };
        if path.metadata().ok()?.len() > 32_000_000 {
            return None;
        }
        let (width, height) = image::image_dimensions(&path).ok()?;
        let png = std::fs::read(path).ok()?;
        let bytes = width as usize * height as usize * 4;
        if bytes > BUDGET {
            return None;
        }
        while self.bytes + bytes > BUDGET || self.assets.len() >= 64 {
            let oldest = self
                .assets
                .iter()
                .filter(|(_, a)| a.age != self.age)
                .min_by_key(|(_, a)| a.age)
                .map(|(k, _)| k.clone())?;
            let asset = self.assets.remove(&oldest)?;
            self.bytes -= asset.bytes;
            delete(output, asset.id, None, true);
        }
        while self.assets.values().any(|asset| asset.id == self.next_id) {
            self.next_id = (self.next_id & 0xfffff000) | ((self.next_id + 1) & 0xfff);
        }
        let id = self.next_id;
        self.next_id = (self.next_id & 0xfffff000) | ((self.next_id + 1) & 0xfff);
        let encoded = base64(&png);
        let chunks = encoded.as_bytes().chunks(4096);
        let count = chunks.len();
        let mut transaction = Vec::new();
        for (index, chunk) in chunks.enumerate() {
            let mut command = if index == 0 {
                format!(
                    "\x1b_Ga=t,t=d,f=100,i={id},q=2,m={};",
                    u8::from(index + 1 < count)
                )
                .into_bytes()
            } else {
                format!("\x1b_Gq=2,m={};", u8::from(index + 1 < count)).into_bytes()
            };
            command.extend_from_slice(chunk);
            command.extend_from_slice(b"\x1b\\");
            transaction.extend_from_slice(&command);
        }
        // One tmux DCS keeps uploads from different panes from interleaving
        // their Kitty continuation chunks on the same physical terminal.
        passthrough(output, &transaction);
        self.bytes += bytes;
        self.assets.insert(
            key.into(),
            Asset {
                id,
                meta,
                bytes,
                age: self.age,
                size: [width, height],
                direct,
            },
        );
        Some(())
    }

    pub(super) fn frame(
        &mut self,
        directory: &Path,
        media: &[Placement],
        context: Context,
    ) -> (Vec<Placement>, Vec<u8>) {
        if self.client != context.client {
            self.assets.clear();
            self.placements.clear();
            self.bytes = 0;
            self.client = context.client;
        }
        SHOWING.store(!media.is_empty(), Ordering::Relaxed);
        let mut output = Vec::new();
        if !context.visible {
            for &(id, p) in &self.placements {
                delete(&mut output, id, Some(p), false);
            }
            self.placements.clear();
            return (media.to_vec(), output);
        }
        self.age += 1;
        let mut painted = Vec::new();
        let mut next = HashSet::new();
        let mut display = Vec::new();
        for (index, p) in media.iter().enumerate() {
            if p.x.checked_add(p.cols).is_none_or(|x| x > context.width)
                || p.y.checked_add(p.rows).is_none_or(|y| y > context.height)
            {
                continue;
            }
            if self.upload(directory, &p.key, &mut output).is_none() {
                continue;
            }
            let asset = self.assets.get_mut(&p.key).unwrap();
            let meta = &asset.meta;
            if p.top + p.rows > meta.rows || p.cols > meta.cols {
                continue;
            }
            asset.age = self.age;
            let id = asset.id;
            let slot = index as u32 + 1;
            next.insert((id, slot));
            // Cursor positioning and graphics must be inside the SAME tmux
            // wrapper. A pane-local CUP outside it is not a client coordinate.
            let pixel_rect = if asset.direct {
                let top = u32::from(p.top) * asset.size[1] / u32::from(meta.rows);
                [
                    0,
                    top,
                    u32::from(p.cols) * asset.size[0] / u32::from(meta.cols),
                    u32::from(p.top + p.rows) * asset.size[1] / u32::from(meta.rows) - top,
                ]
            } else {
                [
                    0,
                    u32::from(p.top) * u32::from(meta.cell[1]),
                    u32::from(p.cols) * u32::from(meta.cell[0]),
                    u32::from(p.rows) * u32::from(meta.cell[1]),
                ]
            };
            passthrough(&mut display, format!(
                "\x1b7\x1b[{};{}H\x1b_Ga=p,i={id},p={slot},q=2,x=0,y={},w={},h={},c={},r={},C=1\x1b\\\x1b8",
                context.y + p.y + 1, context.x + p.x + 1,
                pixel_rect[1], pixel_rect[2], pixel_rect[3], p.cols, p.rows).as_bytes());
            painted.push(p.clone());
        }
        for &(id, p) in self.placements.difference(&next) {
            delete(&mut output, id, Some(p), false);
        }
        output.extend_from_slice(&display);
        self.placements = next;
        (painted, output)
    }

    pub(super) fn cleanup(&mut self, writer: &mut impl Write) -> std::io::Result<()> {
        SHOWING.store(false, Ordering::Relaxed);
        let mut output = Vec::new();
        for asset in self.assets.values() {
            delete(&mut output, asset.id, None, true);
        }
        if self.client != 0 {
            passthrough(&mut output, b"\x1b[?2026l");
        }
        self.assets.clear();
        self.placements.clear();
        self.bytes = 0;
        writer.write_all(&output)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn base64_padding_and_chunks_are_exact() {
        for (raw, encoded) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(base64(raw.as_bytes()), encoded);
        }
    }

    #[test]
    fn split_pane_offsets_include_top_status_and_reject_ambiguous_clients() {
        let fields = "wezterm|1|0|1|0|41|1|39|28|80|29|80|30|on|top|/dev/pts/1|123|1|attached,focused,UTF-8|on";
        let context = Context::parse(&fields.split('|').collect::<Vec<_>>()).unwrap();
        assert_eq!(
            (context.x, context.y, context.width, context.height),
            (41, 2, 39, 28)
        );
        for bad in [
            fields.replacen("|1|0|", "|2|0|", 1),
            fields.replace("|80|30|", "|90|30|"),
            fields.replace("UTF-8|on", "UTF-8|off"),
        ] {
            assert!(Context::parse(&bad.split('|').collect::<Vec<_>>()).is_none());
        }
        for hidden in [
            fields.replace("|123|1|", "|123|0|"),
            fields.replace(",focused", ""),
        ] {
            assert!(
                !Context::parse(&hidden.split('|').collect::<Vec<_>>())
                    .unwrap()
                    .visible
            );
        }
    }

    #[test]
    fn probe_filter_preserves_input_and_other_apc() {
        let mut input = b"typed\x1b[200~paste\x1b[201~".to_vec();
        let expected = input.clone();
        input.extend_from_slice(&response());
        input.extend_from_slice(b"\x1b_Gi=42;OK\x1b\\x");
        assert_eq!(
            filter_probe(&input),
            [expected.as_slice(), b"\x1b_Gi=42;OK\x1b\\x"].concat()
        );
        let pasted = [b"\x1b[200~".as_slice(), &response(), b"\x1b[201~"].concat();
        assert_eq!(filter_probe(&pasted), pasted);
        assert!(!observe_probe(&pasted, None));
    }

    fn fixture(directory: &Path) -> Placement {
        let key = "0123456789abcdef";
        let path = directory.join(key);
        std::fs::create_dir_all(&path).unwrap();
        let meta = Media {
            key: key.into(),
            cols: 4,
            rows: 6,
            cell: [20, 44],
        };
        std::fs::write(path.join("media.json"), serde_json::to_vec(&meta).unwrap()).unwrap();
        image::RgbImage::from_fn(80, 264, |x, y| {
            image::Rgb([x as u8, y as u8, (x * y) as u8])
        })
        .save(path.join("image.png"))
        .unwrap();
        Placement {
            key: key.into(),
            x: 3,
            y: 2,
            top: 0,
            rows: 3,
            cols: 4,
        }
    }
    fn context() -> Context {
        Context {
            client: 99,
            x: 41,
            y: 2,
            width: 39,
            height: 28,
            visible: true,
        }
    }

    #[test]
    fn cached_jpeg_crop_uses_original_dimensions_and_reuses_the_upload() {
        let directory = tempfile::tempdir().unwrap();
        let mut p = fixture(directory.path());
        image::RgbImage::new(199, 397)
            .save(directory.path().join(&p.key).join("image.jpg"))
            .unwrap();
        p.top = 1;
        p.cols = 2;
        let mut cache = Cache::default();
        let (_, first) = cache.frame(directory.path(), &[p.clone()], context());
        assert!(String::from_utf8_lossy(&first).contains("y=66,w=99,h=198,c=2,r=3,C=1"));
        std::fs::remove_dir_all(directory.path().join(&p.key)).unwrap();
        p.top = 3;
        let (painted, moved) = cache.frame(directory.path(), &[p.clone()], context());
        assert_eq!(painted, vec![p]);
        let moved = String::from_utf8(moved).unwrap();
        assert!(!moved.contains("a=t,"));
        assert!(moved.contains("y=198,w=99,h=199,c=2,r=3,C=1"));
    }

    #[test]
    fn scrolling_reuses_uploaded_png_and_crops_in_original_pixel_coordinates() {
        let directory = tempfile::tempdir().unwrap();
        let p = fixture(directory.path());
        let mut cache = Cache::default();
        let (painted, first) = cache.frame(directory.path(), &[p.clone()], context());
        assert_eq!(painted, vec![p.clone()]);
        let first = String::from_utf8(first).unwrap();
        assert_eq!(first.matches("a=t,").count(), 1);
        assert_eq!(
            first.matches("\x1bPtmux;").count(),
            2,
            "one atomic upload and one placement wrapper"
        );
        assert!(
            first.matches("m=1;").count() > 1,
            "fixture must exercise chunking"
        );
        assert!(first.contains("m=0;"));
        assert!(first.contains("\x1b\x1b[5;45H\x1b\x1b_Ga=p,"));
        std::fs::remove_dir_all(directory.path().join(&p.key)).unwrap();
        for top in [1, 2, 3, 2, 1, 0] {
            let scrolled = Placement {
                top,
                cols: 2,
                ..p.clone()
            };
            let (painted, packet) = cache.frame(directory.path(), &[scrolled.clone()], context());
            assert_eq!(painted, vec![scrolled]);
            assert!(
                packet.len() < 200,
                "warm movement must contain no raster payload"
            );
            let packet = String::from_utf8(packet).unwrap();
            assert!(!packet.contains("a=t,"));
            assert!(
                !packet.contains("a=d,"),
                "same placement is replaced atomically"
            );
            assert!(packet.contains(&format!("y={},w=40,h=132,c=2,r=3,C=1", top * 44)));
        }
        let (_, removed) = cache.frame(directory.path(), &[], context());
        assert!(String::from_utf8_lossy(&removed).contains("a=d,d=i,"));
        let (_, restored) = cache.frame(directory.path(), &[p.clone()], context());
        assert!(!String::from_utf8_lossy(&restored).contains("a=t,"));
        let (_, detached) = cache.frame(
            directory.path(),
            &[p],
            Context {
                client: 100,
                ..context()
            },
        );
        assert!(
            detached.is_empty(),
            "new client must not reuse an unconfirmed old client's data"
        );
    }

    #[test]
    fn repeated_images_have_distinct_placements_and_cleanup_deletes_only_owned_ids() {
        let directory = tempfile::tempdir().unwrap();
        let p = fixture(directory.path());
        let mut cache = Cache::default();
        let (_, first) = cache.frame(
            directory.path(),
            &[p.clone(), Placement { y: 8, ..p.clone() }],
            context(),
        );
        let first = String::from_utf8_lossy(&first);
        assert_eq!(first.matches("a=t,").count(), 1);
        assert!(first.contains("p=1,q=2"));
        assert!(first.contains("p=2,q=2"));
        let (_, hide) = cache.frame(
            directory.path(),
            &[p.clone()],
            Context {
                visible: false,
                ..context()
            },
        );
        assert!(!String::from_utf8_lossy(&hide).contains("a=p,"));
        assert_eq!(
            String::from_utf8_lossy(&hide).matches("a=d,d=i,").count(),
            2
        );
        let (_, restore) = cache.frame(directory.path(), &[p], context());
        assert!(!String::from_utf8_lossy(&restore).contains("a=t,"));
        let mut cleanup = Vec::new();
        cache.cleanup(&mut cleanup).unwrap();
        let cleanup = String::from_utf8(cleanup).unwrap();
        assert_eq!(cleanup.matches("a=d,d=I,i=").count(), 1);
        assert!(!cleanup.contains("d=A"));
        assert!(cache.assets.is_empty());
    }
}
