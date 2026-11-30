import importlib.util
import fcntl
import json
import os
import posixpath
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import unittest
from unittest.mock import patch
from PIL import Image

HERE=Path(__file__).resolve().parent
spec=importlib.util.spec_from_file_location('inline_render',HERE/'render.py')
render=importlib.util.module_from_spec(spec);spec.loader.exec_module(render)
spec=importlib.util.spec_from_file_location('inline_manage',HERE.parent/'update.py')
manage=importlib.util.module_from_spec(spec);spec.loader.exec_module(manage)


class ManagerTests(unittest.TestCase):
    def test_launch_uses_the_installed_snapshot_while_source_changes(self):
        with tempfile.TemporaryDirectory() as temporary:
            cache=Path(temporary);binary=cache/'validated-cli';binary.write_text('installed build')
            active=cache/'active/codex-0.166.0';active.parent.mkdir();active.symlink_to(binary)
            with patch.object(manage,'CACHE',cache), patch.object(manage,'HERE',cache/'source-being-edited'), \
                    patch.object(manage,'native_version',return_value='0.166.0'):
                self.assertEqual(manage.prepare('native',cached_only=True),binary)

    def test_cache_checks_do_not_wait_for_active_builder(self):
        with tempfile.TemporaryDirectory() as temporary:
            cache=Path(temporary)
            with patch.object(manage,'CACHE',cache), patch.object(manage,'native_version',return_value='0.166.0'):
                with (cache/'build.lock').open('w') as lock:
                    fcntl.flock(lock,fcntl.LOCK_EX)
                    self.assertIsNone(manage.prepare('native',cached_only=True))
                    destination=cache/'bin'/f'codex-0.166.0-{manage.fingerprint()}'
                    destination.parent.mkdir();destination.write_text('cached executable')
                    self.assertEqual(manage.prepare('native',cached_only=True),destination)


