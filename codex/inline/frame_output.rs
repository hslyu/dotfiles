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
            let State { writer, pending, .. } = &mut *state;
            let result = writer.write_all(pending);
            pending.clear();
            if pending.capacity() > 128 * 1024 {
                *pending = Vec::new();
            }
            result?;
            writer.flush()?;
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
