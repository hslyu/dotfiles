"""Display math, image links and selection in the transcript."""


def patch_markdown(patch):
    math = 'markdown_render/math.rs'
    patch.before(math, '        let mut result = Self {',
        '''        Self::new_with_cwd(input, options, width, None)
    }

    pub(super) fn new_with_cwd(input: &'a str, options: Options, width: Option<usize>,
                               cwd: Option<&std::path::Path>) -> Self {''')
    patch.change(math,
        r'''        if !input.contains('$') && !input.contains("\\(") && !input.contains("\\[") {''',
        r'''        let has_math = input.contains('$') || input.contains("\\(") || input.contains("\\[");
        if !has_math && !input.contains("![") {''')
    # Use the same parser that already separates links, images and code from math.
    # A draft has no layout width and must never resolve image paths.
    patch.after(math, '        protected.extend(parser.into_offset_iter().filter_map(|(event, range)| {',
        r'''            if let Event::Start(Tag::Image { dest_url, .. }) = &event
                && width.is_some()
                && input[..range.start].rsplit('\n').next().unwrap_or("").trim().is_empty()
                && input[range.end..].split('\n').next().unwrap_or("").trim().is_empty()
                && let Some(image) = crate::inline_media::render("image", dest_url, width, cwd)
            {
                result.markdown.to_mut().replace_range(range.clone(), &"$".repeat(range.len()));
                result.replacements.push((range.clone(), image));
            }''')
    patch.before(math, '        protected.sort_unstable_by_key(|range| range.start);',
        '''        if !has_math {
            return result;
        }
        let has_images = !result.replacements.is_empty();''')
    patch.change(math,
        '''            let limit = body
                .char_indices()
                .map(|(i, _)| i)
                .find(|i| *i >= MAX_MATH_BYTES)
                .unwrap_or(body.len());''',
        '            let limit = body.ceil_char_boundary(MAX_MATH_BYTES);')
    patch.change(math, '                render::render(formula, mode).filter(|math| {',
        '''                let image = if mode == MathMode::Display {
                    crate::inline_media::render("display_math", &input[span.clone()], width, cwd)
                } else {
                    None
                };
                image.map(|text| render::RenderedMath { text, required_width: None })
                    .or_else(|| render::render(formula, mode)).filter(|math| {''')
    patch.before(math, '        result\n    }\n\n    pub(super) fn events',
        '''        if has_images {
            result.replacements.sort_by_key(|(range, _)| range.start);
        }''')
    settings = '    let local_settings = local_settings.for_tui(&tui);'
    patch.before('lib.rs', settings, '    crate::inline_media::set_active(mode.is_owned());')
    patch.change('markdown_render.rs', 'let math = math::MathMarkdown::new(input, options, width);',
        'let math = math::MathMarkdown::new_with_cwd(input, options, width, cwd);')


def patch_view_images(patch):
    history = 'history_cell/patches.rs'
    patch.change(history,
        '''        vec![truncate_line_with_ellipsis_if_overflow(
            line,
            width as usize,
        )]''',
        '''        let mut lines = vec![truncate_line_with_ellipsis_if_overflow(line, width as usize)];
        crate::inline_media::append_image_lines(&mut lines, &self.path_label, width);
        lines''')
    patch.change(history, 'if let ([line], Some(link)) = (lines.as_mut_slice(), &self.link)',
        'if let (Some(line), Some(link)) = (lines.first_mut(), &self.link)')
    patch.change(history,
        '''        adaptive_wrap_hyperlink_lines(
            &[line],''',
        '''        let mut lines = adaptive_wrap_hyperlink_lines(
            &[line],''')
    patch.change(history,
        '''                .subsequent_indent("  ".into()),
        )
    }

    fn raw_lines(&self)''',
        '''                .subsequent_indent("  ".into()),
        );
        let mut media = Vec::new();
        crate::inline_media::append_image_lines(&mut media, &self.path_label, width);
        lines.extend(plain_hyperlink_lines(media));
        lines
    }

    fn raw_lines(&self)''')


def patch_copy(patch):
    # Keep the logical marker intact until both plaintext and Markdown have
    # resolved their byte offsets, including drags starting inside an image.
    patch.change('transcript_view/text.rs',
        '''        let offsets = &row.visual.as_ref()?.offsets;
        let column = usize::from(column).saturating_sub(row.first_column);''',
        '''        let column = usize::from(column).saturating_sub(row.first_column);
        if let Some(hit) = crate::inline_media::math_hit(&self.text[row.source.clone()], column) {
            return Some(row.source.start + hit.start..row.source.start + hit.end);
        }
        let offsets = &row.visual.as_ref()?.offsets;''')
    patch.change('transcript_view/selection.rs', '        Some(text)\n    }\n\n    /// A PRIMARY write',
        '        Some(crate::inline_media::copy_math(text))\n    }\n\n    /// A PRIMARY write')
    patch.change('markdown_copy.rs', '    (out, CopyFormat::Markdown)\n}',
        '    (crate::inline_media::copy_math(out), CopyFormat::Markdown)\n}')
