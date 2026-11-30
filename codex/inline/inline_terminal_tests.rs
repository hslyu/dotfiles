//! End-to-end regressions for native tmux image lifetime and replacement order.
use super::*;

#[test]
fn viewed_image_tool_shows_pixels_in_summary_and_transcript() {
    use crate::history_cell::HistoryCell;
    let Ok(path) = std::env::var("CODEX_INLINE_TEST_IMAGE") else {
        return;
    };
    crate::inline_media::set_active(true);
    let cell = crate::history_cell::new_view_image_tool_call(
        "fixture".into(),
        codex_utils_path_uri::LegacyAppPathString::from_string(path),
    );
    for lines in [
        cell.display_lines(80),
        cell.transcript_lines(80),
        crate::terminal_hyperlinks::visible_lines(cell.display_hyperlink_lines(80)),
        crate::terminal_hyperlinks::visible_lines(cell.transcript_hyperlink_lines(80)),
    ] {
        assert!(
            lines
                .iter()
                .any(|line| line.to_string().contains('\u{e000}'))
        );
        let mut buffer = Buffer::empty(Rect::new(0, 0, 80, 40));
        Paragraph::new(ratatui::text::Text::from(lines)).render(buffer.area, &mut buffer);
        std::assert_eq!(crate::inline_media::prepare(&mut buffer).len(), 1);
    }
    crate::inline_media::set_active(false);
}

#[test]
fn scrolling_sends_replacement_before_erasing_exposed_old_pixels() {
    let Ok(image) = std::env::var("CODEX_INLINE_TEST_IMAGE") else {
        return;
    };
    crate::inline_media::set_active(true);
    let markers = crate::inline_media::render("image", &image, Some(80), None).unwrap();
    let mut terminal = Terminal::with_options(CaptureBackend::new(80, 40)).unwrap();
    terminal.set_viewport_area(Rect::new(0, 0, 80, 40));
    for (index, offset) in [4, 3, 2, 3, 4, 2].into_iter().enumerate() {
        terminal.backend_mut().output.clear();
        terminal
            .draw(|frame| {
                for (row, marker) in markers.lines().enumerate() {
                    frame
                        .buffer_mut()
                        .set_string(2, offset + row as u16, marker, Style::default());
                }
            })
            .unwrap();
        let output = terminal.backend().output();
        let image_start = output.find("\x1bP0").expect("replacement image");
        let image_end = output[image_start..].find("\x1b\\").unwrap() + image_start;
        if let Some(clear) = output.find("\x1b[K") {
            assert!(
                clear > image_end,
                "frame {index}: a clear erased old graphics before the replacement arrived"
            );
        }
    }
    terminal.backend_mut().output.clear();
    terminal.draw(|_| {}).unwrap();
    assert!(!terminal.backend().output().contains("\x1bP0"));
    assert!(terminal.backend().output().contains("\x1b[K"));
    crate::inline_media::set_active(false);
}

#[test]
fn tail_clear_never_remains_on_a_row_containing_a_native_sixel_image() {
    if std::env::var_os("CODEX_INLINE_RENDERER").is_none() {
        return;
    }
    crate::inline_media::set_active(true);
    let mut before = Buffer::empty(Rect::new(0, 0, 80, 6));
    for y in 1..4 {
        before.set_string(
            3,
            y,
            format!("\u{e000}0123456789abcdef:{:02}:30\u{e001}", y - 1),
            Style::default(),
        );
    }
    let media = crate::inline_media::prepare(&mut before);
    std::assert_eq!(media.len(), 1);
    let mut after = before.clone();
    after.set_style(Rect::new(60, 1, 20, 3), Style::default().bg(Color::Blue));
    let updates = protect_inline_media(diff_buffers(&before, &after), &media, &after);
    assert!(!updates.is_empty());
    for update in updates {
        assert!(
            !matches!(update, DrawCommand::ClearToEnd { y: 1..=3, .. }),
            "EL anywhere on an image row deletes the native tmux image"
        );
        if let DrawCommand::Put { x, y, .. } = update {
            assert!(!media.iter().any(|p| p.area().contains((x, y).into())));
        }
    }
    crate::inline_media::set_active(false);
}
