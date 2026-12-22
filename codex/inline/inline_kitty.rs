//! Client-side image storage. Only placement commands cross SSH on warm frames.
use super::{Media, Placement, Source, pixel_span};
use base64::prelude::{Engine as _, BASE64_STANDARD};
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::io::Write;
use std::path::Path;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

const QUERY_ID: u32 = 0xCD180001;
const BUDGET: usize = 64 * 1024 * 1024;
// A tmux server may survive its SSH client for days. Do not carry a
// terminal's graphics capability or uploaded image IDs into another client.
static PROBED_CLIENT: AtomicU64 = AtomicU64::new(0);
static RECHECK: AtomicBool = AtomicBool::new(false);
static CONFIRMED_CLIENT: AtomicU64 = AtomicU64::new(0);
static SHOWING: AtomicBool = AtomicBool::new(false);
static REFRESH: AtomicBool = AtomicBool::new(false);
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

#[cfg(test)]
mod viewport_tests {
    use super::*;
    use crate::inline_media::{PlacementKind, clip_viewports, viewport};
    use ratatui::layout::Rect;

    fn context() -> Context {
        Context {
            client: 42,
            x: 0,
            y: 0,
            width: 100,
            height: 40,
            visible: true,
        }
    }

    fn asset(directory: &Path, key: &str, color: [u8; 3]) {
        let folder = directory.join(key);
        std::fs::create_dir_all(&folder).unwrap();
        image::RgbImage::from_pixel(16, 16, image::Rgb(color))
            .save(folder.join("image.jpg"))
            .unwrap();
        let meta = Media {
            key: key.into(),
            cols: 2,
            rows: 1,
            cell: [8, 16],
        };
        std::fs::write(
            folder.join("media.json"),
            serde_json::to_vec(&meta).unwrap(),
        )
        .unwrap();
    }

    #[test]
    fn viewport_replacement_uploads_and_places_before_deleting_old_image() {
        let dir = tempfile::tempdir().unwrap();
        asset(dir.path(), "1111111111111111", [255, 0, 0]);
        asset(dir.path(), "2222222222222222", [0, 0, 255]);
        let first = viewport(Rect::new(0, 1, 2, 1), "1111111111111111", None);
        let next = Placement {
            key: "2222222222222222".into(),
            ..first.clone()
        };
        let mut cache = Cache::default();
        assert_eq!(cache.frame(dir.path(), &[first], context()).0.len(), 1);
        assert!(
            cache.retire(context(), &[next.clone()]).is_empty(),
            "keep a fixed viewport visible during upload"
        );
        let (_, bytes) = cache.frame(dir.path(), &[next.clone()], context());
        let wire = String::from_utf8(bytes).unwrap();
        let upload = wire.find("a=t,").unwrap();
        let place = wire.find("a=p,").unwrap();
        let delete = wire.find("a=d,").unwrap();
        assert!(upload < place && place < delete, "{wire}");
        let moved = Placement {
            area: Rect::new(1, 1, 2, 1),
            ..next.clone()
        };
        assert!(
            !cache.retire(context(), &[moved]).is_empty(),
            "moving layouts still retire before text moves"
        );
        let normal = Placement {
            kind: PlacementKind::Transcript,
            ..next
        };
        assert!(!cache.retire(context(), std::slice::from_ref(&normal)).is_empty());
        cache.frame(dir.path(), std::slice::from_ref(&normal), context());
        let shifted = Placement { area: Rect::new(0, 2, 2, 1), ..normal };
        assert!(cache.retire(context(), std::slice::from_ref(&shifted)).is_empty());
        let (_, motion) = cache.frame(dir.path(), &[shifted], context());
        let wire = String::from_utf8(motion).unwrap();
        assert!(wire.contains("a=p,") && !wire.contains("a=t,") && !wire.contains("a=d,"));
    }

