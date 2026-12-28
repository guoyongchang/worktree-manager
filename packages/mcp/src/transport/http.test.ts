import { test } from 'node:test';
import assert from 'node:assert/strict';
import http from 'node:http';
import { HttpTransport, discoverHttpPort } from './http.js';

test('HttpTransport sends X-Mcp-Token header on requests and structured intent to requestConfirm', async (t) => {
  const seen: Array<{ url: string; token: string | undefined; body: unknown }> = [];
  const server = http.createServer((req, res) => {
    const chunks: Buffer[] = [];
    req.on('data', (chunk) => chunks.push(chunk));
    req.on('end', () => {
      const raw = Buffer.concat(chunks).toString('utf-8');
      const body = raw ? JSON.parse(raw) : null;
      const tokenHeader = req.headers['x-mcp-token'];
      const token = Array.isArray(tokenHeader) ? tokenHeader[0] : tokenHeader;
      seen.push({ url: req.url ?? '', token, body });

      if (token !== 'unit-test-token') {
        res.statusCode = 401;
        res.end('Unauthorized');
        return;
      }

      res.setHeader('Content-Type', 'application/json');
      if (req.url === '/api/mcp/config') {
        res.end(JSON.stringify({ http_port: (server.address() as { port: number }).port }));
      } else if (req.url === '/api/mcp/request_confirm') {
        res.end(JSON.stringify({ approval_token: 'grant-123' }));
      } else {
        res.end(JSON.stringify({ ok: true }));
      }
    });
  });

  try {
    await new Promise<void>((resolve, reject) => {
      server.once('error', reject);
      server.listen(0, '127.0.0.1', () => resolve());
    });
  } catch (err) {
    // Sandbox environments may forbid local TCP binds.
    t.skip(`local TCP listen unavailable: ${(err as Error).message}`);
    return;
  }

  try {
    const { port } = server.address() as { port: number };
    const discovered = await discoverHttpPort(port, 'unit-test-token');
    assert.equal(discovered, port);

    const transport = new HttpTransport(port, 'unit-test-token');
    assert.equal(await transport.isAvailable(), true);
    const approval = await transport.requestConfirm({
      intent: 'commit_and_push',
      project_path: '/ws/api',
      message: 'feat: test token',
    });
    assert.equal(approval, 'grant-123');

    assert.equal(seen.length, 3);
    for (const entry of seen) {
      assert.equal(entry.token, 'unit-test-token');
    }
    assert.equal(seen[0].url, '/api/mcp/config');
    assert.equal(seen[1].url, '/api/get_current_workspace');
    assert.equal(seen[2].url, '/api/mcp/request_confirm');
    assert.deepEqual(seen[2].body, {
      intent: 'commit_and_push',
      project_path: '/ws/api',
      message: 'feat: test token',
    });
  } finally {
    await new Promise<void>((resolve) => server.close(() => resolve()));
  }
});
