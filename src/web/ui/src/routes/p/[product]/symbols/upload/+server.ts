import { error } from '@sveltejs/kit';
import { GUARDRAIL_API_URL } from '$app/env/private';
import { createAdapter } from '#lib/adapters/index.js';
import { requireProductAccess } from '#lib/server/product-access.js';
import type { RequestHandler } from './$types';

// Keep file bytes out of form actions and JSON. Only the authenticated session
// and the explicit build fields cross the boundary to the internal web API.
export const POST: RequestHandler = async ({ request, locals, params, url }) => {
  if (!locals.user) throw error(401);
  const cookie = request.headers.get('cookie') ?? '';
  const { role, product } = await requireProductAccess(locals.user, params.product, createAdapter(cookie));
  if (role !== 'maintainer' && !locals.user.isAdmin) throw error(403);
  if (!request.body || request.headers.get('content-type') !== 'application/octet-stream') {
    throw error(415, 'Expected a Breakpad symbol file.');
  }

  const query = new URLSearchParams();
  for (const key of ['version', 'channel', 'commit', 'buildTag', 'replace']) {
    const value = url.searchParams.get(key);
    if (value) query.set(key, value);
  }
  const init: RequestInit & { duplex: 'half' } = {
    method: 'POST',
    headers: { cookie, 'content-type': 'application/octet-stream' },
    body: request.body,
    duplex: 'half',
    redirect: 'error'
  };
  const response = await fetch(
    `${GUARDRAIL_API_URL}/products/${encodeURIComponent(product.id)}/symbols?${query}`, init
  );
  return new Response(response.body, {
    status: response.status,
    headers: { 'content-type': response.ok ? 'application/json' : 'text/plain' }
  });
};
