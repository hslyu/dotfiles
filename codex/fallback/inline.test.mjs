import assert from 'node:assert/strict';
import test from 'node:test';
import { existsSync, mkdtempSync, mkdirSync, rmSync, writeFileSync, readFileSync, copyFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { spawnSync } from 'node:child_process';

const source=dirname(fileURLToPath(import.meta.url));
test('opening a session neither waits for nor starts an inline build',t=>{
  const prefix=mkdtempSync(join(tmpdir(),'inline startup '));
  t.after(()=>rmSync(prefix,{recursive:true,force:true}));
  const runtime=join(prefix,'share/codex-fallback');
  const inline=join(prefix,'share/codex-inline');
  mkdirSync(runtime,{recursive:true});mkdirSync(inline,{recursive:true});
  copyFileSync(join(source,'inline.mjs'),join(runtime,'inline.mjs'));
  const started = join(prefix,'build-started');
  writeFileSync(join(inline,'update.py'),`import sys,time\nfrom pathlib import Path\nif '--cached-only' in sys.argv: sys.exit(2)\nPath(${JSON.stringify(started)}).touch()\ntime.sleep(30)\n`);
  const result=spawnSync('node',['--input-type=module','-e',`
    import {prepareInline} from ${JSON.stringify('file://'+join(runtime,'inline.mjs'))};
    const result=prepareInline('/native/codex',{env:{...process.env,CODEX_INLINE_MEDIA:'1'}});
    console.log(result.executable);
  `],{encoding:'utf8',timeout:3000});
  assert.equal(result.status,0,result.stderr);
  assert.equal(result.stdout.trim(),'/native/codex');
  assert.equal(existsSync(started),false);
});

test('tmux inline startup requires native Sixel and targets the calling pane',t=>{
  const prefix=mkdtempSync(join(tmpdir(),'inline tmux '));
  t.after(()=>rmSync(prefix,{recursive:true,force:true}));
  const runtime=join(prefix,'share/codex-fallback');
  const inline=join(prefix,'share/codex-inline');
  const bin=join(prefix,'bin');
  for(const path of [runtime,inline,bin]) mkdirSync(path,{recursive:true});
  copyFileSync(join(source,'inline.mjs'),join(runtime,'inline.mjs'));
  const native=join(prefix,'native');writeFileSync(native,'fixture');
  writeFileSync(join(inline,'update.py'),`print(${JSON.stringify(native)})\n`);
  const argumentsFile=join(prefix,'tmux-arguments');
  writeFileSync(join(bin,'tmux'),`#!/usr/bin/env node\nimport {writeFileSync} from 'node:fs';\nwriteFileSync(${JSON.stringify(argumentsFile)},JSON.stringify(process.argv.slice(2)));\nconsole.log(process.env.TEST_TMUX_RESPONSE);\n`,{mode:0o755});
  for(const [response,enabled] of [['1|sixel,focus|20|44',true],['0|sixel|20|44',false],
      ['1|focus|20|44',false],['1|sixel|0|0',false],['1|sixel|999|44',false],['garbled',false]]) {
    const result=spawnSync('node',['--input-type=module','-e',`
      import {prepareInline} from ${JSON.stringify('file://'+join(runtime,'inline.mjs'))};
      console.log(JSON.stringify(prepareInline(${JSON.stringify(native)}).env));
    `],{encoding:'utf8',env:{...process.env,PATH:bin+':'+process.env.PATH,
      TMUX:'/test/socket,1,0',TMUX_PANE:'%42',CODEX_INLINE_MEDIA:'1',TEST_TMUX_RESPONSE:response}});
    assert.equal(result.status,0,result.stderr);
    const env=JSON.parse(result.stdout);
    assert.equal(env.CODEX_INLINE_MEDIA,enabled?'1':'0',response);
    if(enabled) { assert.equal(env.CODEX_INLINE_CELL_WIDTH,'20');assert.equal(env.CODEX_INLINE_CELL_HEIGHT,'44'); }
    assert.deepEqual(JSON.parse(readFileSync(argumentsFile,'utf8')).slice(0,4),['display-message','-p','-t','%42']);
  }
});
