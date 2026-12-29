#!/usr/bin/env python3
"""Prepare local images/IEEE math and encode visible slices for Codex's TUI."""

import argparse
from collections import defaultdict
import hashlib
from itertools import groupby
import json
import math
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile

CACHE = Path(os.environ.get('XDG_CACHE_HOME', str(Path.home() / '.cache'))) / 'codex-inline/render'


def valid_cell(cell):
    return len(cell) == 2 and all(isinstance(value, int) and 4 <= value <= 96 for value in cell)


try:
    CELL = (
        int(os.environ.get('CODEX_INLINE_CELL_WIDTH', 8)),
        int(os.environ.get('CODEX_INLINE_CELL_HEIGHT', 16)),
    )
except ValueError:
    CELL = (8, 16)
if not valid_cell(CELL):
    CELL = (8, 16)


def tmux_geometry():
    # Query the TUI's pane, never the server's most recently active client.
    # Passthrough pixels bypass tmux's cursor, clipping and redraw bookkeeping.
    pane = os.environ.get('TMUX_PANE', '')
    if not re.fullmatch(r'%[0-9]+', pane):
        return None
    fields = '#{sixel_support}|#{client_termfeatures}|#{client_cell_width}|#{client_cell_height}'
    try:
        output = subprocess.check_output(
            ['tmux', 'display-message', '-p', '-t', pane, fields],
            timeout=1, stdin=subprocess.DEVNULL, stderr=subprocess.DEVNULL, text=True,
        )
        support, features, width, height = output.strip().split('|')
        cell = (int(width), int(height))
        if support == '1' and 'sixel' in features.split(',') and valid_cell(cell):
            return cell
    except (OSError, ValueError, subprocess.SubprocessError):
        pass
    return None


MEDIA_SCALE = 0.7
MAX_COLS = 240
SELECTION = ('#f8f8f2', '#282a36')
# Background and ink for display math, based on wezterm/wezterm.lua.
DEFAULT_THEME = 'gold'
MATH_THEMES = {
    'terminal': ('#282c34', '#ffffff'),
    'mint': ('#282c34', '#70c0b1'),
    'gold': ('#282c34', '#f0c674'),
    'lavender': ('#332f40', '#e1c7f5'),
}
# Tight previews use inline math. Use amsmath's tag formatter directly
# because its display-only \tag command rejects this context.
TEMPLATE = r'''\documentclass[journal]{IEEEtran}
\usepackage{amsmath,amssymb}
\IfFileExists{xcolor.sty}{\usepackage{xcolor}}{\usepackage{color}}
\usepackage[active,tightpage]{preview}
\setlength\PreviewBorder{1pt}
\newcommand{\cfg}{\mathsf{cfg}}
\newcommand{\E}{\mathbb E}
\newcommand{\R}{\mathbb R}
\begin{document}\begin{preview}
\makeatletter
\renewcommand{\tag}{\quad\maketag@@}
\makeatother
$\displaystyle %s$
\end{preview}\end{document}
'''


def run(args, **kwargs):
    return subprocess.run(args, check=True, timeout=12, capture_output=True, **kwargs)


def pillow():
    # Geometry queries and cached media do not need the image codecs.
    from PIL import Image

    Image.MAX_IMAGE_PIXELS = 16_000_000
    return Image


def cached_media(key, kind, cols):
    # Both files must survive cache eviction for a drag to work.
    directory = CACHE / key
    try:
        hit = json.loads((directory / 'media.json').read_text())
        if not isinstance(hit, dict) or hit.get('key') != key or not (directory / 'image.png').is_file():
            return None
        if not isinstance(hit.get('cols'), int) or not 0 < hit['cols'] <= cols:
            return None
        if kind != 'image':
            selected = selection_key(key)
            if hit.get('selected_key') != selected:
                return None
            if not all((CACHE / selected / name).is_file() for name in ('image.png', 'media.json')):
                return None
        return hit
    except (OSError, ValueError):
        return None


