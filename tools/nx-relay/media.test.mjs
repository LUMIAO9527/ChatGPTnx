import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { createHash } from 'node:crypto';
import { mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { createInterface } from 'node:readline';
import { once } from 'node:events';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';
import WebSocket from 'ws';

test('relay forwards a 1.5 MiB fragmented frame without holding up control', { timeout: 15000 }, async t => {
  const root = await mkdtemp(join(tmpdir(), 'nx-media-test-'));
  const origin = 'https://fixture.invalid';
  const host = Buffer.alloc(16, 1).toString('base64url');
  const slot = Buffer.alloc(16, 2).toString('base64url');
  const secret = Buffer.alloc(32, 3);
  const hosts = join(root, 'hosts.json');
  await writeFile(hosts, JSON.stringify({ [host]: createHash('sha256').update(secret).digest('base64url') }));
  const child = spawn(process.execPath, [fileURLToPath(new URL('./server.mjs', import.meta.url))], {
    env: { ...process.env, NX_HOSTS: hosts, NX_ORIGIN: origin, NX_PORT: '0', NX_BIND: '127.0.0.1', NX_PUBLIC: root },
    stdio: ['ignore', 'pipe', 'inherit'],
  });
  const sockets = [];
  t.after(async () => {
    for (const socket of sockets) socket.terminate();
    if (child.exitCode === null) {
      const exited = once(child, 'exit');
      child.kill();
      await exited;
    }
    await rm(root, { recursive: true, force: true });
  });
  const lines = createInterface({ input: child.stdout });
  const [line] = await once(lines, 'line');
  const port = /port (\d+)/.exec(line)[1];
  async function connect(path, protocol, headers) {
    const socket = new WebSocket(`ws://127.0.0.1:${port}${path}`, protocol, {
      headers: { Host: 'fixture.invalid', ...headers },
    });
    sockets.push(socket);
    const inbox = [];
    let waiter;
    socket.on('message', data => {
      if (waiter) { const resolve = waiter; waiter = undefined; resolve(data); }
      else inbox.push(data);
    });
    await once(socket, 'open');
    return { socket, send: data => socket.send(data, { binary: true }),
      receive: () => inbox.length ? Promise.resolve(inbox.shift()) : new Promise(resolve => { waiter = resolve; }) };
  }
  const relayHost = await connect('/_relay/host', 'nx.relay.v1');
  const record = (...args) => relayHost.send(JSON.stringify(args));
  const read = async () => JSON.parse(await relayHost.receive());
  record('auth', host, secret.toString('base64url'));
  assert.equal((await read())[0], 'ready');
  record('bind', slot, 60);
  assert.equal((await read())[0], 'bound');
  const base = `/h/${host}/${slot}/v2/`;
  const headers = { Origin: origin, Cookie: `__Host-nx_${host}=${Buffer.alloc(71, 4).toString('base64url')}` };
  const control = await connect(base + 'control', undefined, headers);
  const [, id] = await read();
  const context = Buffer.alloc(16, 5);
  record('data', id, context.toString('base64url'));
  assert.deepEqual(await control.receive(), context);
  const phone = await connect(base + 'frames', undefined, headers);
  const [, , , , , attachment] = await read();
  const desktop = await connect('/_relay/frames', 'nx.relay.v1');
  desktop.send(JSON.stringify(['attach', attachment]));
  desktop.send(context);
  assert.deepEqual(await phone.receive(), context);

  const chunks = [];
  const budget = 1536 * 1024, chunkBytes = 48 * 1024;
  for (let offset = 0; offset < budget; offset += chunkBytes) {
    const chunk = Buffer.alloc(Math.min(chunkBytes, budget - offset) + 50, chunks.length);
    chunks.push(chunk);
    desktop.send(chunk);
  }
  control.send(Buffer.from('input'));
  assert.deepEqual(await read(), ['data', id, Buffer.from('input').toString('base64url')]);
  for (const chunk of chunks) assert.deepEqual(await phone.receive(), chunk);
  assert.equal(phone.socket.readyState, WebSocket.OPEN);

  const closed = once(desktop.socket, 'close');
  desktop.send(Buffer.alloc(262145));
  await closed;
  assert.equal(control.socket.readyState, WebSocket.OPEN);
});
