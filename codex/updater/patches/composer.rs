//! Draft formulas, pasted image previews and line wrapping.
use super::{Patch, Result};

pub(super) fn draft_math(p: &mut Patch) -> Result<()> {
    // Use the transcript parser's escaping, currency and Markdown protection.
    // In the editor, copied displays can also sit in the middle of prose.
    let math = "markdown_render/math.rs";
    edits! { p;
        after "markdown_render.rs", "mod math;" => "pub(crate) use math::FormulaIndex;";
        before math, "        let mut result = Self {" =>
            r#"        Self::parse(input, options, width, cwd, None)
    }

    fn parse(input: &'a str, options: Options, width: Option<usize>,
             cwd: Option<&std::path::Path>, mut spans: Option<&mut Vec<Range<usize>>>) -> Self {
        let draft = spans.is_some();"#;
        change math, "let rejected_display = display && line_has_text;" =>
            "let rejected_display = !draft && display && line_has_text;";
        change math, "                    if !rejected_display\n" =>
            "                    if !draft && !rejected_display\n";
        before math, "            let rendered = if super::preferences::current().math && formula.len() < MAX_MATH_BYTES {" =>
            r#"            if let Some(ranges) = &mut spans {
                offset = span.end;
                if formula.len() < MAX_MATH_BYTES && !formula.trim().is_empty() {
                    ranges.push(start + open.len()..end);
                }
                continue;
            }"#;
        before math, "                    let span = start..input.len();" =>
            "                    if draft { break; }";
        after math, "mod render;" =>
            r#"
/// Store only byte ranges. Moving the caret never reparses or copies the draft.
#[derive(Debug, Default)]
pub(crate) struct FormulaIndex {
    revision: Option<u64>,
    spans: Vec<Range<usize>>,
}

impl FormulaIndex {
    pub(crate) fn nearest<'a>(&mut self, text: &'a str, revision: u64, cursor: usize) -> Option<&'a str> {
        if !super::preferences::current().math {
            return None;
        }
        if self.revision != Some(revision) {
            self.revision = Some(revision);
            self.spans.clear();
            if text.len() <= 65536 && text.contains(['$', '\\']) {
                let options = Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH;
                MathMarkdown::parse(text, options, None, None, Some(&mut self.spans));
            }
        }
        let i = self.spans.partition_point(|span| span.end < cursor);
        let before = self.spans[..i].last();
        let after = self.spans.get(i);
        let span = match (before, after) {
            (Some(a), Some(b)) if cursor - a.end <= b.start.saturating_sub(cursor) => a,
            (_, Some(b)) => b,
            (a, None) => a?,
        };
        text.get(span.clone())
    }
}
"#;
        before "bottom_pane/textarea.rs", "    wrap_cache: RefCell<Option<WrapCache>>," =>
            "    formulas: RefCell<crate::markdown_render::FormulaIndex>,";
        before "bottom_pane/textarea.rs", "            wrap_cache: RefCell::new(None)," =>
            "            formulas: RefCell::default(),";
        before "bottom_pane/textarea.rs", "    pub fn text(&self) -> &str {" =>
            r#"    pub(super) fn draft_formula(&self) -> Option<&str> {
        self.formulas.borrow_mut().nearest(&self.text, self.text_revision, self.cursor_pos)
    }
"#;
        before "bottom_pane/chat_composer.rs", "    pub(crate) fn current_cursor(&self) -> usize {" =>
            r#"    pub(super) fn draft_formula(&self) -> Option<&str> {
        if self.draft.is_bash_mode || !self.draft.input_enabled {
            return None;
        }
        self.draft.textarea.draft_formula()
    }
"#;
        before "bottom_pane/mod.rs", "    pub(crate) fn composer_local_images(&self) -> &[LocalImageAttachment] {" =>
            r#"    pub(crate) fn draft_formula(&self) -> Option<&str> {
        self.composer.draft_formula()
    }
"#;
    }
    let tile = "transcript_image/composer.rs";
    edits! { p;
        change tile, "    style: TileStyle,\n    frames: FrameRequester," =>
            r#"    style: TileStyle,
    math: crate::inline_media::FormulaPreview,
    frames: FrameRequester,"#;
        after tile, "            frames: frames.clone()," => "            math: Default::default(),";
        before tile, "        let mut x = area.x;" =>
            "        self.math.request(area.width, self.style.cell_size, self.style.protocol, &self.frames);";
        before tile, "        let mut ordered: Vec<_> = attachments.iter().collect();" =>
            r#"        let strip = if visible > 0 { HEIGHT } else { 0 };
        if let Some(tile) = self.math.tile(area.width)
            && area.height >= strip + tile.area().height
        {
            let rect = Rect { x: area.x, y: area.y + strip, ..tile.area() };
            inline.push(tile.clone().at(rect));
        }
        if visible == 0 || area.height < HEIGHT { return; }"#;
    }
    Ok(())
}