def math_colors(canvas, ink, background):
    """Map black and paper to the theme, keeping TeX accents visible on dark backgrounds."""
    from PIL import Image, ImageChops, ImageOps

    red, green, blue = canvas.split()
    low = ImageChops.darker(red, ImageChops.darker(green, blue))
    high = ImageChops.lighter(red, ImageChops.lighter(green, blue))
    # White contributes low, black contributes 255-high, and the remaining
    # coverage is colored ink. Selection uses all ink, regardless of hue.
    themed = ImageOps.colorize(high, black=ink, white=background)
    if high == low:
        return themed, low
    chroma = ImageChops.subtract(high, low)
    # Lift saturated colors (especially pure blue) toward white for contrast.
    lift = chroma.point(lambda v: round(v * 0.32))
    channels = []
    for channel in (red, green, blue):
        accent = ImageChops.subtract(channel, low).point(lambda v: round(v * 0.55))
        channels.append(ImageChops.add(accent, lift))
    return ImageChops.add(themed, Image.merge('RGB', channels)), low


def media_token(kind, width, cell, identity):
    return f'v3:{kind}:{width}:{cell}:{MEDIA_SCALE}:{identity}'


def math_token(kind, cols, cell, colors, source):
    background, ink = colors
    return media_token(kind, cols, cell, f'{background}:{ink}:{SELECTION}:{source}')


def digest(token):
    return hashlib.sha256(token.encode()).hexdigest()[:16]


def selection_key(key):
    return digest(f'selected:{key}')


