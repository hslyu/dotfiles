const http = require('node:http');
const fs = require('node:fs');
const net = require('node:net');
const { WebSocketServer, createWebSocketStream } =
  require('node:module').createRequire(process.cwd() + '/package.json')('ws');
const host = '127.0.0.1:17868';
const page = `<!doctype html><meta charset="utf-8"><title>Overleaf · SSH</title>
<style>html,body,#screen{background:#202124;height:100%;width:100%;margin:0;overflow:hidden;color:white}</style>
<div id="screen"></div><script type="module">
import RFB from '/core/rfb.js';
const screen=document.getElementById('screen');
const vnc=new RFB(screen, 'ws://'+location.host+'/view');
vnc.scaleViewport=true;
vnc.addEventListener('connect',()=>{document.title='Connected · Overleaf';vnc.focus()});
vnc.addEventListener('disconnect',()=>{document.title='Disconnected';screen.textContent='Connection closed.'});
</script>`;
const server = http.createServer((req, res) => {
  res.setHeader('Cache-Control', 'no-store');
  res.setHeader('X-Frame-Options', 'DENY');
  res.setHeader('Cross-Origin-Resource-Policy', 'same-origin');
  if (
    req.headers.host !== host ||
    req.method !== 'GET' ||
    (req.headers['sec-fetch-site'] &&
      !['none', 'same-origin'].includes(req.headers['sec-fetch-site']))
  )
    return res.writeHead(403).end();
  if (req.url === '/')
    return res.writeHead(200, { 'Content-Type': 'text/html' }).end(page);
  if (!/^\/(core|vendor)\/[a-zA-Z0-9_\/-]+\.js$/.test(req.url))
    return res.writeHead(404).end();
  fs.readFile('node_modules/@novnc/novnc' + req.url, (err, file) =>
    err
      ? res.writeHead(404).end()
      : res.writeHead(200, { 'Content-Type': 'text/javascript' }).end(file),
  );
});
const ws = new WebSocketServer({ noServer: true, perMessageDeflate: false });
server.on('upgrade', (req, socket, head) => {
  if (
    req.headers.host !== host ||
    req.headers.origin !== 'http://' + host ||
    req.url !== '/view'
  )
    return socket.destroy();
  ws.handleUpgrade(req, socket, head, (client) => {
    const stream = createWebSocketStream(client),
      remote = net.connect(process.argv[2]);
    stream
      .on('error', () => remote.destroy())
      .on('close', () => remote.destroy());
    remote
      .on('error', () => stream.destroy())
      .on('close', () => stream.destroy());
    stream.pipe(remote).pipe(stream);
  });
});
const socketPath = process.cwd() + '/web';
if (fs.existsSync(socketPath)) {
  if (!fs.lstatSync(socketPath).isSocket())
    throw new Error('Unexpected file at ' + socketPath);
  fs.unlinkSync(socketPath);
}
server.listen(socketPath, () => {
  console.log('Open http://127.0.0.1:17868/ in your local browser.');
  console.log(
    'Press Ctrl+C here to disconnect. Chrome will stay open on the server.',
  );
});
for (const signal of ['SIGHUP', 'SIGINT', 'SIGTERM']) {
  process.on(signal, () => {
    for (const client of ws.clients) client.terminate();
    server.close();
    process.exit(0);
  });
}
