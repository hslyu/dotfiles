//! Display math, image links and selection in the transcript.
use super::{Patch, Result};

pub(super) fn markdown(p: &mut Patch) -> Result<()> {
    let math = "markdown_render/math.rs";
    edits! { p;
        before math, "        let mut result = Self {" =>
            r#"        Self::new_with_cwd(input, options, width, None)
    }

    pub(super) fn new_with_cwd(input: &'a str, options: Options, width: Option<usize>,
                               cwd: Option<&std::path::Path>) -> Self {"#;
        change math, r#"        if !input.contains('$') && !input.contains("\\(") && !input.contains("\\[") {"# =>
            r#"        let has_math = input.contains('$') || input.contains("\\(") || input.contains("\\[");
        if !has_math && !input.contains("![") {"#;
    }
    // Use the same parser that already separates links, images and code from math.
    // A draft has no layout width and must never resolve image paths.
    edits! { p;
        after math, "        protected.extend(parser.into_offset_iter().filter_map(|(event, range)| {" =>
            r#"            if let Event::Start(Tag::Image { dest_url, .. }) = &event
                && width.is_some()
                && input[..range.start].rsplit('\n').next().unwrap_or("").trim().is_empty()
                && input[range.end..].split('\n').next().unwrap_or("").trim().is_empty()
                && let Some(image) = crate::inline_media::render("image", dest_url, width, cwd)
            {
                result.markdown.to_mut().replace_range(range.clone(), &"$".repeat(range.len()));
                result.replacements.push((range.clone(), image));
            }"#;
        before math, "        protected.sort_unstable_by_key(|range| range.start);" =>
            r#"        if !has_math {
            return result;
        }
        let has_images = !result.replacements.is_empty();"#;
        change math, r#"            let limit = body
                .char_indices()
                .map(|(i, _)| i)
                .find(|i| *i >= MAX_MATH_BYTES)
                .unwrap_or(body.len());"# =>
            "            let limit = body.ceil_char_boundary(MAX_MATH_BYTES);";
        change math, "                render::render(formula, mode).filter(|math| {" =>
            r#"                let image = if mode == MathMode::Display {
                    crate::inline_media::render("display_math", &input[span.clone()], width, cwd)
                } else {
                    None
                };
                image.map(|text| render::RenderedMath { text, required_width: None })
                    .or_else(|| render::render(formula, mode)).filter(|math| {"#;
        before math, r#"        result
    }

    pub(super) fn events"# =>
            r#"        if has_images {
            result.replacements.sort_by_key(|(range, _)| range.start);
        }"#;
    }
    let settings = "    let local_settings = local_settings.for_tui(&tui);";
    p.before("lib.rs", settings, "    crate::inline_media::set_active(mode.is_owned());")?;
    edits! { p;
        change "markdown_render.rs", "let math = math::MathMarkdown::new(input, options, width);" =>
            "let math = math::MathMarkdown::new_with_cwd(input, options, width, cwd);";
    }
    Ok(())
}

pub(super) fn view_images(p: &mut Patch) -> Result<()> {
    let history = "history_cell/patches.rs";
    edits! { p;
        change history, r#"        vec![truncate_line_with_ellipsis_if_overflow(
            line,
            width as usize,
        )]"# =>
            r#"        let mut lines = vec![truncate_line_with_ellipsis_if_overflow(line, width as usize)];
        crate::inline_media::append_image_lines(&mut lines, &self.path_label, width);
        lines"#;
        change history, "if let ([line], Some(link)) = (lines.as_mut_slice(), &self.link)" =>
            "if let (Some(line), Some(link)) = (lines.first_mut(), &self.link)";
        change history, "        adaptive_wrap_hyperlink_lines(\n            &[line]," =>
            r#"        let mut lines = adaptive_wrap_hyperlink_lines(
            &[line],"#;
        change history, r#"                .subsequent_indent("  ".into()),
        )
    }

    fn raw_lines(&self)"# =>
            r#"                .subsequent_indent("  ".into()),
        );
        let mut media = Vec::new();
        crate::inline_media::append_image_lines(&mut media, &self.path_label, width);
        lines.extend(plain_hyperlink_lines(media));
        lines
    }

    fn raw_lines(&self)"#;
    }
    Ok(())
}

pub(super) fn copy(p: &mut Patch) -> Result<()> {
    // Keep the logical marker intact until both plaintext and Markdown have
    // resolved their byte offsets, including drags starting inside an image.
    edits! { p;
        change "transcript_view/text.rs", r#"        let offsets = &row.visual.as_ref()?.offsets;
        let column = usize::from(column).saturating_sub(row.first_column);"# =>
            r#"        let column = usize::from(column).saturating_sub(row.first_column);
        if let Some(hit) = crate::inline_media::math_hit(&self.text[row.source.clone()], column) {
            return Some(row.source.start + hit.start..row.source.start + hit.end);
        }
        let offsets = &row.visual.as_ref()?.offsets;"#;
        change "transcript_view/selection.rs", r#"        Some(text)
    }

    /// A PRIMARY write"# =>
            r#"        Some(crate::inline_media::copy_math(text))
    }

    /// A PRIMARY write"#;
        change "markdown_copy.rs", "    (out, CopyFormat::Markdown)\n}" =>
            "    (crate::inline_media::copy_math(out), CopyFormat::Markdown)\n}";
    }
    Ok(())
}