    #[test]
    fn replay_keeps_only_placement_commands_for_the_same_client_and_geometry() {
        let dir = tempfile::tempdir().unwrap();
        let key = "1111111111111111";
        asset(dir.path(), key, [255, 0, 0]);
        let media = [viewport(Rect::new(0, 1, 2, 1), key, None)];
        let mut cache = Cache::default();
        let (_, initial) = cache.frame(dir.path(), &media, context());
        let age = cache.age;
        let (painted, replay) = cache.frame(dir.path(), &media, context());
        assert_eq!(painted, media);
        assert_eq!(age, cache.age);
        assert!(initial.ends_with(&replay));
        let text = String::from_utf8(replay).unwrap();
        assert!(text.contains("a=p,") && !text.contains("a=t,") && !text.contains("a=d,"));

        let offset = Context { y: 1, ..context() };
        let (_, shifted) = cache.frame(dir.path(), &media, offset);
        assert_ne!(shifted, text.as_bytes());
        let other = Context { client: 43, ..offset };
        let (_, uploaded) = cache.frame(dir.path(), &media, other);
        assert!(String::from_utf8(uploaded).unwrap().contains("a=t,"));
        let (_, hidden) = cache.frame(dir.path(), &media, Context { visible: false, ..other });
        assert!(String::from_utf8(hidden).unwrap().contains("a=d,"));
        let (_, restored) = cache.frame(dir.path(), &media, other);
        let text = String::from_utf8(restored).unwrap();
        assert!(text.contains("a=p,") && !text.contains("a=d,") && !text.contains("a=t,"));
    }

    #[test]
    fn zoom_updates_the_cached_source_crop_without_an_upload() {
        let dir = tempfile::tempdir().unwrap();
        asset(dir.path(), "1111111111111111", [255, 0, 0]);
        let first = viewport(Rect::new(0, 1, 2, 1), "1111111111111111", Some([0, 0, 16, 16]));
        let next = viewport(Rect::new(0, 1, 4, 1), &first.key, Some([4, 2, 8, 12]));
        let mut cache = Cache::default();
        let (_, initial) = cache.frame(dir.path(), &[first], context());
        assert!(String::from_utf8_lossy(&initial).contains("a=t,"));
        assert!(
            cache
                .retire(context(), std::slice::from_ref(&next))
                .is_empty()
        );
        let (painted, bytes) = cache.frame(dir.path(), &[next], context());
        let wire = String::from_utf8(bytes).unwrap();
        assert_eq!(painted.len(), 1);
        assert!(wire.contains("x=4,y=2,w=8,h=12,c=4,r=1"));
        assert!(!wire.contains("a=t,") && !wire.contains("a=d,"));
    }

    #[test]
    fn popup_retires_the_original_placement_and_reuses_the_cached_image() {
        let dir = tempfile::tempdir().unwrap();
        let key = "1111111111111111";
        asset(dir.path(), key, [255, 0, 0]);
        let original = viewport(Rect::new(0, 1, 4, 2), key, Some([0, 0, 16, 16]));
        let mut cache = Cache::default();
        cache.frame(dir.path(), std::slice::from_ref(&original), context());

        let mut clipped = vec![original.clone()];
        clip_viewports(&mut clipped, Rect::new(1, 0, 2, 4));
        assert!(!cache.retire(context(), &clipped).is_empty());
        let (painted, wire) = cache.frame(dir.path(), &clipped, context());
        let wire = String::from_utf8(wire).unwrap();
        assert_eq!(painted, clipped);
        assert!(wire.contains("x=0,y=0,w=4,h=16,c=1,r=2"));
        assert!(wire.contains("x=12,y=0,w=4,h=16,c=1,r=2"));
        assert!(!wire.contains("a=t,"));
        assert!(!cache.retire(context(), &[original]).is_empty());
    }

    fn tmux_fields() -> [&'static str; 20] {
        [
            "WezTerm 20240203-110809-5046fc22",
            "1",
            "0",
            "1",
            "0",
            "0",
            "0",
            "100",
            "40",
            "100",
            "40",
            "100",
            "41",
            "on",
            "bottom",
            "/dev/pts/42",
            "42",
            "1",
            "focused",
            "on",
        ]
    }