pub(super) fn composer(p: &mut Patch) -> Result<()> {
    // Only the local composer may read local paths. Leave transcript protocol detection alone.
    edits! { p;
        change "app.rs", r#"        let protocol = protocol.filter(|_| {
            !self.app_server_target.uses_remote_workspace()
                && crate::projectless::has_only_local_environments(&self.environment_manager)
        });
        self.chat_widget
            .prepare_composer_images(protocol, cell_size, &tui.frame_requester());"# =>
            r#"        let local = !self.app_server_target.uses_remote_workspace()
            && crate::projectless::has_only_local_environments(&self.environment_manager);
        let protocol = protocol.filter(|_| local);
        self.chat_widget
            .prepare_composer_images(local, protocol, cell_size, &tui.frame_requester());"#;
        after "chatwidget/rendering.rs", "    pub(crate) fn prepare_composer_images(\n        &mut self," =>
            "        local: bool,";
        change "chatwidget/rendering.rs", r#"        self.composer_images = protocol
            .filter(|_| {
                !self.bottom_pane.composer_local_images().is_empty()
                    && self.no_modal_or_popup_active()
            })
            .and_then(|protocol| {
                crate::transcript_image::composer::ComposerImages::for_terminal(
                    protocol,
                    cell_size,
                    self.composer_images.take(),
                    frames,
                )
            });"# =>
            r#"        let active = local && self.no_modal_or_popup_active();
        let formula = active.then(|| self.bottom_pane.draft_formula()).flatten();
        self.composer_images = if active && (formula.is_some() || !self.bottom_pane.composer_local_images().is_empty())
        {
            crate::transcript_image::composer::ComposerImages::for_terminal(
                protocol, cell_size, self.composer_images.take(), frames,
            ).map(|mut previews| {
                previews.update_formula(formula);
                previews
            })
        } else {
            None
        };"#;
    }
    for (name, line) in [
        ("app/owned_transcript.rs", "frame.image_placements.extend(previews.placements.take());"),
        ("app.rs", "frame.image_placements = previews.placements.take();"),
    ] {
        p.after(name, line, "                frame.inline_viewports.extend(previews.inline.take());")?;
    }
    let tile = "transcript_image/composer.rs";
    edits! { p;
        change tile, r#"// Six columns by three rows is square with typical 8 × 16 pixel cells.
const WIDTH: u16 = 6;
const HEIGHT: u16 = 3;"# =>
            r#"use crate::inline_media::Placement;

const WIDTH: u16 = 18;
const HEIGHT: u16 = 6;"#;
        after tile, "struct TileStyle {" => "    inline: bool,";
        change tile, "type Tile = Option<Arc<TranscriptImage>>;" =>
            r#"#[derive(Clone)]
enum PreviewTile {
    Native(Arc<TranscriptImage>),
    Inline(Placement),
}
type Tile = Option<PreviewTile>;"#;
        after tile, "    pub(crate) placements: RefCell<Vec<ImagePlacement>>," =>
            "    pub(crate) inline: RefCell<Vec<Placement>>,";
        change tile, "        protocol: ImageProtocol," => "        protocol: Option<ImageProtocol>,";
        change tile, "        // Kitty can scale a nominal raster into its cell placement. Sixel needs physical pixels." =>
            r#"        let geometry = crate::inline_media::pdf_geometry();
        let (protocol, cell_size) = match geometry {
            Some(([w, h], cached)) => (
                if cached { ImageProtocol::Kitty } else { ImageProtocol::Sixel },
                Some((u32::from(w), u32::from(h))),
            ),
            None => (protocol?, cell_size),
        };"#;
        after tile, "        let style = TileStyle {" => "            inline: geometry.is_some(),";
        after tile, "            placements: RefCell::default()," => "            inline: RefCell::default(),";
        after tile, "        placements.clear();" =>
            r#"        let mut inline = self.inline.borrow_mut();
        inline.clear();"#;
        change tile, "                        .map(|preview| Arc::new(style.make_tile(&preview, size)));" =>
            r#"                        .and_then(|preview| {
                            let image = style.make_tile(&preview, size);
                            if style.inline {
                                Placement::draft(image).map(PreviewTile::Inline)
                            } else {
                                Some(PreviewTile::Native(Arc::new(image)))
                            }
                        });"#;
        change tile, "            if let Some(image) = image {" =>
            r#"            if let Some(PreviewTile::Inline(view)) = image {
                inline.push(view.at(tile));
            } else if let Some(PreviewTile::Native(image)) = image {"#;
        change tile, "        let scale = width.div_ceil(384).max(height.div_ceil(160));" =>
            r#"        if self.protocol == ImageProtocol::Sixel && width <= 576 && height <= 384 {
            return Some((width, height));
        }
        let scale = width.div_ceil(256).max(height.div_ceil(160));"#;
        change tile, r#"            } else {
                Paragraph::new(attachment.placeholder.as_str())"# =>
            r#"            } else if !self.style.inline || !loading.is_loading() {
                Paragraph::new(attachment.placeholder.as_str())"#;
        change tile, r#"    /// Reserve a blank row between any visible strip and the draft.
    pub(crate) fn height(&self, width: u16, count: usize) -> u16 {
        let (visible, hidden) = visible_thumbnails(width, count);
        if visible > 0 {
            HEIGHT + 1
        } else if hidden > 0 && u32::from(width) >= 2 + hidden.ilog10() {
            2
        } else {
            0
        }
    }"# =>
            r#"    pub(crate) fn update_formula(&mut self, formula: Option<&str>) {
        self.math.update(formula.filter(|_| self.style.inline));
    }

    /// In narrow panes keep the editable references instead of an empty strip.
    pub(crate) fn height(&self, width: u16, count: usize) -> u16 {
        let (visible, _) = visible_thumbnails(width, count);
        let strip = if visible > 0 { HEIGHT } else { 0 };
        strip + self.math.tile(width).map_or(0, |tile| tile.area().height)
    }"#;
    }
    let layout = "bottom_pane/chat_composer/composer_layout.rs";
    edits! { p;
        change layout, "        let input_height = [" => "        let mut input_height = [";
        change "bottom_pane/chat_composer.rs", "            if state.scroll > 0 {" =>
            r#"            if state.scroll > 1 || (state.scroll == 1 && (thumbnails.is_empty()
                || !self.draft.textarea.image_caption(textarea_rect.width))) {"#;
    }
    for marker in ["self.elements.push(TextElement { id, range });", "let len_before = self.elements.len();"] {
        p.before("bottom_pane/textarea.rs", &["        ", marker].concat(), "        self.wrap_cache.replace(None);")?;
    }
    edits! { p;
        change layout, r#"        if thumbnails <= available.saturating_sub(basic) {
            available -= thumbnails;"# =>
            r#"        // When the strip represents the leading references, let the editor
        // scroll just that row away. Moving back into it restores normal editing.
        let caption = u16::from(thumbnails > 0 && self.draft.textarea.image_caption(inner_width));
        if thumbnails - caption <= available.saturating_sub(basic) {
            input_height -= caption;
            available -= thumbnails - caption;"#;
    }
    image_wrapping(p)?;
    Ok(())
}

