//! Keep text writes from erasing existing images in the terminal.
use super::DrawCommand;
use crate::inline_media::Placement;
use ratatui::buffer::Buffer;

pub(super) fn protect(
    mut updates: Vec<DrawCommand>,
    media: &[Placement],
    buffer: &Buffer,
    repaint_kitty: bool,
) -> Vec<DrawCommand> {
    // Kitty is placed AFTER the text diff. Preserve the terminal's native
    // clears so wide characters don't join two tiles of the new image.
    if repaint_kitty || media.is_empty() || updates.is_empty() {
        return updates;
    }

    let covered = |x, y| media.iter().any(|p| p.area().contains((x, y).into()));
    let image_row = |y| media.iter().any(|p| (p.area().top()..p.area().bottom()).contains(&y));

    // Most frames just update text (e.g. the spinner). Reuse the input
    // allocation unless an erase-to-end command needs to be split.
    if !updates
        .iter()
        .any(|cmd| matches!(cmd, DrawCommand::ClearToEnd { y, .. } if image_row(*y)))
    {
        updates.retain(|cmd| !matches!(cmd, DrawCommand::Put { x, y, .. } if covered(*x, *y)));
        return updates;
    }

    let mut protected = Vec::with_capacity(updates.len());
    for update in updates {
        match update {
            DrawCommand::Put { x, y, .. } if covered(x, y) => {}
            // tmux 3.6a invalidates every SIXEL on an EL row, even for
            // clears starting to its right. Write only the uncovered cells.
            DrawCommand::ClearToEnd { x, y, .. } if image_row(y) => {
                for col in x..buffer.area.right() {
                    if !covered(col, y) {
                        protected.push(DrawCommand::Put {
                            x: col,
                            y,
                            cell: buffer[(col, y)].clone(),
                        });
                    }
                }
            }
            other => protected.push(other),
        }
    }
    protected
}
