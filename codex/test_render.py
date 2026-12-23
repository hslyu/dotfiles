"""Exercise display math through the TeX and Poppler renderer in an empty cache."""
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from inline import render


FORMULAS = (
    r"""v_{u,w}=\log C_{u,w}
-\frac{\vartheta_1}{\sqrt{t_{u,w}}}
-\frac{\vartheta_2}{\sqrt{C_{u,w}}}
+\color{blue}{\bar b^{(v)}_{u,w}}.""",
    r"""d_{u,w}=-\frac12\log C_{u,w}
+\color{blue}{\bar b^{(d)}_{u,w}}.""",
    r"""\varphi_{u,w,f}=\frac{FC_{u,w,f}}{C_{u,w}}
+\color{blue}{b^{(\varphi)}_{u,w,f}}.""",
)


class MathRendering(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        for mock in (patch.object(render, 'CACHE', Path(directory.name)),
                     patch.object(render, 'CELL', (22, 48)),
                     patch.dict(os.environ, TMUX='', CODEX_INLINE_MATH_THEME='gold')):
            mock.start()
            self.addCleanup(mock.stop)

    def read(self, key):
        with render.pillow().open(render.CACHE / key / 'image.png') as image:
            return image.copy()

    def test_display_and_selection(self):
        for formula in FORMULAS:
            with self.subTest(formula=formula):
                source = '\\[\n' + formula + '\n\\]'
                info = render.prepare('display_math', source, 90, '.')
                image = self.read(info['key'])
                colors = {rgb for _, rgb in image.getcolors(65536)}
                self.assertIn((240, 198, 116), colors)
                self.assertTrue(any(b > r + 100 and b > g + 100 for r, g, b in colors))
                selected = self.read(info['selected_key'])
                plain = render.prepare('display_math', source.replace(r'\color{blue}', ''), 90, '.')
                self.assertEqual(selected, self.read(plain['selected_key']))
                with patch.object(render, 'run', side_effect=AssertionError('expected cache hit')):
                    self.assertEqual(info, render.prepare('display_math', source, 90, '.'))

    def test_preview_and_copy_identity(self):
        body = r'x+\textcolor{red}{y}'
        draft = render.prepare('math', body, 90, '.', draft_cell=(22, 48))
        self.assertTrue(any(r > g + 100 for _, (r, g, b) in draft.getcolors(65536)))
        self.assertFalse(list(render.CACHE.iterdir()))
        bracket = render.prepare('display_math', r'\[' + body + r'\]', 90, '.')
        dollars = render.prepare('display_math', '$$' + body + '$$', 90, '.')
        self.assertNotEqual(bracket['key'], dollars['key'])
        self.assertEqual(self.read(bracket['key']), self.read(dollars['key']))


if __name__ == '__main__':
    unittest.main()
