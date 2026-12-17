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
TEMPLATE = r'''\documentclass[journal]{IEEEtran}
\usepackage{amsmath,amssymb}
\usepackage[active,tightpage]{preview}
\setlength\PreviewBorder{1pt}
\newcommand{\cfg}{\mathsf{cfg}}
\newcommand{\E}{\mathbb E}
\newcommand{\R}{\mathbb R}
\begin{document}\begin{preview}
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

def prepare(kind, source, cols, cwd):
    cell = tmux_geometry() if os.environ.get('TMUX') else CELL
    if cell is None: raise ValueError('Native tmux Sixel support and valid cell dimensions are required')
    cols = max(24, min(cols, 240))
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
    key=hashlib.sha256(f'v3:{kind}:{cols}:{cell}:{MEDIA_SCALE}:{identity}'.encode()).hexdigest()[:16]
    directory=CACHE/key
    metadata=directory/'media.json'
    if metadata.exists(): return json.loads(metadata.read_text())
    Image = pillow()
    directory.mkdir(parents=True,exist_ok=True)
    if kind in ('math', 'display_math'):
        with tempfile.TemporaryDirectory(prefix='codex-math-') as temporary:
            work=Path(temporary)
            (work/'math.tex').write_text(TEMPLATE % source)
            run(['pdflatex','-no-shell-escape','-interaction=nonstopmode','-halt-on-error','math.tex'],cwd=work,env=dict(os.environ,openin_any='p',openout_any='p'))
            run(['pdftoppm','-singlefile','-r',str(round(180*cell[1]/16*MEDIA_SCALE)),'-png','math.pdf','math'],cwd=work)
            with Image.open(work/'math.png') as original: image=original.convert('RGB')
    else:
        from PIL import ImageOps
        with Image.open(path) as original:
            image=ImageOps.exif_transpose(original).convert('RGBA')
            white=Image.new('RGBA',image.size,'white')
            white.alpha_composite(image)
            image=white.convert('RGB')
        image.thumbnail((max(1,round(image.width*MEDIA_SCALE)),max(1,round(image.height*MEDIA_SCALE))),getattr(Image, 'Resampling', Image).LANCZOS)
    image.thumbnail((cols*cell[0],30*cell[1]),getattr(Image, 'Resampling', Image).LANCZOS)
    actual_cols=max(1,math.ceil(image.width/cell[0]))
    rows=max(1,math.ceil(image.height/cell[1]))
    canvas=Image.new('RGB',(actual_cols*cell[0],rows*cell[1]),'white')
    canvas.paste(image,(0,(canvas.height-image.height)//2))
    canvas.save(directory/'image.png')
    result=dict(key=key,cols=actual_cols,rows=rows,cell=list(cell))
    temporary_meta=directory/f'media.{os.getpid()}.json'
    temporary_meta.write_text(json.dumps(result));temporary_meta.replace(metadata)
    return result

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
    if cols is not None and not 1<=cols<=240: raise ValueError('Invalid image width')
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
    parser.add_argument('mode',choices=['prepare','paint','geometry'])
    parser.add_argument('--key');parser.add_argument('--top',type=int,default=0);parser.add_argument('--rows',type=int,default=1)
    parser.add_argument('--cols',type=int)
    args=parser.parse_args()
    if args.mode=='prepare':
        req=json.load(sys.stdin)
        print(json.dumps(prepare(req['kind'],req['source'],req['cols'],req['cwd'])))
    elif args.mode=='geometry': print(json.dumps(tmux_geometry() if os.environ.get('TMUX') else CELL))
    else: sys.stdout.buffer.write(paint(args.key,args.top,args.rows,bool(os.environ.get('TMUX')),args.cols))

if __name__=='__main__':
    try: main()
    except Exception as error:
        print(f'codex-inline: {type(error).__name__}: {str(error)[:200]}',file=sys.stderr)
        raise SystemExit(1)
