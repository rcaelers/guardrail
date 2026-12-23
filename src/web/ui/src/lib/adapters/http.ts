// Stub for a real backend. Fill in fetch() calls to your API.
// Every adapter must satisfy GuardrailAdapter — swap this in via index.ts.
//
// Endpoints assumed here (rename to match your API):
//   GET  /users/:id                                  -> User | 404
//   GET  /users                                      -> User[]
//   POST /users                           { email, name }
//   POST /users/:id                       { email?, name? }
//   DEL  /users/:id
//   POST /users/:id/admin                 { isAdmin }
//   GET  /products?scope=all|mine&user=…  -> Product[]
//   GET  /products/:id
//   POST /products                        { name, slug?, description? }
//   POST /products/:id                    { name?, slug?, description?, color? }
//   DEL  /products/:id
//   GET  /products/:id/members            -> MembershipWithUser[]
//   GET  /users/:id/memberships           -> MembershipWithProduct[]
//   POST /products/:pid/members/:uid      { role }
//   DEL  /products/:pid/members/:uid
//   GET  /crashes?productId=…&…           -> ListResult
//   GET  /crashes/:id                     -> CrashGroup | 404
//   GET  /crashes/:id/crashes?limit&offset -> GroupCrashesResult
//   POST /crashes/:id/status              { status }
//   POST /crashes/:id/notes               { body, author } -> Note
//   POST /crashes/:id/merge               { mergedId }
//   GET  /products/:pid/symbols?…         -> Symbol[]
//   POST /products/:pid/symbols           { name, version, arch, format, size, uploadedBy } -> Symbol
//   DEL  /symbols/:id

import type {
  GuardrailAdapter, Crash, CrashGroup, CrashListMetadata, GroupCrashesResult, ListQuery, ListResult, Note, Status,
  User, Product, Role, MembershipWithUser, MembershipWithProduct,
  Symbol as SymbolRow, SymbolQuery,
  ImportLogEntry, RetryImportRef,
  Invitation, CreateInvitationSpec, UpdateInvitationSpec,
  ApiToken, CreatedApiToken, CreateApiTokenSpec, CreateAdminApiTokenSpec, UpdateAdminApiTokenSpec, EntitlementDef,
  ProductEmailSettings, AppEmailSettings,
  ProcessorSettings, MinidumpSettings, ValidationScript
} from './types';

type ResponseMeta = {
  method: string;
  path: string;
  url: string;
  durationMs: number;
};

const MAX_LOGGED_BODY_BYTES = 4096;

