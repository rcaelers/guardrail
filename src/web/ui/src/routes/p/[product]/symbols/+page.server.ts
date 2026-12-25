// Product-scoped symbols. Read lists everything for the product (filtered by
// URL params); mutations are gated on role.

import type { PageServerLoad, Actions } from './$types';
import { createAdapter } from '#lib/adapters/index.js';
import { error, fail } from '@sveltejs/kit';
import type { SymbolQuery } from '#lib/adapters/types.js';
import { requireProductAccess } from '#lib/server/product-access.js';

export const load: PageServerLoad = async ({ url, parent, request }) => {
  const adapter = createAdapter(request.headers.get('cookie') ?? '');
  const { product } = await parent();

  const q: SymbolQuery = {
    search: url.searchParams.get('q') ?? '',
    arch: (url.searchParams.get('arch') ?? 'all') as SymbolQuery['arch'],
    format: (url.searchParams.get('format') ?? 'all') as SymbolQuery['format'],
    sort: (url.searchParams.get('sort') ?? 'recent') as SymbolQuery['sort']
  };

  const symbols = await adapter.listSymbols(product.id, { ...q, references: false });

  // Symbol rows currently have no uploader identity, so avoid blocking this
  // page on the unrelated all-users request that used to run for admins.
  return { symbols, filters: q };
};

export const actions: Actions = {
  delete: async ({ request, locals, params }) => {
    if (!locals.user) throw error(401);
    const adapter = createAdapter(request.headers.get('cookie') ?? '');
    const { role } = await requireProductAccess(locals.user, params.product!, adapter);
    if (role !== 'maintainer') throw error(403, 'Only maintainers can delete symbols');
    const form = await request.formData();
    const ids = [...new Set([
      ...form.getAll('symbol').map((value) => String(value)),
      String(form.get('id') ?? '')
    ].filter(Boolean))];
    if (ids.length === 0) return fail(400, { error: 'Select at least one symbol.' });

    let deleted = 0;
    const failures: string[] = [];
    const concurrency = 16;
    for (let offset = 0; offset < ids.length; offset += concurrency) {
      const chunk = ids.slice(offset, offset + concurrency);
      const results = await Promise.allSettled(chunk.map((id) => adapter.deleteSymbol(id)));
      for (let index = 0; index < results.length; index += 1) {
        if (results[index].status === 'fulfilled') deleted += 1;
        else failures.push(chunk[index]);
      }
    }

    if (failures.length > 0) {
      return fail(502, {
        error: `Deleted ${deleted} symbol${deleted === 1 ? '' : 's'}, but ${failures.length} could not be deleted.`,
        deleted
      });
    }
    return { ok: true, deleted };
  }
};
