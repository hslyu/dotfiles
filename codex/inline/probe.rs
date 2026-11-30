//! Development-only PTY probe; compiled against the CLI's existing dependencies.
//! It is not installed as a Codex command.
#![allow(dead_code)]
#[path = "inline_media.rs"]
mod inline_media;
mod inline_raster {
    pub(crate) use codex_inline_raster::*;
}

use ratatui::{buffer::Buffer, layout::Rect, style::Style};
use std::io::Write;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args[1] == "cached-image" || args[1] == "prepared-image" {
        let prepare = if args[1] == "cached-image" {
            inline_raster::prepare_cached_image
        } else {
            inline_raster::prepare_image
        };
        let start = std::time::Instant::now();
        let meta = prepare(&args[2], std::path::Path::new("."), 186, [20, 44]).unwrap();
        println!(
            "{}",
            serde_json::json!({"key":meta.key,"cols":meta.cols,"rows":meta.rows,
            "elapsed_ms":start.elapsed().as_secs_f64()*1000.0})
        );
        return;
    }
    inline_media::set_active(true);
    let event_focus = args[1] == "kitty-focus";
    if args[1] == "kitty" || event_focus {
        use std::io::Read;
        crossterm::terminal::enable_raw_mode().unwrap();
        let query = inline_media::probe_query();
        assert!(
            !query.is_empty(),
            "no safe client coordinate context: {:?}",
            inline_media::geometry()
        );
        std::io::stdout().write_all(&query).unwrap();
        std::io::stdout().flush().unwrap();
        let mut buffer = Vec::new();
        while !inline_media::observe_probe(&buffer) {
            let mut chunk = [0; 512];
            let n = std::io::stdin().read(&mut chunk).unwrap();
            assert!(n > 0);
            buffer.extend_from_slice(&chunk[..n]);
        }
        if !event_focus {
            crossterm::terminal::disable_raw_mode().unwrap();
        }
        inline_media::set_active(true);
        if std::env::var_os("CODEX_INLINE_PROBE_ALT").is_some() {
            std::io::stdout().write_all(b"\x1b[?1049h").unwrap();
        }
    }
    if args[1] == "image" {
        println!(
            "{}",
            inline_media::render("image", &args[2], Some(100), None)
                .expect("Rust image preparation")
        );
        return;
    }
    assert!(args[1] == "paint" || args[1] == "bench" || args[1] == "kitty" || event_focus);
    let top: u16 = args[3].parse().unwrap();
    let rows: u16 = args[4].parse().unwrap();
    let cols: u16 = args[5].parse().unwrap();
    let mut buffer = Buffer::empty(Rect::new(0, 0, 240, 40));
    for row in 0..rows {
        buffer.set_string(
            3,
            row + 2,
            format!("\u{e000}{}:{:02}:{cols}\u{e001}", args[2], row + top),
            Style::default(),
        );
    }
    let mut media = inline_media::prepare(&mut buffer);
    assert!(!media.is_empty());
    if args[1] == "bench" {
        use std::hint::black_box;
        use std::time::Instant;
        let geometry = inline_media::geometry();
        let start = Instant::now();
        let prepared = inline_media::prepare_paint(&media, Some(geometry), true);
        let mut frame = Vec::new();
        inline_media::paint_before(&mut frame, &prepared).unwrap();
        inline_media::paint_prepared(&mut frame, &prepared).unwrap();
        let cold_ms = start.elapsed().as_secs_f64() * 1000.0;
        let iterations = 5000;
        let start = Instant::now();
        for _ in 0..iterations {
            let prepared = inline_media::prepare_paint(&media, Some(inline_media::geometry()), false);
            frame.clear();
            inline_media::paint_before(&mut frame, &prepared).unwrap();
            inline_media::paint_prepared(&mut frame, &prepared).unwrap();
            black_box(&frame);
        }
        let warm_us = start.elapsed().as_secs_f64() * 1_000_000.0 / f64::from(iterations);
        let start = Instant::now();
        for top in 0..18u16 {
            let rows = 6.min(18 - top);
            let mut buffer = Buffer::empty(Rect::new(0, 0, 240, 40));
            for row in 0..rows {
                buffer.set_string(
                    3,
                    row + 2,
                    format!("\u{e000}{}:{:02}:{cols}\u{e001}", args[2], row + top),
                    Style::default(),
                );
            }
            let placements = inline_media::prepare(&mut buffer);
            let prepared = inline_media::prepare_paint(&placements, Some(geometry), true);
            frame.clear();
            inline_media::paint_before(&mut frame, &prepared).unwrap();
            inline_media::paint_prepared(&mut frame, &prepared).unwrap();
            black_box(&frame);
        }
        let slice_ms = start.elapsed().as_secs_f64() * 1000.0 / 18.0;
        println!(
            "INLINE_FRAME_BENCH cold_ms={cold_ms:.3} warm_us={warm_us:.3} new_slice_ms={slice_ms:.3}"
        );
        return;
    }
    let mut focus_frames = None;
    if event_focus {
        use crossterm::event::{Event, KeyCode};
        crossterm::execute!(std::io::stdout(), crossterm::event::EnableFocusChange).unwrap();
        let (wake, frames) = std::sync::mpsc::sync_channel(1);
        let redraw = wake.clone();
        inline_media::set_wake(move || { let _ = redraw.try_send(true); });
        std::thread::spawn(move || {
            while let Ok(event) = crossterm::event::read() {
                match event {
                    Event::FocusGained => {
                        inline_media::set_focused(true);
                        // The native TUI also renders directly for FocusGained.
                        let _ = wake.try_send(true);
                    }
                    Event::FocusLost => inline_media::set_focused(false),
                    Event::Key(key) if key.code == KeyCode::Char('q') => {
                        let _ = wake.send(false);
                        break;
                    }
                    _ => {}
                }
            }
        });
        focus_frames = Some(frames);
    }
    let mut frame_number = 0;
    let mut previous = None;
    loop {
        if event_focus && inline_media::defer_focus_frame() {
            if focus_frames.as_ref().unwrap().recv().ok() != Some(true) { break; }
            continue;
        }
        frame_number += 1;
        let geometry = inline_media::geometry();
        let redraw = previous.as_ref() != Some(&(media.clone(), geometry));
        previous = Some((media.clone(), geometry));
        let prepared = inline_media::prepare_paint(&media, Some(geometry), redraw);
        let mut packet = Vec::new();
        inline_media::paint_before(&mut packet, &prepared).unwrap();
        if geometry.cached() && std::env::var_os("CODEX_INLINE_PROBE_TEXT").is_some() {
            write!(
                &mut packet,
                "\x1b[{};1HFRAME-TEXT-{frame_number}",
                30 + frame_number
            )
            .unwrap();
        }
        inline_media::paint_prepared(&mut packet, &prepared).unwrap();
        assert!(packet.windows(3).any(|p| p == b"\x1bP0") || geometry.cached());
        std::fs::write(&args[6], &packet).unwrap();
        if event_focus {
            std::fs::OpenOptions::new().create(true).append(true)
                .open(format!("{}.frames", args[6])).unwrap()
                .write_all(&packet).unwrap();
        }
        std::fs::write(format!("{}.geometry", args[6]), format!("{geometry:?}")).unwrap();
        std::io::stdout().write_all(&packet).unwrap();
        std::io::stdout().flush().unwrap();
        if let Some(frames) = &focus_frames {
            if frames.recv().ok() != Some(true) { break; }
            continue;
        }
        if !args.get(7).is_some_and(|arg| arg == "hold") {
            break;
        }
        let mut line = String::new();
        if std::io::stdin().read_line(&mut line).unwrap() == 0 {
            break;
        }
        if let Some(crop) = line.strip_prefix("crop ") {
            let crop: Vec<u16> = crop
                .split_whitespace()
                .map(|n| n.parse().unwrap())
                .collect();
            let mut buffer = Buffer::empty(Rect::new(0, 0, 240, 40));
            for row in 0..crop[1] {
                buffer.set_string(
                    3,
                    crop[2] + row,
                    format!("\u{e000}{}:{:02}:{cols}\u{e001}", args[2], row + crop[0]),
                    Style::default(),
                );
            }
            media = inline_media::prepare(&mut buffer);
        }
    }
}