class UpdaterTests(unittest.TestCase):
    def setUp(self):
        temporary=tempfile.TemporaryDirectory(prefix='codex update ')
        self.addCleanup(temporary.cleanup)
        self.root=Path(temporary.name)
        self.prefix=self.root/'custom prefix'
        self.runtime=self.prefix/'share/codex-fallback'
        self.inline=self.prefix/'share/codex-inline'
        self.bin=self.prefix/'bin'
        for path in [self.runtime,self.inline,self.bin]:path.mkdir(parents=True,exist_ok=True)
        self.version=self.root/'version';self.version.write_text('1.2.3')
        self.native=self.prefix/'lib/node_modules/@openai/codex/bin/codex.js'
        self.native.parent.mkdir(parents=True)
        self.native.write_text(f"#!/usr/bin/env python3\nfrom pathlib import Path\nprint('codex-cli '+Path({str(self.version)!r}).read_text())\n")
        self.native.chmod(0o755)
        self.npm=self.root/'npm-native'
        self.npm.write_text(f'''#!/usr/bin/env python3
import json,os,sys
from pathlib import Path
if sys.argv[1:]==['root','-g']:
    print({str(self.prefix/'lib/node_modules')!r});sys.exit(0)
Path({str(self.root/'arguments')!r}).write_text(json.dumps(sys.argv[1:]))
entry=Path({str(self.bin/'codex')!r});entry.unlink(missing_ok=True)
entry.symlink_to({str(self.native)!r})
Path({str(self.version)!r}).write_text('1.2.4')
sys.exit(int(os.environ.get('TEST_NPM_STATUS','0')))
''')
        self.npm.chmod(0o755)
        self.router='// prepareInline\n// existing custom routing settings\n'
        (self.runtime/'codex-fallback.mjs').write_text(self.router)
        (self.bin/'codex-fallback').write_text('#!/bin/sh\necho existing-router\n')
        (self.bin/'codex-fallback').chmod(0o755)
        (self.bin/'codex').symlink_to(self.native)
        (self.runtime/'.native-codex').write_text(str(self.native))
        (self.runtime/'.native-npm').write_text(str(self.npm))
        self.old_npm='#!/bin/sh\nexec node "'+str(self.runtime/'npm-hook.mjs')+'" "$@"\n'
        (self.bin/'npm').write_text(self.old_npm);(self.bin/'npm').chmod(0o755)
        for name in ['npm-hook.mjs','inline-update.mjs','.npm-launcher']:
            (self.runtime/name).write_text('legacy hook')
        for name in ['manage.py','patch.py','inline_media.rs','inline_kitty.rs',
                     'inline_raster.rs','inline_terminal_tests.rs','raster.Cargo.toml']:
            (self.inline/name).write_text('legacy copied source')
        (self.inline/'__pycache__').mkdir()
        (self.inline/'__pycache__/manage.pyc').write_bytes(b'old generated cache')
        self.home=self.root/'home';self.home.mkdir()
        (self.home/'.npmrc').write_text('keep npm configuration\n')
        auth=self.home/'.codex';auth.mkdir()
        (auth/'auth.json').write_text('keep account')
        self.env={**os.environ,'HOME':str(self.home),'XDG_CACHE_HOME':str(self.root/'cache'),
                  'PATH':str(self.bin)+os.pathsep+os.environ['PATH'],'CODEX_FALLBACK_NATIVE':''}

    def update(self,*args,env=None):
        return subprocess.run(['python3',str(HERE.parent/'update.py'),'--prefix',str(self.prefix),
                               '--adopt',str(self.native),'--adopt-fingerprint',manage.fingerprint(),*args],env=env or self.env,
                              text=True,capture_output=True,timeout=15)

    def test_upgrade_migrates_legacy_hook_reuses_cache_and_preserves_router_and_accounts(self):
        result=self.update()
        self.assertEqual(result.returncode,0,result.stderr+result.stdout)
        self.assertEqual(json.loads((self.root/'arguments').read_text()),
                         ['install','--global','@openai/codex@latest','--prefix',str(self.prefix)])
        self.assertEqual((self.runtime/'codex-fallback.mjs').read_text(),self.router)
        self.assertEqual((self.home/'.npmrc').read_text(),'keep npm configuration\n')
        self.assertEqual((self.home/'.codex/auth.json').read_text(),'keep account')
        self.assertEqual((self.bin/'npm').resolve(),self.npm)
        self.assertEqual((self.bin/'codex').resolve(),self.bin/'codex-fallback')
        self.assertEqual({p.name for p in self.inline.iterdir()},{'update.py','render.py'})
        self.assertEqual((self.inline/'render.py').resolve(),HERE/'render.py')
        self.assertEqual((self.bin/'codex-update').resolve(),HERE.parent/'update.py')
        self.assertFalse((self.runtime/'npm-hook.mjs').exists())
        self.assertTrue(list((self.root/'cache/codex-inline/bin').glob('codex-1.2.4-*')))
        self.assertTrue((self.root/'cache/codex-inline/active/codex-1.2.4').is_file())
        # Applying a local patch must not invoke npm again or reinstall routing.
        (self.root/'arguments').unlink()
        result=self.update('--no-upgrade')
        self.assertEqual(result.returncode,0,result.stderr)
        self.assertFalse((self.root/'arguments').exists())

    def test_failed_upgrade_restores_the_launcher_and_returns_npm_status(self):
        result=self.update(env={**self.env,'TEST_NPM_STATUS':'17'})
        self.assertEqual(result.returncode,17,result.stderr)
        self.assertEqual((self.bin/'codex').resolve(),self.bin/'codex-fallback')
        self.assertEqual((self.runtime/'codex-fallback.mjs').read_text(),self.router)
        self.assertFalse((self.root/'cache/codex-inline/bin').exists())

    def test_failed_build_keeps_native_cli_and_router_usable(self):
        wrong=self.root/'wrong-version'
        wrong.write_text('#!/bin/sh\necho codex-cli 0.0.0\n');wrong.chmod(0o755)
        result=self.update('--adopt',str(wrong))
        self.assertEqual(result.returncode,1,result.stderr)
        self.assertIn('Build version differs',result.stderr)
        self.assertEqual((self.bin/'codex').resolve(),self.bin/'codex-fallback')
        self.assertEqual(subprocess.check_output([self.native,'--version'],text=True).strip(),'codex-cli 1.2.4')

    def test_changed_patch_cannot_adopt_a_binary_under_the_wrong_fingerprint(self):
        result=self.update('--adopt-fingerprint','0000000000000000')
        self.assertEqual(result.returncode,1,result.stderr)
        self.assertIn('Patch sources changed',result.stderr)
        self.assertFalse(list((self.root/'cache/codex-inline/bin').glob('codex-*')))

    def test_fresh_install_bootstraps_router_without_changing_shell_files(self):
        (self.runtime/'codex-fallback.mjs').unlink()
        (self.bin/'codex-fallback').unlink()
        # Exercise the real installer while keeping the test offline.
        shutil.copytree(HERE.parent/'fallback/node_modules/ws',self.runtime/'node_modules/ws')
        result=self.update()
        self.assertEqual(result.returncode,0,result.stderr+result.stdout)
        self.assertIn('prepareInline',(self.runtime/'codex-fallback.mjs').read_text())
        self.assertFalse((self.home/'.bashrc').exists())
        self.assertFalse((self.home/'.zshrc').exists())


