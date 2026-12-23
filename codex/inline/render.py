#!/usr/bin/env python3
"""Prepare local images/IEEE math and encode visible slices for Codex's TUI."""
import argparse
import hashlib
import json
import math
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile

CACHE = Path(os.environ.get('XDG_CACHE_HOME', str(Path.home()/'.cache')))/'codex-inline/render'
def valid_cell(cell):
    return len(cell) == 2 and all(isinstance(value, int) and 4 <= value <= 96 for value in cell)

try:
    CELL = (int(os.environ.get('CODEX_INLINE_CELL_WIDTH', 8)), int(os.environ.get('CODEX_INLINE_CELL_HEIGHT', 16)))
except ValueError:
    CELL = (8, 16)
if not valid_cell(CELL): CELL = (8, 16)


def tmux_geometry():
    # Query the TUI's pane, never the server's most recently active client.
    # Passthrough pixels bypass tmux's cursor, clipping and redraw bookkeeping.
    pane = os.environ.get('TMUX_PANE', '')
    if not re.fullmatch(r'%[0-9]+', pane): return None
    try:
        result = subprocess.run(['tmux', 'display-message', '-p', '-t', pane,
            '#{sixel_support}|#{client_termfeatures}|#{client_cell_width}|#{client_cell_height}'],
            check=True, timeout=1, capture_output=True, text=True)
        support, features, width, height = result.stdout.strip().split('|')
        cell = (int(width), int(height))
        if support == '1' and 'sixel' in features.split(',') and valid_cell(cell): return cell
    except (OSError, ValueError, subprocess.SubprocessError):
        pass
    return None

MEDIA_SCALE = 0.7
MAX_COLS = 240
# Background and ink for display math, based on wezterm/wezterm.lua.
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
    return subprocess.run(args, check=True, timeout=12, stdout=subprocess.PIPE, stderr=subprocess.PIPE, **kwargs)

def pillow():
    # Geometry queries and cached media do not need the image codecs.
    from PIL import Image
    Image.MAX_IMAGE_PIXELS = 16_000_000
    return Image

def cached_media(key, kind, cols):
    # Both files must survive cache eviction for a drag to work.
    directory = CACHE/key
    try:
        hit = json.loads((directory/'media.json').read_text())
        if not isinstance(hit, dict) or hit.get('key') != key or not (directory/'image.png').is_file():
            return None
        if not isinstance(hit.get('cols'), int) or not 0 < hit['cols'] <= cols:
            return None
        if kind != 'image':
            selected = hashlib.sha256(f'selected:{key}'.encode()).hexdigest()[:16]
            if hit.get('selected_key') != selected:
                return None
            if not all((CACHE/selected/name).is_file() for name in ('image.png', 'media.json')):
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