    #[test]
    fn app_blur_preserves_placements_but_hidden_panes_retire_them_once() {
        let dir = tempfile::tempdir().unwrap();
        let key = "1111111111111111";
        asset(dir.path(), key, [255, 0, 0]);
        let media = [viewport(Rect::new(0, 1, 2, 1), key, None)];
        let mut fields = tmux_fields();
        let (active, focused) = Context::parse(&fields).unwrap();
        assert!(focused);
        let mut cache = Cache::default();
        let (_, first) = cache.frame(dir.path(), &media, active);
        fields[18] = "attached,UTF-8";
        let (blurred, focused) = Context::parse(&fields).unwrap();
        assert!(!focused);
        assert_eq!(active, blurred);
        assert!(cache.retire(blurred, &media).is_empty());
        let (_, replay) = cache.frame(dir.path(), &media, blurred);
        assert!(first.ends_with(&replay));
        assert!(String::from_utf8_lossy(&replay).contains("a=p,"));
        for (index, value) in [(3, "0"), (4, "1"), (17, "0")] {
            let mut hidden = fields;
            hidden[index] = value;
            let (hidden, _) = Context::parse(&hidden).unwrap();
            assert!(!hidden.visible);
            let (_, removed) = cache.frame(dir.path(), &media, hidden);
            assert!(String::from_utf8_lossy(&removed).contains("a=d,"));
            assert!(cache.frame(dir.path(), &media, hidden).1.is_empty());
            assert_eq!(cache.frame(dir.path(), &media, active).1, replay);
        }
    }

    #[test]
    fn cached_graphics_requires_tmux_wezterm_identity_and_graphics_reply() {
        let mut fields = tmux_fields();
        fields[0] = "xterm(390)";
        assert!(Context::parse(&fields).is_none());
        fields[0] = "";
        assert!(Context::parse(&fields).is_none());
        fields[0] = "WezTerm 20240203-110809-5046fc22";
        let (context, focused) = Context::parse(&fields).unwrap();
        assert!(focused);
        CONFIRMED_CLIENT.store(0, Ordering::Relaxed);
        assert!(!observe_probe(&response(), None));
        assert!(!observe_probe(b"", Some(context)));
        assert!(!context.confirmed());
        PROBED_CLIENT.store(context.client, Ordering::Relaxed);
        assert!(observe_probe(&response(), Some(context)));
        assert!(context.confirmed());
        let next = Context { client: context.client + 1, ..context };
        invalidate_changed_client(Some(next));
        assert!(!context.confirmed() && !next.confirmed());
        assert!(!observe_probe(&response(), Some(context)));
        schedule_recheck(Some(Context { visible: false, ..next }));
        assert!(!take_recheck());
        schedule_recheck(Some(next));
        assert!(take_recheck());
        assert!(!take_recheck());
        PROBED_CLIENT.store(next.client, Ordering::Relaxed);
        schedule_recheck(Some(next));
        assert!(!take_recheck());
        assert!(observe_probe(&response(), Some(next)));
        assert!(next.confirmed());
        invalidate_changed_client(None);
    }
}