def fit_canvas(image, cols, cell, *, draft=False):
    """Fit the raster inside whole terminal cells, centering the vertical padding."""
    Image = pillow()
    width, height = cell
    image.thumbnail(
        (cols * width, (6 if draft else 30) * height), getattr(Image, 'Resampling', Image).LANCZOS
    )
    size = (math.ceil(image.width / width) * width, math.ceil(image.height / height) * height)
    canvas = Image.new(image.mode, size, 'white')
    canvas.paste(image, (0, (canvas.height - image.height) // 2))
    return canvas


def metadata(key, canvas, cell):
    return dict(key=key, cols=canvas.width // cell[0], rows=canvas.height // cell[1], cell=list(cell))


def prepare_image(source, cwd, cols, cell):
    if source.startswith('file://'):
        from urllib.parse import unquote, urlsplit

        url = urlsplit(source)
        if url.netloc not in ('', 'localhost'):
            raise ValueError('Only local images are supported')
        source = unquote(url.path)
    elif re.match(r'^[a-zA-Z][a-zA-Z0-9+.-]*:', source):
        raise ValueError('Only local images are supported')
    path = Path(source).expanduser()
    path = (path if path.is_absolute() else Path(cwd) / path).resolve(strict=True)
    stat = path.stat()
    if not path.is_file() or stat.st_size > 32_000_000:
        raise ValueError('Image must be a regular file smaller than 32 MB')
    identity = f'{path}:{stat.st_mtime_ns}:{stat.st_size}'
    key = digest(media_token('image', cols, cell, identity))
    if hit := cached_media(key, 'image', cols):
        return hit
    Image = pillow()
    from PIL import ImageOps

    with Image.open(path) as original:
        image = ImageOps.exif_transpose(original).convert('RGBA')
        white = Image.new('RGBA', image.size, 'white')
        white.alpha_composite(image)
        image = white.convert('RGB')
    image.thumbnail(
        (max(1, round(image.width * MEDIA_SCALE)), max(1, round(image.height * MEDIA_SCALE))),
        getattr(Image, 'Resampling', Image).LANCZOS,
    )
    canvas = fit_canvas(image, cols, cell)
    return save_media(canvas, metadata(key, canvas, cell))


def render_tex(source, cell):
    Image = pillow()
    with tempfile.TemporaryDirectory(prefix='codex-math-') as temporary:
        work = Path(temporary)
        (work / 'math.tex').write_text(TEMPLATE % source)
        run(
            ['pdflatex', '-no-shell-escape', '-interaction=nonstopmode', '-halt-on-error', 'math.tex'],
            cwd=work,
            env=dict(os.environ, openin_any='p', openout_any='p'),
        )
        dpi = str(round(180 * cell[1] / 16 * MEDIA_SCALE))
        run(['pdftoppm', '-singlefile', '-r', dpi, '-png', 'math.pdf', 'math'], cwd=work)
        with Image.open(work / 'math.png') as original:
            return original.convert('RGB')


def prepare(kind, source, cols, cwd, *, draft_cell=None, cell=None):
    draft = draft_cell is not None
    if draft:
        if kind != 'math' or not valid_cell(draft_cell):
            raise ValueError('Invalid formula preview')
        cell = draft_cell
    elif cell is None:
        cell = tmux_geometry() if os.environ.get('TMUX') else CELL
    if cell is None or not valid_cell(cell):
        raise ValueError('Native tmux Sixel support and valid cell dimensions are required')
    cell = tuple(cell)
    cols = max(1 if draft else 24, min(cols, MAX_COLS))
    # Hash the complete display so $$x$$ and \[x\] keep distinct copy text.
    identity = source
    if kind == 'display_math':
        if (source[:2], source[-2:]) not in (('$$', '$$'), (r'\[', r'\]')):
            raise ValueError('Expected display math delimiters')
        source = source[2:-2]
    if len(source.encode()) > 8192:
        raise ValueError('Media source is too long')
    if kind not in ('math', 'display_math', 'image'):
        raise ValueError('Unknown media kind')
    if kind == 'image':
        return prepare_image(source, cwd, cols, cell)

    if re.search(
        r'\\(?:input|include|write|read|openin|openout|catcode|csname|def|let|loop|special|usepackage|documentclass|pdf\w*)\b',
        source,
    ):
        raise ValueError('Only mathematical LaTeX is supported')
    theme = os.environ.get('CODEX_INLINE_MATH_THEME', '').strip().lower()
    background, ink = MATH_THEMES.get(theme, MATH_THEMES[DEFAULT_THEME])
    if draft:
        canvas = fit_canvas(render_tex(source, cell), cols, cell, draft=True)
        return math_colors(canvas, ink, background)[0]

    # Reuse full-size formulas in wider panes. Keep shrunken copies separate.
    key = digest(math_token(kind, cols, cell, (background, ink), identity))
    full_key = digest(math_token(kind, MAX_COLS, cell, (background, ink), identity))
    for candidate in dict.fromkeys((full_key, key)):
        if hit := cached_media(candidate, kind, cols):
            return hit

    image = render_tex(source, cell)
    if image.width <= cols * cell[0]:
        key = full_key
    canvas, mask = math_colors(fit_canvas(image, cols, cell), ink, background)

    # Publish the selected variant first so a cache hit always supports dragging.
    from PIL import ImageOps

    result = metadata(key, canvas, cell)
    selected_key = selection_key(key)
    selected = ImageOps.colorize(mask, black=SELECTION[1], white=SELECTION[0])
    save_media(selected, dict(result, key=selected_key))
    result['selected_key'] = selected_key
    return save_media(canvas, result)


def save_media(canvas, result):
    directory = CACHE / result['key']
    directory.mkdir(parents=True, exist_ok=True)
    temporary = directory / f'image.{os.getpid()}.png'
    canvas.save(temporary)
    temporary.replace(directory / 'image.png')
    temporary_meta = directory / f'media.{os.getpid()}.json'
    temporary_meta.write_text(json.dumps(result))
    temporary_meta.replace(directory / 'media.json')
    return result


def encode_sixel(image):
    # Emit the exact raster dimensions; terminal cell estimates in external
    # converters can distort the equation or overlap adjacent transcript rows.
    indexed = image.convert('RGB').quantize(colors=64)
    palette = indexed.getpalette()
    width, height = indexed.size
    output = [f'\x1bP0;1;0q"1;1;{width};{height}']
    for _, color in indexed.getcolors() or []:
        rgb = palette[3 * color : 3 * color + 3]
        output.append(f'#{color};2;' + ';'.join(str(round(channel * 100 / 255)) for channel in rgb))
    for y in range(0, height, 6):
        if y:
            output.append('-')
        masks = defaultdict(lambda: bytearray(width))
        rows = min(6, height - y)
        band = indexed.crop((0, y, width, y + rows)).tobytes()
        for dy in range(rows):
            start = dy * width
            bit = 1 << dy
            for x, color in enumerate(band[start : start + width]):
                masks[color][x] |= bit
        for index, (color, mask) in enumerate(masks.items()):
            if index:
                output.append('$')
            output.append(f'#{color}')
            for value, run in groupby(mask.rstrip(b'\0')):
                count = len(bytes(run))
                char = chr(63 + value)
                output.append(f'!{count}{char}' if count > 3 else char * count)
    output.append('\x1b\\')
    return ''.join(output).encode('ascii')


def paint(key, top, rows, tmux, cols=None):
    if not re.fullmatch(r'[a-f0-9]{16}', key):
        raise ValueError('Invalid media key')
    if not 0 <= top < 30 or not 1 <= rows <= 30:
        raise ValueError('Invalid image slice')
    if cols is not None and not 1 <= cols <= MAX_COLS:
        raise ValueError('Invalid image width')
    directory = CACHE / key
    metadata = json.loads((directory / 'media.json').read_text())
    source_cell = metadata.get('cell', [8, 16])
    cell = tmux_geometry() if tmux else source_cell
    if cell is None:
        return b''
    cols = min(cols if cols is not None else metadata['cols'], metadata['cols'])
    # Refit old transcript media to the current client's cells after SSH attach,
    # font zoom or DPI changes. Crop to the visible columns before encoding.
    packet = directory / f'sixel-v3-{int(tmux)}-{top}-{rows}-{cols}-{cell[0]}-{cell[1]}.bin'
    if packet.exists():
        return packet.read_bytes()

    Image = pillow()
    with Image.open(directory / 'image.png') as image:
        start = top * source_cell[1]
        bottom = min(image.height, start + rows * source_cell[1])
        if bottom <= start:
            return b''
        crop = image.crop((0, start, image.width, bottom))
        height = crop.height * cell[1] // source_cell[1]
        size = (metadata['cols'] * cell[0], height)
        if crop.size != size:
            crop = crop.resize(size, getattr(Image, 'Resampling', Image).LANCZOS)
        if tmux:
            # tmux expands each band to six pixels. A partial band could
            # reserve an extra text row and erase the following paragraph.
            height -= height % 6
            if not height:
                return b''
        if crop.size != (cols * cell[0], height):
            crop = crop.crop((0, 0, cols * cell[0], height))
        data = encode_sixel(crop)
    temporary = directory / f'packet.{os.getpid()}.bin'
    temporary.write_bytes(data)
    temporary.replace(packet)
    return data


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('mode', choices=['prepare', 'paint', 'geometry', 'draft'])
    parser.add_argument('--key')
    parser.add_argument('--top', type=int, default=0)
    parser.add_argument('--rows', type=int, default=1)
    parser.add_argument('--cols', type=int)
    args = parser.parse_args()
    if args.mode == 'draft':
        req = json.load(sys.stdin)
        preview = prepare('math', req['source'], req['cols'], '.', draft_cell=req['cell'])
        preview.save(sys.stdout.buffer, format='PNG')
    elif args.mode == 'prepare':
        req = json.load(sys.stdin)
        media = prepare(req['kind'], req['source'], req['cols'], req.get('cwd', '.'), cell=req.get('cell'))
        print(json.dumps(media))
    elif args.mode == 'geometry':
        print(json.dumps(tmux_geometry() if os.environ.get('TMUX') else CELL))
    else:
        sys.stdout.buffer.write(paint(args.key, args.top, args.rows, bool(os.environ.get('TMUX')), args.cols))


if __name__ == '__main__':
    try:
        main()
    except Exception as error:
        print(f'codex-inline: {type(error).__name__}: {str(error)[:200]}', file=sys.stderr)
        raise SystemExit(1)
