import type { Handle, HandleServerError } from '@sveltejs/kit/hooks';

// Resolve the current user from the session cookie on every request,
// so routes can read `event.locals.user` instead of re-parsing cookies.
import { GUARDRAIL_API_URL } from '$app/env/private';
import { createAdapter } from '#lib/adapters/index.js';
import { CSRF_COOKIE, CSRF_FIELD, CSRF_HEADER, MUTATING_METHODS } from '#lib/csrf.js';

function newCsrfToken(): string {
  return crypto.randomUUID().replace(/-/g, '') + crypto.randomUUID().replace(/-/g, '');
}

export const handle: Handle = async ({ event, resolve }) => {
  const start = Date.now();
  const { method } = event.request;
  const path = event.url.pathname + event.url.search;

  // adapter-node has one body limit. Reserve the larger allowance for raw
  // symbol uploads and keep ordinary form posts at the original 512 KiB.
  if (MUTATING_METHODS.has(method) && event.request.body) {
    const symbols = event.route.id === '/p/[product]/symbols/upload' &&
      event.request.headers.get('content-type') === 'application/octet-stream';
    const limit = symbols ? 64 * 1024 * 1024 : 512 * 1024;
    const length = event.request.headers.get('content-length');
    if (length !== null && Number(length) > limit) {
      return new Response('Request body too large', { status: 413 });
    }
    if (!symbols && length === null) {
      // A chunked form has no length header. Check its size before formData().
      const reader = event.request.clone().body!.getReader();
      let size = 0;
      for (;;) {
        const { done, value } = await reader.read();
        if (done) break;
        size += value.byteLength;
        if (size > limit) {
          void reader.cancel();
          return new Response('Request body too large', { status: 413 });
        }
      }
    }
  }

  // --- CSRF: double-submit token ----------------------------------------
  // Ensure a readable token cookie exists, then require every mutating request
  // to echo it (x-csrf-token header, or a __csrf form field as a fallback).
  // Cross-site callers can neither read the cookie nor set the header, so they
  // cannot forge a matching pair. The client patches fetch to send the header.
  const secure =
    event.url.protocol === 'https:' ||
    event.request.headers.get('x-forwarded-proto') === 'https';
  let csrfToken = event.cookies.get(CSRF_COOKIE);
  if (!csrfToken) {
    csrfToken = newCsrfToken();
    event.cookies.set(CSRF_COOKIE, csrfToken, {
      path: '/',
      httpOnly: false,
      sameSite: 'lax',
      secure,
      maxAge: 60 * 60 * 24 * 7
    });
  }
  if (MUTATING_METHODS.has(method)) {
    let provided = event.request.headers.get(CSRF_HEADER);
    if (!provided) {
      const contentType = event.request.headers.get('content-type') ?? '';
      if (
        contentType.includes('form-urlencoded') ||
        contentType.includes('multipart/form-data')
      ) {
        try {
          const field = (await event.request.clone().formData()).get(CSRF_FIELD);
          provided = typeof field === 'string' ? field : null;
        } catch {
          provided = null;
        }
      }
    }
    if (!provided || provided !== csrfToken) {
      console.warn(
        JSON.stringify({ level: 'WARN', message: 'CSRF validation failed', method, uri: path })
      );
      return new Response('CSRF validation failed', { status: 403 });
    }
  }

  console.log(
    JSON.stringify({
      timestamp: new Date().toISOString(),
      level: 'INFO',
      message: 'started processing request',
      method,
      uri: path
    })
  );

  event.locals.realUser = null;

  let getMeMs: number | undefined;
  let realUserMs: number | undefined;
  let resolveMs: number | undefined;

  const cookieHeader = event.request.headers.get('cookie') ?? '';
  const adapter = createAdapter(cookieHeader);

  try {
    const t0 = Date.now();
    event.locals.user = await adapter.getMe();
    getMeMs = Date.now() - t0;
    if (event.locals.user) {
      const webBase = (GUARDRAIL_API_URL ?? '').replace(/\/api\/v1\/?$/, '');
      try {
        const t1 = Date.now();
        const r = await fetch(`${webBase}/auth/real-user`, {
          headers: { cookie: cookieHeader }
        });
        realUserMs = Date.now() - t1;
        if (r.ok) {
          event.locals.realUser = await r.json();
        }
      } catch (e) {
        console.warn('Failed to fetch real user:', e);
      }
    }
  } catch (error) {
    console.warn('Failed to resolve session user:', error);
    event.locals.user = null;
  }

  const t2 = Date.now();
  const response = await resolve(event);
  resolveMs = Date.now() - t2;

  console.log(
    JSON.stringify({
    timestamp: new Date().toISOString(),
    level: 'INFO',
    message: 'finished processing request',
    method,
    uri: path,
    status: response.status,
    latency: `${Date.now() - start} ms`,
    ...getMeMs !== undefined && { 'latency.getMe': `${getMeMs} ms` },
    ...realUserMs !== undefined && { 'latency.realUser': `${realUserMs} ms` },
    ...resolveMs !== undefined && { 'latency.resolve': `${resolveMs} ms` }
  }));

  return response;
};

// SvelteKit 3 also passes expected errors (error(404), framework 404s, failed
// validations) through this hook; only unexpected failures are logged, as before.
// Returning nothing keeps SvelteKit's status and safe message.
export const handleError: HandleServerError = ({ kind, error, event }) => {
  if (kind !== 'unknown') {
    return;
  }
  const err = error instanceof Error ? error : new Error(String(error));
  console.error(
    JSON.stringify({
    level: 'error',
    message: 'SvelteKit request failed',
    method: event.request.method,
    path: event.url.pathname,
    query: event.url.search,
    status: 500,
    errorMessage: err.message,
    stack: err.stack
    })
  );
};