impl Context {
    // Fail closed for ambiguous client coordinates (multiple clients, zoomed
    // viewports, linked windows, or disabled passthrough). Native SIXEL remains
    // available in those cases. pane_top already includes a top pane border.
    pub(super) fn parse(fields: &[&str]) -> Option<(Self, bool)> {
        let [
            term_type,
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
        // tmux already queried the attached terminal's identity, even when
        // SSH advertises TERM=xterm-256color. A second XTVERSION reply can reach
        // the pane as keyboard input.
        if (*term_type != "WezTerm" && !term_type.starts_with("WezTerm "))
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
        // An obscuring macOS window changes keyboard focus, not the pane's
        // location or visibility. Keep focus out of the placement cache key.
        let focused = client_flags.split(',').any(|flag| flag == "focused");
        let context = Self {
            client: hash.finish().max(1),
            x,
            y,
            width,
            height,
            visible: *active == "1" && *in_mode == "0" && *pane_active == "1",
        };
        Some((context, focused))
    }

    pub(super) fn confirmed(self) -> bool {
        CONFIRMED_CLIENT.load(Ordering::Relaxed) == self.client
    }
}

pub(super) fn probe_query(context: Option<Context>) -> Vec<u8> {
    let Some(context) = context.filter(|c| c.visible && focused()) else {
        return Vec::new();
    };
    if PROBED_CLIENT.swap(context.client, Ordering::Relaxed) == context.client {
        return Vec::new();
    }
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
    let Some(context) = context else { return false };
    if !probe_responses(buffer)
        .iter()
        .any(|(_, _, success)| *success)
    {
        return false;
    }
    if PROBED_CLIENT.load(Ordering::Relaxed) != context.client {
        return false;
    }
    CONFIRMED_CLIENT.store(context.client, Ordering::Relaxed);
    REFRESH.store(true, Ordering::Relaxed);
    true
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
    let client = context.map_or(0, |c| c.client);
    if PROBED_CLIENT.load(Ordering::Relaxed) != client {
        CONFIRMED_CLIENT.store(0, Ordering::Relaxed);
        PROBED_CLIENT.store(0, Ordering::Relaxed);
    }
}

pub(super) fn schedule_recheck(context: Option<Context>) {
    if focused()
        && context.is_some_and(|c| c.visible && c.client != PROBED_CLIENT.load(Ordering::Relaxed))
    {
        RECHECK.store(true, Ordering::Release);
    }
}

pub(crate) fn take_recheck() -> bool {
    RECHECK.swap(false, Ordering::Acquire)
}

pub(crate) fn set_wake(callback: impl Fn() + Send + Sync + 'static) {
    let _ = WAKE.set(Box::new(callback));
}
pub(crate) fn set_focused(focused: bool) {
    FOCUSED.store(focused, Ordering::Relaxed);
}
fn focused() -> bool {
    FOCUSED.load(Ordering::Relaxed)
}
pub(super) fn tick(changed: bool, focus_event: bool, foreground: bool) {
    // A deferred frame still needs a wake on blur. Only replay unchanged
    // placements for the foreground pane, including on focus return.
    let refresh = foreground && SHOWING.load(Ordering::Relaxed);
    if (changed || focus_event || refresh || RECHECK.load(Ordering::Acquire))
        && let Some(wake) = WAKE.get()
    {
        if refresh {
            REFRESH.store(true, Ordering::Relaxed);
        }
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

// A full Kitty packet carries 4096 base64 characters. One tmux DCS keeps
// other panes from interleaving chunks. Only the APC delimiters contain ESC.
fn transmit(output: &mut Vec<u8>, id: u32, image: &[u8]) {
    const CHUNK: usize = 3072;
    let mut encoded = [0; 4096];
    output.reserve(image.len().div_ceil(3) * 4 + image.len().div_ceil(CHUNK) * 16 + 64);
    output.extend_from_slice(b"\x1bPtmux;");
    write!(output, "\x1b\x1b_Ga=t,t=d,f=100,i={id},").expect("write to Vec");
    let mut chunks = image.chunks(CHUNK);
    while let Some(chunk) = chunks.next() {
        let len = BASE64_STANDARD.encode_slice(chunk, &mut encoded).expect("bounded chunk");
        let more = chunks.len() != 0;
        output.extend_from_slice(if more { b"q=2,m=1;" } else { b"q=2,m=0;" });
        output.extend_from_slice(&encoded[..len]);
        output.extend_from_slice(b"\x1b\x1b\\");
        if more {
            output.extend_from_slice(b"\x1b\x1b_G");
        }
    }
    output.extend_from_slice(b"\x1b\\");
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
    meta: Option<Media>,
    bytes: usize,
    age: u64,
    size: [u32; 2],
    direct: bool,
}
impl Asset {
    fn crop(&self, placement: &Placement) -> Option<[u32; 4]> {
        let cols = placement.area.width;
        let rows = placement.area.height;
        let [width, height] = self.size;
        match placement.source {
            Source::Pixels([x, y, w, h]) => {
                (x.checked_add(w)? <= width && y.checked_add(h)? <= height).then_some([x, y, w, h])
            }
            Source::Cells { left, top } => {
                let meta = self.meta.as_ref()?;
                if left + cols > meta.cols || top + rows > meta.rows {
                    return None;
                }
                if self.direct {
                    let (x, w) = pixel_span(width, left, cols, meta.cols);
                    let (y, h) = pixel_span(height, top, rows, meta.rows);
                    Some([x, y, w, h])
                } else {
                    let [cw, ch] = meta.cell.map(u32::from);
                    Some([
                        u32::from(left) * cw,
                        u32::from(top) * ch,
                        u32::from(cols) * cw,
                        u32::from(rows) * ch,
                    ])
                }
            }
        }
    }
}

pub(super) struct Cache {
    client: u64,
    assets: HashMap<String, Asset>,
    placements: HashMap<(u32, u32), Placement>,
    // Placement commands only. Replaying an idle frame must never re-upload
    // pixels or repeat a deletion from a previous frame.
    display: Vec<u8>,
    next_id: u32,
    age: u64,
    bytes: usize,
    context: Option<Context>,
}
impl Default for Cache {
    fn default() -> Self {
        // Distinct from Codex's transcript/pet IDs and from other live Codex
        // processes sharing the same physical terminal.
        Self {
            client: 0,
            assets: HashMap::new(),
            placements: HashMap::new(),
            display: Vec::new(),
            next_id: 0xD0000000 | ((std::process::id() & 0xffff) << 12),
            age: 0,
            bytes: 0,
            context: None,
        }
    }
}
impl Cache {
    // Replay placements on the observer's recovery tick, not every spinner frame.
    pub(super) fn needs_refresh(&self, context: Context) -> bool {
        REFRESH.swap(false, Ordering::Relaxed) || self.context != Some(context)
    }

    pub(super) fn retire(&self, context: Context, next: &[Placement]) -> Vec<u8> {
        let mut output = Vec::new();
        if context.client == self.client {
            // Remove images before tmux applies text insert/delete/scroll
            // operations. WezTerm's recorded placement rows do not follow all
            // of those cell moves, leaving orphaned image strips otherwise.
            let ids: HashSet<_> = self
                .placements
                .iter()
                .filter_map(|(&(id, slot), old)| {
                    let fixed = self.context == Some(context)
                        && next.get((slot - 1) as usize).is_some_and(|new| old.can_replace(new));
                    (!fixed).then_some(id)
                })
                .collect();
            for id in ids {
                delete(&mut output, id, None, false);
            }
        }
        output
    }
    fn upload(&mut self, directory: &Path, p: &Placement, output: &mut Vec<u8>) -> Option<()> {
        let key = p.key.as_str();
        if self.assets.contains_key(key) {
            return Some(());
        }
        let data;
        let (meta, direct, (width, height), image) = if let super::PlacementKind::Draft(png) = &p.kind {
            let Source::Pixels([_, _, w, h]) = p.source else { return None };
            (None, false, (w, h), png.as_ref())
        } else {
            let meta = Media::read(directory, key)?;
            let jpeg = directory.join(key).join("image.jpg");
            let direct = jpeg.is_file();
            let path = if direct { jpeg } else { directory.join(key).join("image.png") };
            if path.metadata().ok()?.len() > 32_000_000 {
                return None;
            }
            let size = image::image_dimensions(&path).ok()?;
            data = std::fs::read(path).ok()?;
            (Some(meta), direct, size, data.as_slice())
        };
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
        transmit(output, id, image);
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
        if context.visible
            && self.context == Some(context)
            && self.placements.len() == media.len()
            && self.placements.iter().all(|(&(_, slot), old)| {
                media.get((slot - 1) as usize) == Some(old)
            })
        {
            return (media.to_vec(), self.display.clone());
        }
        self.display.clear();
        let mut output = Vec::new();
        if !context.visible {
            for &(id, p) in self.placements.keys() {
                delete(&mut output, id, Some(p), false);
            }
            self.placements.clear();
            self.context = Some(context);
            return (media.to_vec(), output);
        }
        self.age += 1;
        let mut painted = Vec::with_capacity(media.len());
        let mut next = HashMap::with_capacity(media.len());
        self.display.reserve(media.len() * 96);
        for (index, p) in media.iter().enumerate() {
            let area = p.area;
            if area.right() > context.width || area.bottom() > context.height {
                continue;
            }
            if self.upload(directory, p, &mut output).is_none() {
                continue;
            }
            let asset = self.assets.get_mut(&p.key).unwrap();
            let Some([x, y, w, h]) = asset.crop(p) else {
                continue;
            };
            asset.age = self.age;
            let id = asset.id;
            let slot = index as u32 + 1;
            next.insert((id, slot), p.clone());
            // Cursor positioning and graphics must be inside the SAME tmux
            // wrapper. A pane-local CUP outside it is not a client coordinate.
            passthrough(&mut self.display, format!(
                "\x1b7\x1b[{};{}H\x1b_Ga=p,i={id},p={slot},q=2,x={x},y={y},w={w},h={h},c={},r={},C=1\x1b\\\x1b8",
                context.y + area.y + 1,
                context.x + area.x + 1,
                area.width,
                area.height,
            ).as_bytes());
            painted.push(p.clone());
        }
        // Install the replacement before removing the previous placement.
        // In particular, a slow upload must leave the old viewport visible.
        output.extend_from_slice(&self.display);
        for &(id, p) in self.placements.keys().filter(|key| !next.contains_key(key)) {
            delete(&mut output, id, Some(p), false);
        }
        self.placements = next;
        self.context = Some(context);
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
        self.display.clear();
        self.context = None;
        self.bytes = 0;
        writer.write_all(&output)
    }
}
