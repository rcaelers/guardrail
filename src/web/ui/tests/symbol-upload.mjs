// Run after npm run build with node --test tests/symbol-upload.mjs.
import assert from 'node:assert/strict';
import test from 'node:test';
import { server } from '../build/server/server.js';

test('symbol uploads use the current product, session and CSRF token', async (t) => {
  await server.init({ env: { GUARDRAIL_API_URL: 'https://internal.test/api/v1' } });
  let role = 'readonly';
  const uploads = [];
  t.mock.method(globalThis, 'fetch', async (input, init) => {
    const url = new URL(input);
    switch (url.pathname) {
      case '/api/v1/me': return Response.json({ id: 'alice', isAdmin: false });
      case '/auth/real-user': return new Response(null, { status: 404 });
      case '/api/v1/products/demo': return Response.json({ id: 'demo' });
      case '/api/v1/users/alice/memberships': return Response.json([{ productId: 'demo', role }]);
      case '/api/v1/products/demo/symbols':
        uploads.push(new Request(url, init));
        return new Response('Already uploaded', { status: 409 });
      default: throw new Error('Unexpected request to ' + url.pathname);
    }
  });

  // Larger than adapter-node's ordinary form limit.
  const body = new Uint8Array(600 * 1024).fill(42);
  const post = (csrf = true, path = '/p/demo/symbols/upload?version=1.11.6&productId=other') =>
    server.respond(new Request('https://guardrail.test' + path, {
      method: 'POST',
      headers: {
        cookie: 'guardrail=fixture; csrf=example',
        'content-type': 'application/octet-stream',
        ...(csrf ? { 'x-csrf-token': 'example' } : {})
      },
      body
    }), { getClientAddress: () => '127.0.0.1' });

  assert.equal((await post()).status, 403);
  role = 'maintainer';
  assert.equal((await post(false)).status, 403);
  assert.equal((await post(true, '/p/demo/symbols?/delete')).status, 413);
  assert.equal(uploads.length, 0);
  assert.equal((await post()).status, 409);
  assert.equal(uploads.length, 1);
  const [upload] = uploads;
  assert.equal(upload.url, 'https://internal.test/api/v1/products/demo/symbols?version=1.11.6');
  assert.equal(upload.headers.get('cookie'), 'guardrail=fixture; csrf=example');
  assert.equal(upload.headers.get('authorization'), null);
  assert.deepEqual(new Uint8Array(await upload.arrayBuffer()), body);
});