class RendererTests(unittest.TestCase):
    def setUp(self):
        self.temporary=tempfile.TemporaryDirectory(prefix='codex inline test ')
        self.addCleanup(self.temporary.cleanup)
        self.root=Path(self.temporary.name)
        environment=patch.dict(os.environ,{'TMUX':'','TMUX_PANE':''})
        environment.start();self.addCleanup(environment.stop)
        render.CACHE=self.root/'cache'
        self.image=self.root/'그림 image.png'
        Image.new('RGB',(81,43),(30,130,200)).save(self.image)

    def test_image_paths_cache_invalidation_and_visible_slice(self):
        media=render.prepare('image',self.image.name,40,str(self.root))
        self.assertEqual(media,render.prepare('image',self.image.as_uri(),40,str(self.root)))
        metadata=json.loads((render.CACHE/media['key']/'media.json').read_text())
        self.assertEqual(metadata['cell'],list(render.CELL))
        packet=render.paint(media['key'],1,1,False)
        match=re.search(rb'"1;1;(\d+);(\d+)',packet)
        self.assertEqual(int(match[2]),render.CELL[1])
        with patch.object(render,'tmux_geometry',return_value=render.CELL):
            native=render.paint(media['key'],1,1,True)
        native_size=re.search(rb'"1;1;(\d+);(\d+)',native)
        self.assertEqual(int(native_size[2]),render.CELL[1]//6*6)
        self.assertNotIn(b'tmux;',native)
        Image.new('RGB',(91,40),'red').save(self.image)
        changed=render.prepare('image',self.image.name,40,str(self.root))
        self.assertNotEqual(media['key'],changed['key'])

    def test_reattach_refits_cached_media_and_clips_to_visible_columns(self):
        Image.new('RGB',(900,500),'red').save(self.image)
        with patch.object(render,'CELL',(22,48)):
            media=render.prepare('image',str(self.image),40,str(self.root))
        for cell in [(20,44),(10,22),(22,48)]:
            with patch.object(render,'tmux_geometry',return_value=cell):
                packet=render.paint(media['key'],1,2,True,cols=12)
            match=re.search(rb'"1;1;(\d+);(\d+)',packet)
            self.assertEqual((int(match[1]),int(match[2])),(12*cell[0],2*cell[1]//6*6))
            self.assertTrue(packet.startswith(b'\x1bP0;1;0q'))
            self.assertNotIn(b'tmux;',packet)
        with patch.object(render,'tmux_geometry',return_value=None):
            self.assertEqual(render.paint(media['key'],0,2,True),b'')

    def test_tmux_query_targets_own_pane_and_checks_native_support_and_geometry(self):
        with patch.dict(os.environ,{'TMUX':'/test/socket,1,0','TMUX_PANE':'%42'}):
            for response,expected in [('1|sixel,focus|20|44',(20,44)),
                    ('0|sixel|20|44',None),('1|focus|20|44',None),
                    ('1|sixel|0|0',None),('1|sixel|200|44',None),
                    ('1|sixel|oops|44',None),('',None)]:
                with patch.object(render.subprocess,'run',return_value=subprocess.CompletedProcess([],0,response,'')) as query:
                    self.assertEqual(render.tmux_geometry(),expected)
                    self.assertEqual(query.call_args.args[0][:5],['tmux','display-message','-p','-t','%42'])
            with patch.object(render.subprocess,'run',side_effect=subprocess.TimeoutExpired('tmux',1)):
                self.assertIsNone(render.tmux_geometry())
        with patch.dict(os.environ,{'TMUX_PANE':'invalid'}), patch.object(render.subprocess,'run') as query:
            self.assertIsNone(render.tmux_geometry())
            query.assert_not_called()

    def test_ieee_equation_has_bounded_layout_and_valid_sixel(self):
        media=render.prepare('math',r'\mathcal{L}=\lambda\frac{1}{D}\sum_{d=1}^{D}\log\max(V_{\phi,d},\epsilon)',80,str(self.root))
        self.assertLessEqual(media['cols'],80)
        self.assertTrue(1<=media['rows']<=30)
        with Image.open(render.CACHE/media['key']/'image.png') as image:
            self.assertEqual(image.size,(media['cols']*render.CELL[0],media['rows']*render.CELL[1]))
            self.assertLess(min(image.convert('L').getdata()),100)
        packet=render.paint(media['key'],0,media['rows'],False)
        self.assertTrue(packet.startswith(b'\x1bP0;1;0q'))
        self.assertTrue(packet.endswith(b'\x1b\\'))

    def test_remote_images_and_non_math_file_commands_are_rejected(self):
        for kind,source in [('image','https://example.com/image.png'),('math',r'\input{/etc/passwd}')]:
            with self.assertRaises(ValueError):render.prepare(kind,source,80,str(self.root))


class PatchTests(unittest.TestCase):
    def test_patch_is_atomic_on_incompatible_or_already_patched_source(self):
        source=os.environ.get('CODEX_INLINE_SOURCE')
        if not source:self.skipTest('Set CODEX_INLINE_SOURCE to the upstream checkout')
        names=['lib.rs','custom_terminal.rs','markdown_render.rs','markdown_render/math.rs','tui.rs','tui/test_support.rs','tui/event_stream.rs','terminal_probe.rs','history_cell/patches.rs','../Cargo.toml','../../Cargo.toml','../../arg0/src/lib.rs']
        tree=set(subprocess.check_output(['git','ls-tree','-r','--name-only','HEAD','--','codex-rs/tui/src/app'],cwd=source,text=True).splitlines())
        names += [name for name in ('app/sidebar_document_tests.rs','app/tests.rs','app/tests/key_chords.rs','app/tests/pagination_completion_tests.rs')
                  if 'codex-rs/tui/src/'+name in tree]
        for visibility in ('pub', 'pub(crate)'):
            with self.subTest(visibility=visibility), tempfile.TemporaryDirectory() as temporary:
                self.check_patch_source(source,names,Path(temporary),visibility)

    def check_patch_source(self,source,names,root,visibility):
        tui=root/'codex-rs/tui/src'
        for name in names:
            target=tui/name;target.parent.mkdir(parents=True,exist_ok=True)
            target.write_bytes(subprocess.check_output(['git','show','HEAD:'+posixpath.normpath('codex-rs/tui/src/'+name)],cwd=source))
        original=(tui/'tui.rs').read_text()
        original=re.sub(r'    pub(?:\(crate\))? fn draw_with_resize_reflow\(',
                        f'    {visibility} fn draw_with_resize_reflow(',original)
        (tui/'tui.rs').write_text(original)
        subprocess.run(['python3',str(HERE/'patch.py'),str(root)],check=True)
        patched=(tui/'tui.rs').read_text()
        for name in ('draw','draw_with_resize_reflow','draw_ambient_pet_image'):
            pattern=r'^    pub(?:\(crate\))? fn '+name+r'\(\n.*?^    }\n'
            method=re.search(pattern,patched,re.MULTILINE | re.DOTALL)[0]
            if name=='draw_ambient_pet_image':
                self.assertEqual(method,re.search(pattern,original,re.MULTILINE | re.DOTALL)[0])
            else:
                self.assertLess(method.index('begin_frame()'),method.index('frame_writer.sync_update('))
                self.assertLess(method.index('frame_writer.sync_update('),method.index('output_frame.finish()?'))
                self.assertNotIn('stdout().sync_update(',method)
        expected={name:(tui/name).read_bytes() for name in names}
        second=subprocess.run(['python3',str(HERE/'patch.py'),str(root)],capture_output=True)
        self.assertNotEqual(second.returncode,0)
        self.assertEqual(expected,{name:(tui/name).read_bytes() for name in names})


if __name__=='__main__':unittest.main()