def prepare(kind, source, cols, cwd, *, draft_cell=None):
    draft = draft_cell is not None
    if draft and (kind != 'math' or not valid_cell(draft_cell)):
        raise ValueError('Invalid formula preview')
    cell = draft_cell if draft else (tmux_geometry() if os.environ.get('TMUX') else CELL)
    if cell is None: raise ValueError('Native tmux Sixel support and valid cell dimensions are required')
    cols = max(1 if draft else 24, min(cols, MAX_COLS))
    # Hash the complete display so $$x$$ and \[x\] keep distinct copy text.
    identity = source
    if kind == 'display_math':
        if (source[:2], source[-2:]) not in (('$$', '$$'), (r'\[', r'\]')):
            raise ValueError('Expected display math delimiters')
        source = source[2:-2]
    if len(source.encode()) > 8192:
        raise ValueError('Media source is too long')
    if kind not in ('math', 'display_math', 'image'): raise ValueError('Unknown media kind')
    if kind == 'image':
        if source.startswith('file://'):
            from urllib.parse import unquote, urlsplit
            url=urlsplit(source)
            if url.netloc not in ('', 'localhost'): raise ValueError('Only local images are supported')
            source=unquote(url.path)
        elif re.match(r'^[a-zA-Z][a-zA-Z0-9+.-]*:',source):
            raise ValueError('Only local images are supported')
        path=Path(source).expanduser()
        if not path.is_absolute(): path=Path(cwd)/path
        path=path.resolve(strict=True)
        stat=path.stat()
        if not path.is_file() or stat.st_size>32_000_000: raise ValueError('Image must be a regular file smaller than 32 MB')
        identity=f'{path}:{stat.st_mtime_ns}:{stat.st_size}'
    else:
        if re.search(r'\\(?:input|include|write|read|openin|openout|catcode|csname|def|let|loop|special|usepackage|documentclass|pdf\w*)\b',source):
            raise ValueError('Only mathematical LaTeX is supported')
        theme = os.environ.get('CODEX_INLINE_MATH_THEME', '').strip().lower()
        background, ink = MATH_THEMES.get(theme, MATH_THEMES['gold'])
        if not draft:
            selection = ('#f8f8f2', '#282a36')
            identity = f'{background}:{ink}:{selection}:{identity}'
    if not draft:
        def media_key(width):
            return hashlib.sha256(f'v3:{kind}:{width}:{cell}:{MEDIA_SCALE}:{identity}'.encode()).hexdigest()[:16]

        # A formula that fits at full size is identical in every wider pane.
        # Keep scaled-down copies separate so they never replace the original.
        key = media_key(cols)
        full_key = media_key(MAX_COLS) if kind != 'image' and cols < MAX_COLS else key
        if full_key != key:
            hit = cached_media(full_key, kind, cols)
            if hit is not None:
                return hit
        hit = cached_media(key, kind, cols)
        if hit is not None:
            return hit
    Image = pillow()
    if kind in ('math', 'display_math'):
        with tempfile.TemporaryDirectory(prefix='codex-math-') as temporary:
            work=Path(temporary)
            (work/'math.tex').write_text(TEMPLATE % source)
            run(['pdflatex','-no-shell-escape','-interaction=nonstopmode','-halt-on-error','math.tex'],cwd=work,env=dict(os.environ,openin_any='p',openout_any='p'))
            run(['pdftoppm','-singlefile','-r',str(round(180*cell[1]/16*MEDIA_SCALE)),'-png','math.pdf','math'],cwd=work)
            from PIL import ImageOps
            with Image.open(work/'math.png') as original:
                image = original.convert('RGB')
            if not draft and image.width <= cols * cell[0]:
                key = full_key
    else:
        from PIL import ImageOps
        with Image.open(path) as original:
            image=ImageOps.exif_transpose(original).convert('RGBA')
            white=Image.new('RGBA',image.size,'white')
            white.alpha_composite(image)
            image=white.convert('RGB')
        image.thumbnail((max(1,round(image.width*MEDIA_SCALE)),max(1,round(image.height*MEDIA_SCALE))),getattr(Image, 'Resampling', Image).LANCZOS)
    image.thumbnail((cols*cell[0],(6 if draft else 30)*cell[1]),getattr(Image, 'Resampling', Image).LANCZOS)
    actual_cols=max(1,math.ceil(image.width/cell[0]))
    rows=max(1,math.ceil(image.height/cell[1]))
    canvas = Image.new(image.mode, (actual_cols*cell[0], rows*cell[1]), 'white')
    canvas.paste(image, (0, (canvas.height-image.height)//2))
    if kind != 'image':
        canvas, mask = math_colors(canvas, ink, background)
        if draft:
            return canvas
    result = dict(key=key, cols=actual_cols, rows=rows, cell=list(cell))
    if kind != 'image':
        # Both painters can swap cached images during a drag without running TeX.
        selected_key = hashlib.sha256(f'selected:{key}'.encode()).hexdigest()[:16]
        selected = ImageOps.colorize(mask, black=selection[1], white=selection[0])
        save_media(selected, dict(result, key=selected_key))
        result['selected_key'] = selected_key
    save_media(canvas, result)
    return result

def save_media(canvas, result):
    directory = CACHE/result['key']
    directory.mkdir(parents=True, exist_ok=True)
    temporary = directory/f'image.{os.getpid()}.png'
    canvas.save(temporary)
    temporary.replace(directory/'image.png')
    temporary_meta = directory/f'media.{os.getpid()}.json'
    temporary_meta.write_text(json.dumps(result))
    temporary_meta.replace(directory/'media.json')

def encode_sixel(image):
    # Emit the exact raster dimensions; terminal cell estimates in external
    # converters can distort the equation or overlap adjacent transcript rows.
    indexed=image.convert('RGB').quantize(colors=64)
    palette=indexed.getpalette()
    width,height=indexed.size
    pixels=indexed.load()
    output=[f'\x1bP0;1;0q"1;1;{width};{height}']
    colors=indexed.getcolors() or []
    for _,color in colors:
        rgb=palette[3*color:3*color+3]
        output.append(f'#{color};2;'+ ';'.join(str(round(channel*100/255)) for channel in rgb))
    for y in range(0,height,6):
        if y: output.append('-')
        masks={}
        for dy in range(min(6,height-y)):
            for x in range(width):
                color=pixels[x,y+dy]
                if color not in masks: masks[color]=bytearray(width)
                masks[color][x] |= 1<<dy
        for index,(color,mask) in enumerate(masks.items()):
            if index: output.append('$')
            output.append(f'#{color}')
            end=len(mask)
            while end and mask[end-1]==0: end-=1
            x=0
            while x<end:
                value=mask[x]; count=1
                while x+count<end and mask[x+count]==value: count+=1
                char=chr(63+value)
                output.append(f'!{count}{char}' if count>3 else char*count)
                x+=count
    output.append('\x1b\\')
    return ''.join(output).encode('ascii')

def paint(key,top,rows,tmux,cols=None):
    if not re.fullmatch(r'[a-f0-9]{16}',key): raise ValueError('Invalid media key')
    if not 0<=top<30 or not 1<=rows<=30: raise ValueError('Invalid image slice')
    if cols is not None and not 1<=cols<=MAX_COLS: raise ValueError('Invalid image width')
    directory=CACHE/key
    metadata=json.loads((directory/'media.json').read_text())
    source_cell=metadata.get('cell',[8,16])
    cell=tmux_geometry() if tmux else source_cell
    if cell is None: return b''
    cols=min(cols if cols is not None else metadata['cols'],metadata['cols'])
    # Refit old transcript media to the current client's cells after SSH attach,
    # font zoom or DPI changes. Crop to the visible columns before encoding.
    packet=directory/f'sixel-v3-{int(tmux)}-{top}-{rows}-{cols}-{cell[0]}-{cell[1]}.bin'
    if not packet.exists():
        Image = pillow()
        with Image.open(directory/'image.png') as image:
            bottom=min(image.height,(top+rows)*source_cell[1])
            if bottom<=top*source_cell[1]: return b''
            crop=image.crop((0,top*source_cell[1],image.width,bottom))
            height=(bottom-top*source_cell[1])*cell[1]//source_cell[1]
            crop=crop.resize((metadata['cols']*cell[0],height),getattr(Image,'Resampling',Image).LANCZOS)
            if tmux:
                # tmux expands every SIXEL band to six pixels, even when the
                # raster header declares fewer. A partial final band can reserve
                # an extra text row and erase the following paragraph.
                height -= height % 6
                if height == 0: return b''
            crop=crop.crop((0,0,cols*cell[0],height))
            data=encode_sixel(crop)
        temporary=directory/f'packet.{os.getpid()}.bin';temporary.write_bytes(data);temporary.replace(packet)
        return data
    # Native Sixel lets tmux retain and position graphics with their pane.
    # Cursor save/move/restore is emitted by the Rust painter in the same stream.
    return packet.read_bytes()

def main():
    parser=argparse.ArgumentParser()
    parser.add_argument('mode',choices=['prepare','paint','geometry','draft'])
    parser.add_argument('--key');parser.add_argument('--top',type=int,default=0);parser.add_argument('--rows',type=int,default=1)
    parser.add_argument('--cols',type=int)
    args=parser.parse_args()
    if args.mode=='draft':
        req = json.load(sys.stdin)
        preview = prepare('math', req['source'], req['cols'], '.', draft_cell=req['cell'])
        preview.save(sys.stdout.buffer, format='PNG')
    elif args.mode=='prepare':
        req=json.load(sys.stdin)
        print(json.dumps(prepare(req['kind'],req['source'],req['cols'],req['cwd'])))
    elif args.mode=='geometry': print(json.dumps(tmux_geometry() if os.environ.get('TMUX') else CELL))
    else: sys.stdout.buffer.write(paint(args.key,args.top,args.rows,bool(os.environ.get('TMUX')),args.cols))

if __name__=='__main__':
    try: main()
    except Exception as error:
        print(f'codex-inline: {type(error).__name__}: {str(error)[:200]}',file=sys.stderr)
        raise SystemExit(1)
