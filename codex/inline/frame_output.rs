//! Stage a TUI frame, including cursor and SGR repairs, before touching the PTY.
//! Crossterm's execute/flush calls otherwise expose pieces of a loading frame.
use std::io::{self, Write};
use std::sync::{Arc, Mutex};

struct State<W> {
    writer: W,
    pending: Vec<u8>,
    depth: usize,
}

pub(crate) struct FrameWriter<W>(Arc<Mutex<State<W>>>);

impl<W> Clone for FrameWriter<W> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<W: Write> FrameWriter<W> {
    pub(crate) fn new(writer: W) -> Self {
        Self(Arc::new(Mutex::new(State { writer, pending: Vec::new(), depth: 0 })))
    }

    pub(crate) fn begin_frame(&self) -> FrameGuard<W> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).depth += 1;
        FrameGuard { writer: self.clone(), active: true }
    }

    fn finish_frame(&self) -> io::Result<()> {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        state.depth -= 1;
        if state.depth == 0 {
            let pending = std::mem::take(&mut state.pending);
            state.writer.write_all(&pending)?;
            state.writer.flush()?;
        }
        Ok(())
    }
}

impl<W: Write> Write for FrameWriter<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if state.depth != 0 {
            state.pending.extend_from_slice(bytes);
            Ok(bytes.len())
        } else {
            state.writer.write(bytes)
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if state.depth == 0 { state.writer.flush() } else { Ok(()) }
    }
}

pub(crate) struct FrameGuard<W: Write> {
    writer: FrameWriter<W>,
    active: bool,
}

impl<W: Write> FrameGuard<W> {
    pub(crate) fn finish(mut self) -> io::Result<()> {
        self.active = false;
        self.writer.finish_frame()
    }
}

impl<W: Write> Drop for FrameGuard<W> {
    fn drop(&mut self) {
        if self.active {
            // Also release the terminal if the draw closure returns an error.
            let _ = self.writer.finish_frame();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::SynchronizedUpdate;
    use crossterm::{execute, queue, cursor, style};

    #[derive(Default)]
    struct Wire { writes: Vec<Vec<u8>>, flushes: usize }
    impl Write for Wire {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.writes.push(bytes.to_vec());
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> { self.flushes += 1; Ok(()) }
    }

    #[test]
    fn spinner_cursor_and_color_changes_arrive_as_one_complete_frame() {
        let mut writer = FrameWriter::new(Wire::default());
        for spinner in ["⣷", "⣯", "⣟", "⡿"] {
            let frame = writer.begin_frame();
            let before = writer.0.lock().unwrap().writer.writes.len();
            writer.sync_update(|out| {
                execute!(out, cursor::Hide)?;
                queue!(out, cursor::MoveTo(2, 3), style::SetForegroundColor(style::Color::Blue))?;
                out.write_all(spinner.as_bytes())?;
                execute!(out, style::ResetColor, cursor::MoveTo(2, 5), cursor::Show)
            }).unwrap().unwrap();
            assert_eq!(writer.0.lock().unwrap().writer.writes.len(), before);
            frame.finish().unwrap();
            let state = writer.0.lock().unwrap();
            assert_eq!(state.writer.writes.len(), before + 1);
            let wire = String::from_utf8_lossy(state.writer.writes.last().unwrap());
            assert!(wire.starts_with("\x1b[?2026h"));
            assert!(wire.ends_with("\x1b[?2026l"));
            assert!(wire.contains(spinner));
        }
    }

    #[test]
    fn nested_frames_and_error_cleanup_never_flush_a_partial_frame() {
        let mut writer = FrameWriter::new(Wire::default());
        let outer = writer.begin_frame();
        writer.write_all(b"before").unwrap();
        {
            let _inner = writer.begin_frame();
            writer.write_all(b"inner").unwrap();
            writer.flush().unwrap();
        }
        assert!(writer.0.lock().unwrap().writer.writes.is_empty());
        drop(outer);
        assert_eq!(writer.0.lock().unwrap().writer.writes, [b"beforeinner".to_vec()]);
        writer.write_all(b"normal output").unwrap();
        assert_eq!(writer.0.lock().unwrap().writer.writes.len(), 2);
    }
}