pub(super) fn image_wrapping(p: &mut Patch) -> Result<()> {
    // Use exactly the upstream width policy for captions and the editable tail.
    let area = "bottom_pane/textarea.rs";
    edits! { p;
        change area, "wrapping::wrapped_lines(display_text.as_ref(), width, self.ambiguous_width)" =>
            "self.draft_lines(&display_text, width)";
        before area, "    /// Returns cached grapheme-safe visual ranges, including cursor-position sentinel bytes." =>
            r#"    fn image_ranges(&self) -> impl Iterator<Item = &Range<usize>> {
        self.text_element_ranges().filter(|r| {
            self.text[r.start..r.end].strip_prefix("[Image #")
                .and_then(|s| s.strip_suffix(']'))
                .is_some_and(|s| s.parse::<usize>().is_ok())
        })
    }

    pub(super) fn image_caption(&self, width: u16) -> bool {
        let rows = self.wrapped_lines(width);
        let Some(next) = rows.get(1) else { return false };
        if self.cursor_pos < next.start || self.mouse_selection.is_some() {
            return false;
        }
        let mut pos = 0;
        for r in self.image_ranges() {
            if r.start != pos { break; }
            pos = r.end + usize::from(self.text.as_bytes().get(r.end) == Some(&b' '));
            if pos == next.start { return true; }
        }
        false
    }

    // Visual breaks only. Keep original UTF-8 offsets, undo and submitted text.
    fn draft_lines(&self, text: &str, width: u16) -> Vec<Range<usize>> {
        let mut images = self.image_ranges().peekable();
        let mut lines = Vec::new();
        let mut start = 0;
        while let Some(range) = images.next() {
            let end = range.end;
            let next = end + usize::from(text.as_bytes().get(end) == Some(&b' '));
            if text[next..].starts_with('\n') || images.peek().is_some_and(|r| r.start == next) {
                continue;
            }
            let mut rows = wrapping::wrapped_lines(&text[start..end], width, self.ambiguous_width);
            if rows.len() > 1 && rows.last().is_some_and(|row| row.start == end - start) {
                rows.pop();
            }
            lines.extend(rows.into_iter().map(|r| r.start + start..r.end + start));
            start = next;
        }
        let tail = wrapping::wrapped_lines(&text[start..], width, self.ambiguous_width);
        if start == 0 {
            return tail;
        }
        lines.extend(tail.into_iter().map(|r| r.start + start..r.end + start));
        lines
    }
"#;
    }
    Ok(())
}