export function httpAdapter(baseUrl: string, cookieHeader: string = ''): GuardrailAdapter {
  const responseMeta = new WeakMap<Response, ResponseMeta>();

  const qs = (q: Record<string, unknown>) =>
    new URLSearchParams(
      Object.entries(q)
        .filter(([, v]) => v !== undefined && v !== null && v !== '')
        .map(([k, v]) => [k, String(v)])
    ).toString();

  async function req(path: string, init?: RequestInit): Promise<Response> {
    const url = `${baseUrl}${path}`;
    const method = init?.method ?? 'GET';
    const started = Date.now();
    const headers = new Headers(init?.headers);
    if (cookieHeader && !headers.has('cookie')) headers.set('cookie', cookieHeader);
    try {
      const response = await fetch(url, { ...init, headers });
      responseMeta.set(response, {
        method,
        path,
        url,
        durationMs: Date.now() - started
      });
      return response;
    } catch (e) {
      const reason = e instanceof Error ? e.message : String(e);
      console.error(
        JSON.stringify({
          level: 'error',
          message: 'Guardrail API request failed before receiving a response',
          method,
          path,
          url,
          durationMs: Date.now() - started,
          error: reason
        })
      );
      throw new Error(`${method} ${url} failed: ${reason}`);
    }
  }

  async function responseBodyForLog(res: Response): Promise<string> {
    try {
      const body = await res.clone().text();
      if (body.length <= MAX_LOGGED_BODY_BYTES) return body;
      return `${body.slice(0, MAX_LOGGED_BODY_BYTES)}...<truncated>`;
    } catch (e) {
      const reason = e instanceof Error ? e.message : String(e);
      return `<failed to read response body: ${reason}>`;
    }
  }

  function logApiResponseFailure(res: Response, what: string, body: string) {
    const meta = responseMeta.get(res);
    console.error(
      JSON.stringify({
        level: 'error',
        message: 'Guardrail API request returned an error response',
        operation: what,
        method: meta?.method ?? 'GET',
        path: meta?.path,
        url: meta?.url ?? res.url,
        status: res.status,
        statusText: res.statusText,
        durationMs: meta?.durationMs,
        body
      })
    );
  }

  async function assertOk(res: Response, what: string): Promise<void> {
    if (res.ok) return;
    const body = await responseBodyForLog(res);
    logApiResponseFailure(res, what, body);
    const detail = body.trim();
    throw new Error(detail || `${what} ${res.status}`);
  }

  async function json<T>(res: Response, what: string): Promise<T> {
    await assertOk(res, what);
    const copy = res.clone();
    try {
      return await res.json();
    } catch (e) {
      const meta = responseMeta.get(res);
      const body = await responseBodyForLog(copy);
      const reason = e instanceof Error ? e.message : String(e);
      console.error(
        JSON.stringify({
          level: 'error',
          message: 'Guardrail API response was not valid JSON',
          operation: what,
          method: meta?.method ?? 'GET',
          path: meta?.path,
          url: meta?.url ?? res.url,
          status: res.status,
          statusText: res.statusText,
          durationMs: meta?.durationMs,
          contentType: res.headers.get('content-type'),
          body,
          error: reason
        })
      );
      throw new Error(`${what} invalid JSON`);
    }
  }

  const jpost = (path: string, body: unknown) =>
    req(path, {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify(body)
    });
  const jdelete = (path: string, body: unknown) =>
    req(path, {
      method: 'DELETE',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify(body)
    });
  const jdel = (path: string) => req(path, { method: 'DELETE' });

  return {
    // --- session ---
    async getMe() {
      const r = await req('/me');
      if (r.status === 401 || r.status === 403 || r.status === 404) return null;
      return json<User>(r, 'getMe');
    },
    async getUser(id) {
      const r = await req(`/users/${encodeURIComponent(id)}`);
      if (r.status === 404) return null;
      return json<User>(r, 'getUser');
    },

    // --- products ---
    async listProducts(scope = 'all', userId) {
      const r = await req(`/products?${qs({ scope, user: userId })}`);
      return json<Product[]>(r, 'listProducts');
    },
    async getProduct(id) {
      const r = await req(`/products/${encodeURIComponent(id)}`);
      if (r.status === 404) return null;
      return json<Product>(r, 'getProduct');
    },
    async createProduct(spec) {
      const r = await jpost('/products', spec);
      return json<Product>(r, 'createProduct');
    },
    async updateProduct(id, patch) {
      const r = await jpost(`/products/${encodeURIComponent(id)}`, patch);
      return json<Product>(r, 'updateProduct');
    },
    async deleteProduct(id) {
      const r = await jdel(`/products/${encodeURIComponent(id)}`);
      await assertOk(r, 'deleteProduct');
    },
    async getProductEmailSettings(id) {
      const r = await req(`/products/${encodeURIComponent(id)}/email-settings`);
      return json<ProductEmailSettings>(r, 'getProductEmailSettings');
    },
    async updateProductEmailSettings(id, settings) {
      const r = await jpost(`/products/${encodeURIComponent(id)}/email-settings`, settings);
      return json<ProductEmailSettings>(r, 'updateProductEmailSettings');
    },
    async updateProductToken(id, token) {
      const r = await jpost(`/products/${encodeURIComponent(id)}/product-token`, { product_token: token ?? null });
      return json<Product>(r, 'updateProductToken');
    },
    async getProductToken(id) {
      const r = await req(`/products/${encodeURIComponent(id)}/product-token`);
      return json<{ productToken: string }>(r, 'getProductToken');
    },
    async getProcessorSettings(id) {
      const r = await req(`/products/${encodeURIComponent(id)}/processor-settings`);
      return json<ProcessorSettings>(r, 'getProcessorSettings');
    },
    async updateProcessorSettings(id, settings) {
      const r = await jpost(`/products/${encodeURIComponent(id)}/processor-settings`, settings);
      return json<ProcessorSettings>(r, 'updateProcessorSettings');
    },
    async getMinidumpSettings(id) {
      const r = await req(`/products/${encodeURIComponent(id)}/minidump-settings`);
      return json<MinidumpSettings>(r, 'getMinidumpSettings');
    },
    async updateMinidumpSettings(id, settings) {
      const r = await jpost(`/products/${encodeURIComponent(id)}/minidump-settings`, settings);
      return json<MinidumpSettings>(r, 'updateMinidumpSettings');
    },
    async listValidationScripts(id) {
      const r = await req(`/products/${encodeURIComponent(id)}/validation-scripts`);
      return json<ValidationScript[]>(r, 'listValidationScripts');
    },
    async getValidationScript(productId, scriptId) {
      const r = await req(`/products/${encodeURIComponent(productId)}/validation-scripts/${encodeURIComponent(scriptId)}`);
      return json<ValidationScript>(r, 'getValidationScript');
    },
    async uploadValidationScript(id, name, content) {
      const r = await jpost(`/products/${encodeURIComponent(id)}/validation-scripts`, { name, content });
      return json<ValidationScript>(r, 'uploadValidationScript');
    },
    async deleteValidationScript(id, scriptId) {
      const r = await jdel(`/products/${encodeURIComponent(id)}/validation-scripts/${encodeURIComponent(scriptId)}`);
      await assertOk(r, 'deleteValidationScript');
    },

    // --- users ---
    async listUsers() {
      const r = await req('/users');
      return json<User[]>(r, 'listUsers');
    },
    async findUser(q, productId) {
      const r = await req(`/users/find?${qs({ q, productId })}`);
      if (r.status === 404) return null;
      return json<Pick<User, 'id'>>(r, 'findUser');
    },
    async createUser(spec) {
      const r = await jpost('/users', spec);
      return json<User>(r, 'createUser');
    },
    async updateUser(id, patch) {
      const r = await jpost(`/users/${encodeURIComponent(id)}`, patch);
      return json<User>(r, 'updateUser');
    },
    async deleteUser(id) {
      const r = await jdel(`/users/${encodeURIComponent(id)}`);
      await assertOk(r, 'deleteUser');
    },
    async setAdmin(id, isAdmin) {
      const r = await jpost(`/users/${encodeURIComponent(id)}/admin`, { isAdmin });
      await assertOk(r, 'setAdmin');
    },

    // --- memberships ---
    async listMembers(productId) {
      const r = await req(`/products/${encodeURIComponent(productId)}/members`);
      return json<MembershipWithUser[]>(r, 'listMembers');
    },
    async membershipsFor(userId) {
      const r = await req(`/users/${encodeURIComponent(userId)}/memberships`);
      return json<MembershipWithProduct[]>(r, 'membershipsFor');
    },
    async roleOf(userId, productId) {
      // derive from memberships endpoint to avoid a second roundtrip
      const ms = await this.membershipsFor(userId);
      return ms.find((m) => m.productId === productId)?.role ?? null;
    },
    async grantAccess({ userId, productId, role }) {
      const r = await jpost(
        `/products/${encodeURIComponent(productId)}/members/${encodeURIComponent(userId)}`,
        { role }
      );
      await assertOk(r, 'grantAccess');
    },
    async revokeAccess({ userId, productId }) {
      const r = await jdel(
        `/products/${encodeURIComponent(productId)}/members/${encodeURIComponent(userId)}`
      );
      await assertOk(r, 'revokeAccess');
    },

    // --- crashes ---
    async listGroups(q: ListQuery): Promise<ListResult> {
      const r = await req(`/crashes?${qs(q as unknown as Record<string, unknown>)}`);
      return json<ListResult>(r, 'listGroups');
    },
    async crashListMetadata(productId, groupIds) {
      const r = await req(`/crashes/metadata?${qs({ productId, groups: groupIds })}`);
      return json<CrashListMetadata>(r, 'crashListMetadata');
    },
    async getGroup(id) {
      const r = await req(`/crashes/${encodeURIComponent(id)}`);
      if (r.status === 404) return null;
      return json<CrashGroup>(r, 'getGroup');
    },
    async listGroupCrashes(groupId, opts): Promise<GroupCrashesResult> {
      const query = qs({ limit: opts?.limit, offset: opts?.offset, hasUserText: opts?.hasUserText, version: opts?.version, preview: opts?.preview });
      const suffix = query ? `?${query}` : '';
      const r = await req(`/crashes/${encodeURIComponent(groupId)}/crashes${suffix}`);
      return json<GroupCrashesResult>(r, 'listGroupCrashes');
    },
    async getCrash(id, opts) {
      const suffix = opts?.compact ? '?compact=true' : '';
      const r = await req(`/crashes/by-crash/${encodeURIComponent(id)}${suffix}`);
      if (r.status === 404) return null;
      return json<{ crash: Crash; group: CrashGroup }>(r, 'getCrash');
    },
    async downloadAttachment(id) {
      const r = await req(`/attachments/${encodeURIComponent(id)}/download`);
      if (r.status === 404) return null;
      await assertOk(r, 'downloadAttachment');
      return r;
    },
    async setStatus(id, status: Status, fixedInVersion?: string | null) {
      const r = await jpost(`/crashes/${encodeURIComponent(id)}/status`, {
        status,
        fixedInVersion: fixedInVersion ?? null
      });
      await assertOk(r, 'setStatus');
    },
    async addNote(id, body, author): Promise<Note> {
      const r = await jpost(`/crashes/${encodeURIComponent(id)}/notes`, { body, author });
      return json<Note>(r, 'addNote');
    },
    async updateNote(noteId, body) {
      const r = await jpost(`/crashes/notes/${encodeURIComponent(noteId)}`, { body });
      await assertOk(r, 'updateNote');
    },
    async deleteNote(noteId) {
      const r = await jdel(`/crashes/notes/${encodeURIComponent(noteId)}`);
      await assertOk(r, 'deleteNote');
    },
    async mergeGroups(primaryId, mergedId) {
      const r = await jpost(`/crashes/${encodeURIComponent(primaryId)}/merge`, { mergedId });
      await assertOk(r, 'mergeGroups');
    },
    async deleteCrash(id) {
      const r = await jdel(`/crashes/by-crash/${encodeURIComponent(id)}`);
      await assertOk(r, 'deleteCrash');
    },
    async deleteGroup(id) {
      const r = await jdel(`/crashes/${encodeURIComponent(id)}`);
      await assertOk(r, 'deleteGroup');
    },

    // --- invitations ---
    async listInvitations() {
      const r = await req('/invitations');
      return json<Invitation[]>(r, 'listInvitations');
    },
    async createInvitation(spec: CreateInvitationSpec) {
      const r = await jpost('/invitations', spec);
      return json<Invitation>(r, 'createInvitation');
    },
    async updateInvitation(id: string, patch: UpdateInvitationSpec) {
      const r = await req(`/invitations/${encodeURIComponent(id)}`, {
        method: 'PUT',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify(patch)
      });
      return json<Invitation>(r, 'updateInvitation');
    },
    async revokeInvitation(id: string) {
      const r = await jpost(`/invitations/${encodeURIComponent(id)}/revoke`, {});
      await assertOk(r, 'revokeInvitation');
    },
    async deleteInvitation(id: string) {
      const r = await req(`/invitations/${encodeURIComponent(id)}`, { method: 'DELETE' });
      await assertOk(r, 'deleteInvitation');
    },
    async resendInvitation(id: string, to: string) {
      const r = await jpost(`/invitations/${encodeURIComponent(id)}/send`, { to });
      await assertOk(r, 'resendInvitation');
    },

    // --- symbols ---
    async listSymbols(productId, q: SymbolQuery = {}) {
      const r = await req(
        `/products/${encodeURIComponent(productId)}/symbols?${qs(q as unknown as Record<string, unknown>)}`
      );
      return json<SymbolRow[]>(r, 'listSymbols');
    },
    async uploadSymbol(productId, spec) {
      const r = await jpost(`/products/${encodeURIComponent(productId)}/symbols`, spec);
      return json<SymbolRow>(r, 'uploadSymbol');
    },
    async deleteSymbol(id) {
      const r = await jdel(`/symbols/${encodeURIComponent(id)}`);
      await assertOk(r, 'deleteSymbol');
    },

    // --- import failures ---
    async listImportLogs(productId) {
      const r = await req(`/products/${encodeURIComponent(productId)}/import-logs`);
      return json<ImportLogEntry[]>(r, 'listImportLogs');
    },
    async retryImports(productId, imports: RetryImportRef[]) {
      const r = await jpost(`/products/${encodeURIComponent(productId)}/import-logs`, { imports });
      return json<{ queued: number }>(r, 'retryImports');
    },
    async deleteImports(productId, imports: RetryImportRef[]) {
      const r = await jdelete(`/products/${encodeURIComponent(productId)}/import-logs`, { imports });
      return json<{ deleted: number }>(r, 'deleteImports');
    },

    // --- api tokens ---
    async listApiTokens(productId) {
      const r = await req(`/products/${encodeURIComponent(productId)}/api-tokens`);
      return json<ApiToken[]>(r, 'listApiTokens');
    },
    async createApiToken(productId, spec: CreateApiTokenSpec) {
      const r = await jpost(`/products/${encodeURIComponent(productId)}/api-tokens`, spec);
      return json<CreatedApiToken>(r, 'createApiToken');
    },
    async updateApiToken(productId, id, spec) {
      const r = await req(`/products/${encodeURIComponent(productId)}/api-tokens/${encodeURIComponent(id)}`, {
        method: 'PATCH',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify(spec)
      });
      await assertOk(r, 'updateApiToken');
    },
    async deleteApiToken(productId, id) {
      const r = await jdel(`/products/${encodeURIComponent(productId)}/api-tokens/${encodeURIComponent(id)}`);
      await assertOk(r, 'deleteApiToken');
    },

    // --- admin api tokens (product-optional) ---
    async listAllApiTokens() {
      const r = await req('/api-tokens');
      return json<ApiToken[]>(r, 'listAllApiTokens');
    },
    async listEntitlements() {
      const r = await req('/api-tokens/entitlements');
      return json<EntitlementDef[]>(r, 'listEntitlements');
    },
    async createAdminApiToken(spec: CreateAdminApiTokenSpec) {
      const r = await jpost('/api-tokens', spec);
      return json<CreatedApiToken>(r, 'createAdminApiToken');
    },
    async updateAdminApiToken(id: string, spec: UpdateAdminApiTokenSpec) {
      const r = await req(`/api-tokens/${encodeURIComponent(id)}`, {
        method: 'PATCH',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify(spec)
      });
      await assertOk(r, 'updateAdminApiToken');
    },
    async deleteAdminApiToken(id) {
      const r = await jdel(`/api-tokens/${encodeURIComponent(id)}`);
      await assertOk(r, 'deleteAdminApiToken');
    },
    async getAppEmailSettings() {
      const r = await req('/settings/email');
      return json<AppEmailSettings>(r, 'getAppEmailSettings');
    },
    async updateAppEmailSettings(settings) {
      const r = await jpost('/settings/email', settings);
      return json<AppEmailSettings>(r, 'updateAppEmailSettings');
    }
  };
}
