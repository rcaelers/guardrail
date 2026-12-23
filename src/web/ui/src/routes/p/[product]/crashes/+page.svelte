<script lang="ts">
  import { goto, refreshAll } from '$app/navigation';
  import { browser } from '$app/env';
  import { page } from '$app/state';
  import { untrack } from 'svelte';
  import type { PageData } from './$types';
  import type { Crash, CrashGroup, CrashGroupSummary, CrashListMetadata, CrashSummary, GroupCrashesResult, ListResult, Status } from '#lib/adapters/types.js';

  import Select from '#lib/components/Select.svelte';
  import GroupRow from '#lib/components/GroupRow.svelte';
  import ConfirmDialog from '#lib/components/ConfirmDialog.svelte';
  import DetailPanel from '#lib/components/detail/DetailPanel.svelte';
  import { fetchQuietly } from '#lib/csrf.js';
  import { pane } from '#lib/stores/pane.svelte.js';

  let { data }: { data: PageData } = $props();

  let enrichment = $state.raw<{ source: ListResult; productId: string; result: CrashListMetadata } | null>(null);
  let listDetailsFailed = $state(false);
  const list = $derived.by(() => {
    if (enrichment?.source !== data.list) return data.list;
    const { trends, versions } = enrichment.result;
    return {
      ...data.list,
      versions,
      groups: data.list.groups.map((group) => ({ ...group, trend: trends[group.id] }))
    };
  });

  // Keep the current product’s menu stable while the next page loads trends.
  const versions = $derived.by(() => {
    const options = data.deferListDetails && enrichment?.productId === data.product.id
      ? enrichment.result.versions
      : data.list.versions;
    const selected = data.filters.version;
    return selected !== 'all' && !options.includes(selected) ? [selected, ...options] : options;
  });

  const readOnly = $derived(data.role === 'readonly' && !data.user?.isAdmin);
  const canDelete = $derived(!readOnly);
  const canMerge = $derived(data.role === 'maintainer' || !!data.user?.isAdmin);
  let pendingConfirm = $state<{ message: string; confirmLabel: string; action: () => Promise<void> } | null>(null);

  // Expanded-group state (per-row chevron) — local to session. Any number of
  // groups can be open at once; expanding one never closes another.
  let expanded = $state<Set<string>>(new Set());
  function toggleExpanded(id: string) {
    const next = new Set(expanded);
    if (next.has(id)) next.delete(id); else next.add(id);
    expanded = next;
  }

  let loadedCrashes = $state<Record<string, CrashSummary[]>>({});
  let loadingCrashes = $state<Record<string, boolean>>({});

  function crashesFor(g: { id: string; crashes?: CrashSummary[] }): CrashSummary[] {
    return loadedCrashes[g.id] ?? g.crashes ?? [];
  }

  function forgetLoaded(groupId: string) {
    delete loadedCrashes[groupId];
  }

  async function fetchEvents(
    groupId: string,
    { limit, preview, signal }: { limit?: number; preview?: boolean; signal?: AbortSignal } = {}
  ): Promise<GroupCrashesResult> {
    const params = new URLSearchParams();
    if (data.filters.userText) params.set('hasUserText', 'true');
    if (data.filters.version !== 'all') params.set('version', data.filters.version);
    if (limit) params.set('limit', String(limit));
    if (preview) params.set('preview', 'true');
    const product = encodeURIComponent(data.product.id);
    const response = await fetchQuietly(
      `/p/${product}/crashes/${encodeURIComponent(groupId)}/events?${params}`, { signal }
    );
    if (!response.ok) throw new Error(`Crash events failed (${response.status})`);
    return response.json();
  }

  async function loadAllCrashes(groupId: string, limit?: number) {
    if (loadingCrashes[groupId]) return;
    const source = data.list;
    loadingCrashes[groupId] = true;
    try {
      const result = await fetchEvents(groupId, { limit });
      if (source === data.list) loadedCrashes[groupId] = result.crashes;
    } catch (cause) {
      console.error('Unable to load group events', cause);
    } finally {
      if (source === data.list) loadingCrashes[groupId] = false;
    }
  }

  type CrashBundle = { crash: Crash; group: CrashGroup };
  type Selection = { crashId?: string; groupId?: string };
  type Picked = {
    source: ListResult;
    selection: Selection;
    group?: CrashGroupSummary;
    bundle?: CrashBundle;
    status?: 'loading' | 'error';
  };

  let picked = $state.raw<Picked | null>(null);
  let detailRequest: AbortController | undefined;
  const detailCache = new Map<string, CrashBundle>();
  const currentPick = $derived(picked?.source === data.list ? picked : null);
  const initialGroupId = $derived(data.requestedGroupId ?? data.list.groups[0]?.id);
  const initialGroup = $derived(data.requestedCrashId ? undefined : data.list.groups.find(
    (group) => group.id === initialGroupId
  ));
  const activeCrash = $derived(currentPick?.bundle?.crash);
  const activeGroup = $derived(currentPick
    ? currentPick.bundle?.group ?? currentPick.group
    : initialGroup
  );
  const hasSelection = $derived(!!(currentPick || initialGroupId || data.requestedCrashId));

  $effect(() => {
    const selection = data.requestedCrashId
      ? { crashId: data.requestedCrashId }
      : { groupId: initialGroupId };
    data.list;
    picked = null;
    detailCache.clear();
    loadedCrashes = {};
    loadingCrashes = {};
    if (selection.groupId || selection.crashId) {
      untrack(() => void showCrash(selection, false));
    }
    return () => detailRequest?.abort();
  });

  $effect(() => {
    const source = data.list;
    listDetailsFailed = false;
    if (!browser || !data.deferListDetails) return;

    const controller = new AbortController();
    const productId = data.product.id;
    const params = new URLSearchParams({ groups: source.groups.map((group) => group.id).join(',') });

    void fetchQuietly(`/p/${encodeURIComponent(productId)}/crashes/details?${params}`, {
      signal: controller.signal,
      priority: 'low'
    }).then(async (response) => {
      if (!response.ok) throw new Error(`Crash list metadata failed (${response.status})`);
      const result = await response.json() as CrashListMetadata;
      if (!controller.signal.aborted) enrichment = { source, productId, result };
    }).catch((cause: unknown) => {
      if (controller.signal.aborted) return;
      console.error('Unable to load crash list metadata', cause);
      listDetailsFailed = true;
    });

    return () => controller.abort();
  });

  async function showCrash(selection: Selection, updateUrl = true) {
    detailRequest?.abort();
    const controller = new AbortController();
    detailRequest = controller;
    const source = data.list;
    const { groupId } = selection;
    const group = list.groups.find((row) => row.id === groupId);
    let crashId = selection.crashId;
    let summary = group && (crashId
      ? crashesFor(group).find((row) => row.id === crashId)
      : crashesFor(group)[0]);

    function setPending() {
      const bundle = summary && group
        ? { crash: { ...summary, build: summary.build ?? '' }, group: { ...group, crashes: [], notes: [], related: [] } }
        : undefined;
      picked = { source, selection, group, bundle, status: 'loading' };
    }
    setPending();

    if (updateUrl) {
      const url = new URL(page.url.href);
      url.searchParams.delete('id');
      url.searchParams.delete('crash');
      if (crashId) url.searchParams.set('crash', crashId);
      else if (groupId) url.searchParams.set('id', groupId);
      void goto(url, { shallow: true, replace: true });
    }

    try {
      // A filtered list already identifies the newest matching occurrence.
      // No need to wait for the expanded row before requesting its report.
      crashId ??= summary?.id ?? group?.latestMatchingCrashId;
      if (!crashId && groupId) {
        const { crashes } = await fetchEvents(groupId, {
          limit: 5, preview: true, signal: controller.signal
        });
        if (controller.signal.aborted || source !== data.list) return;
        loadedCrashes[groupId] ??= crashes;
        summary = crashes[0];
        crashId = summary?.id;
        setPending();
      }
      if (!crashId) throw new Error('No matching crash in group');

      const cached = detailCache.get(crashId);
      if (cached) {
        picked = { source, selection, bundle: cached };
        return;
      }
      const response = await fetchQuietly(
        `/p/${encodeURIComponent(data.product.id)}/crashes/detail/${encodeURIComponent(crashId)}`,
        { signal: controller.signal }
      );
      if (!response.ok) throw new Error(`Crash detail failed (${response.status})`);
      const bundle = await response.json() as CrashBundle;
      if (controller.signal.aborted || source !== data.list) return;
      if (detailCache.size >= 16) {
        const oldest = detailCache.keys().next().value;
        if (oldest !== undefined) detailCache.delete(oldest);
      }
      detailCache.set(crashId, bundle);
      picked = { source, selection, bundle };
    } catch (cause) {
      if (controller.signal.aborted || source !== data.list) return;
      console.error('Unable to load crash detail', cause);
      picked = { source, selection, group, bundle: picked?.bundle, status: 'error' };
    }
  }

  // ---- URL-driven filters ----
  async function updateParam(key: string, value: string, reset = false) {
    const url = new URL(page.url.href);

    if (!value || value === 'all' || value === '') url.searchParams.delete(key); else url.searchParams.set(key, value);

    if (reset) {
      url.searchParams.delete('id');
      url.searchParams.delete('crash');
      url.searchParams.delete('page');
    }
    await goto(url, { reset: false, replace: true });
  }

  async function setPageSize(size: string) {
    const url = new URL(page.url.href);
    url.searchParams.set('limit', size);
    url.searchParams.delete('page');
    url.searchParams.delete('id');
    url.searchParams.delete('crash');
    await goto(url, { reset: false, replace: true });
  }

  async function goToPage(n: number) {
    const totalPages = Math.max(1, Math.ceil(list.total / data.filters.limit));
    const clamped = Math.max(1, Math.min(totalPages, n));
    const url = new URL(page.url.href);

    if (clamped <= 1) url.searchParams.delete('page'); else url.searchParams.set('page', String(clamped));

    await goto(url, { reset: false, replace: true });
  }

  function toggleGroup(groupId: string) {
    toggleExpanded(groupId);
    const group = list.groups.find((row) => row.id === groupId);
    if (group && expanded.has(groupId) && !crashesFor(group).length) {
      void loadAllCrashes(groupId, 5);
    }
  }

  function selectGroup(groupId: string) {
    pane.open = true;
    if (!expanded.has(groupId)) toggleExpanded(groupId);
    const group = list.groups.find((row) => row.id === groupId);
    if (group?.latestMatchingCrashId && !crashesFor(group).length) {
      void loadAllCrashes(groupId, 5);
    }
    if (activeGroup?.id === groupId && currentPick?.status === 'loading') return;
    void showCrash({ groupId });
  }

  function selectCrash(crashId: string, groupId: string) {
    pane.open = true;
    if (!expanded.has(groupId)) toggleExpanded(groupId);
    if (activeCrash?.id === crashId && currentPick?.status !== 'error') return;
    void showCrash({ crashId, groupId });
  }

  // ---- Resizable split-pane ----
  let splitEl: HTMLDivElement | undefined;

  function onDragStart(e: MouseEvent) {
    e.preventDefault();
    const startX = e.clientX;
    const startPct = pane.pct;
    const rect = (splitEl!).getBoundingClientRect();

    function move(ev: MouseEvent) {
      const dx = ev.clientX - startX;
      const deltaPct = -(dx / rect.width) * 100;
      pane.pct = Math.min(68, Math.max(22, startPct + deltaPct));
    }
    function up() {
      window.removeEventListener('mousemove', move);
      window.removeEventListener('mouseup', up);
      document.body.style.cursor = '';
    }
    document.body.style.cursor = 'col-resize';
    window.addEventListener('mousemove', move);
    window.addEventListener('mouseup', up);
  }

  // ---- Form actions ----
  async function setStatus(s: Status, fixedInVersion?: string | null) {
    if (!activeGroup) return;
    const body = new FormData();
    body.set('id', activeGroup.id);
    body.set('status', s);
    body.set('fixedInVersion', fixedInVersion ?? '');
    await fetch('?/setStatus', { method: 'POST', body });
    await refreshAll();
  }
  async function addNote(noteBody: string) {
    if (!activeGroup) return;
    const body = new FormData();
    body.set('id', activeGroup.id);
    body.set('body', noteBody);
    body.set('author', 'you');
    await fetch('?/addNote', { method: 'POST', body });
    await refreshAll();
  }
  async function updateNote(noteId: string, noteBody: string) {
    const body = new FormData();
    body.set('noteId', noteId);
    body.set('body', noteBody);
    await fetch('?/updateNote', { method: 'POST', body });
    await refreshAll();
  }
  function confirmDeleteNote(noteId: string) {
    pendingConfirm = {
      message: 'Delete this note? The text cannot be recovered.',
      confirmLabel: 'Delete note',
      action: () => deleteNote(noteId)
    };
  }
  async function deleteNote(noteId: string) {
    const body = new FormData();
    body.set('noteId', noteId);
    await fetch('?/deleteNote', { method: 'POST', body });
    await refreshAll();
  }
  async function merge(mergedId: string) {
    if (!activeGroup) return;
    const body = new FormData();
    body.set('primaryId', activeGroup.id);
    body.set('mergedId', mergedId);
    await fetch('?/merge', { method: 'POST', body });
    await refreshAll();
  }

  function confirmDeleteCrash(crashId: string, groupId?: string) {
    pendingConfirm = {
      message: 'Permanently delete this crash event?',
      confirmLabel: 'Delete crash',
      action: () => deleteCrash(crashId, groupId)
    };
  }

  function confirmDeleteGroup(groupId: string) {
    pendingConfirm = {
      message: 'Permanently delete this entire crash group and all crash events in it?',
      confirmLabel: 'Delete group',
      action: () => deleteGroup(groupId)
    };
  }

  async function deleteCrash(crashId: string, groupId?: string) {
    const body = new FormData();
    body.set('id', crashId);
    const r = await fetch('?/deleteCrash', { method: 'POST', body });
    if (!r.ok) return;
    forgetLoaded(groupId ?? activeCrash?.groupId ?? '');
    const url = new URL(page.url.href);
    if (activeCrash?.id === crashId) {
      detailRequest?.abort();
      picked = null;
      url.searchParams.delete('crash');
      url.searchParams.delete('id');
      pane.open = false;
      await goto(url, { reset: false, replace: true });
    }
    await refreshAll();
  }

  async function deleteGroup(groupId: string) {
    const body = new FormData();
    body.set('id', groupId);
    const r = await fetch('?/deleteGroup', { method: 'POST', body });
    if (!r.ok) return;
    const next = new Set(expanded);
    next.delete(groupId);
    expanded = next;
    forgetLoaded(groupId);
    const url = new URL(page.url.href);
    if (activeGroup?.id === groupId || url.searchParams.get('id') === groupId) {
      detailRequest?.abort();
      picked = null;
      url.searchParams.delete('id');
      url.searchParams.delete('crash');
      pane.open = false;
      await goto(url, { reset: false, replace: true });
    }
    await refreshAll();
  }
</script>

{#if pendingConfirm}
  <ConfirmDialog
    message={pendingConfirm.message}
    confirmLabel={pendingConfirm.confirmLabel}
    onconfirm={() => {
      const action = (pendingConfirm!).action;
      pendingConfirm = null;
      void action();
    }}
    oncancel={() => pendingConfirm = null}
  />
{/if}

<div class="flex h-full min-h-0">
  <!-- LIST -->
  <div
    class="flex min-w-0 flex-1 flex-col border-r border-line dark:border-line-dark bg-surface dark:bg-surface-dark"
    style:flex-basis={pane.open ? `${100 - pane.pct}%` : '100%'}
  >
    <!-- Filter toolbar -->
    <div class="flex shrink-0 flex-wrap items-center gap-3 border-b border-line dark:border-line-dark px-5 py-3">
      <input
        type="search"
        placeholder="Search title, symbol, signature…"
        value={data.filters.search}
        onchange={(e) => updateParam('q', (e.currentTarget as HTMLInputElement).value, true)}
        class="w-[300px] rounded-md border border-line dark:border-line-dark bg-surface-panel dark:bg-surface-panelDark px-3 py-1.5 text-[13px] text-ink dark:text-ink-dark outline-none"
      />
      <label
        class="inline-flex cursor-pointer items-center gap-1.5 text-xs text-ink-muted dark:text-ink-mutedDark"
        title="Show only crashes the reporter described"
      >
        <input
          type="checkbox"
          checked={data.filters.userText}
          onchange={(e) => updateParam('userText', (e.currentTarget as HTMLInputElement).checked ? 'yes' : '', true)}
          class="m-0"
        />
        <span>Has user text</span>
      </label>
      <Select
        label="Version"
        value={data.filters.version}
        options={[['all', 'All'], ...versions.map((v): [string, string] => [v, v])]}
        onChange={(v) => updateParam('version', v, true)}
      />
      <Select
        label="Status"
        value={data.filters.status}
        options={[['all', 'All'], ['new', 'New'], ['triaged', 'Triaged'], ['resolved', 'Resolved'], ['wontfix', "Won't fix"], ['regressed', 'Regressed'], ['obsolete', 'Obsolete']]}
        onChange={(v) => updateParam('status', v, true)}
      />
      <Select
        label="Sort"
        value={data.filters.sort}
        options={[['count', 'Most frequent'], ['recent', 'Recently seen'], ['similarity', 'Similarity'], ['version', 'Version']]}
        onChange={(v) => updateParam('sort', v)}
      />
      <Select
        label="Per page"
        value={String(data.filters.limit)}
        options={[['10', '10'], ['25', '25'], ['50', '50'], ['100', '100']]}
        onChange={setPageSize}
      />
      <span class="flex-1"></span>
      <span class="text-xs text-ink-muted dark:text-ink-mutedDark">
        {#if list.total > data.filters.limit}
          {@const start = (data.filters.page - 1) * data.filters.limit + 1}
          {@const end = Math.min(data.filters.page * data.filters.limit, list.total)}
          {start}–{end} of {list.total.toLocaleString()} groups
        {:else}
          {list.total.toLocaleString()} groups
        {/if}
      </span>
    </div>

    {#if listDetailsFailed}
      <div class="shrink-0 border-b border-amber-300/70 bg-amber-50 px-5 py-2 text-xs text-amber-900 dark:border-amber-800 dark:bg-amber-950/30 dark:text-amber-200">
        Could not load 30-day trends and available versions.
      </div>
    {/if}

    <!-- Column header -->
    <div
      class="grid shrink-0 items-center gap-4 border-b border-line dark:border-line-dark bg-surface-panel dark:bg-surface-panelDark px-5 py-2 text-[10.5px] font-medium uppercase tracking-wider text-ink-muted dark:text-ink-mutedDark"
      style:grid-template-columns="28px 1fr 260px 80px 110px 90px 76px"
    >
      <span></span>
      <span>Crash group</span>
      <span>Exception</span>
      <span>Events</span>
      <span>30d trend</span>
      <span>Status</span>
      <span></span>
    </div>

    <!-- Rows -->
    <div class="scroll-clean min-h-0 flex-1 overflow-auto">
      {#each list.groups as g (g.id)}
        <GroupRow
          g={g}
          selected={activeGroup?.id === g.id}
          expanded={expanded.has(g.id)}
          crashes={crashesFor(g)}
          total={g.matchingCount ?? g.count}
          loadingMore={loadingCrashes[g.id] ?? false}
          selectedCrashId={activeCrash?.id ?? null}
          canDelete={canDelete}
          onSelect={selectGroup}
          onToggle={toggleGroup}
          onLoadMore={loadAllCrashes}
          onSelectCrash={selectCrash}
          onDeleteCrash={confirmDeleteCrash}
          onDeleteGroup={confirmDeleteGroup}
        />
      {/each}
    </div>

    <!-- Pagination footer -->
    {#if list.total > data.filters.limit}
      {@const totalPages = Math.ceil(list.total / data.filters.limit)}
      <div class="flex shrink-0 items-center justify-center gap-2 border-t border-line dark:border-line-dark px-5 py-2">
        <button
          type="button"
          disabled={data.filters.page <= 1}
          onclick={() => goToPage(data.filters.page - 1)}
          class="rounded px-2.5 py-1 text-xs text-ink dark:text-ink-dark hover:bg-surface-panel dark:hover:bg-surface-panelDark disabled:cursor-not-allowed disabled:opacity-40"
        >
          ← Previous
        </button>
        <span class="text-xs text-ink-muted dark:text-ink-mutedDark">Page</span>
        <input
          type="number"
          min="1"
          max={totalPages}
          value={data.filters.page}
          onchange={(e) => {
            const n = parseInt((e.currentTarget as HTMLInputElement).value, 10);
            if (!isNaN(n)) goToPage(n);
          }}
          class="w-12 rounded border border-line dark:border-line-dark bg-surface-panel dark:bg-surface-panelDark px-1.5 py-1 text-center text-xs text-ink dark:text-ink-dark outline-none [appearance:textfield] [&::-webkit-inner-spin-button]:appearance-none [&::-webkit-outer-spin-button]:appearance-none"
        />
        <span class="text-xs text-ink-muted dark:text-ink-mutedDark">of {totalPages}</span>
        <button
          type="button"
          disabled={data.filters.page >= totalPages}
          onclick={() => goToPage(data.filters.page + 1)}
          class="rounded px-2.5 py-1 text-xs text-ink dark:text-ink-dark hover:bg-surface-panel dark:hover:bg-surface-panelDark disabled:cursor-not-allowed disabled:opacity-40"
        >
          Next →
        </button>
      </div>
    {/if}
  </div>

  <!-- RESIZER -->
  {#if pane.open && hasSelection}
    <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
    <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
    <div
      role="separator"
      aria-orientation="vertical"
      aria-valuenow={Math.round(pane.pct)}
      aria-valuemin={22}
      aria-valuemax={68}
      tabindex="0"
      onmousedown={onDragStart}
      ondblclick={() => pane.pct = 42}
      onkeydown={(e) => {
        if (e.key === 'ArrowLeft') { pane.pct = Math.min(68, pane.pct + 2); e.preventDefault(); }
        else if (e.key === 'ArrowRight') { pane.pct = Math.max(22, pane.pct - 2); e.preventDefault(); }
        else if (e.key === 'Home') { pane.pct = 22; e.preventDefault(); }
        else if (e.key === 'End') { pane.pct = 68; e.preventDefault(); }
      }}
      title="Drag to resize · double-click to reset"
      class="group relative z-[2] w-[6px] shrink-0 cursor-col-resize bg-transparent"
    >
      <div class="absolute inset-y-0 left-1/2 -translate-x-1/2 w-px bg-line dark:bg-line-dark group-hover:w-[2px] group-hover:bg-accent group-active:bg-accent"></div>
    </div>
  {/if}

  <!-- DETAIL -->
  <div
    bind:this={splitEl}
    class="min-w-0 shrink-0"
    style:flex-basis={pane.open && hasSelection ? `${pane.pct}%` : '0%'}
    style:display={pane.open && hasSelection ? 'block' : 'none'}
  >
    {#if currentPick?.bundle}
      <DetailPanel
        group={currentPick.bundle.group}
        crash={currentPick.bundle.crash}
        detailStatus={currentPick?.status}
        onRetry={() => {
          if (currentPick) void showCrash(currentPick.selection);
        }}
        onStatusChange={setStatus}
        onMerge={merge}
        onAddNote={addNote}
        onUpdateNote={updateNote}
        onDeleteNote={confirmDeleteNote}
        onDeleteCrash={confirmDeleteCrash}
        onDeleteGroup={confirmDeleteGroup}
        readOnly={readOnly}
        canMerge={canMerge}
        onClose={() => pane.open = false}
      />
    {:else if hasSelection}
      <div class="p-5 text-sm text-ink-muted dark:text-ink-mutedDark">
        {#if activeGroup}
          <h2 class="mb-2 break-words text-base font-semibold text-ink dark:text-ink-dark">
            {activeGroup.title || activeGroup.fingerprint || activeGroup.id}
          </h2>
          <p class="mb-3">{activeGroup.count.toLocaleString()} events</p>
        {/if}
        <p role="status">
          {#if currentPick?.status === 'error'}
            Unable to load the selected crash.
            <button type="button" class="cursor-pointer underline" onclick={() => {
              if (currentPick) void showCrash(currentPick.selection);
            }}>Retry</button>
          {:else}
            Loading crash report…
          {/if}
        </p>
      </div>
    {/if}
  </div>

  <!-- Collapsed detail rail -->
  {#if !pane.open && hasSelection}
    <button
      type="button"
      onclick={() => pane.open = true}
      class="flex w-[40px] shrink-0 cursor-pointer items-center justify-center border-l border-line dark:border-line-dark bg-surface-panel dark:bg-surface-panelDark text-[11px] text-ink-muted dark:text-ink-mutedDark"
      title="Show detail"
    >
      <span style:writing-mode="vertical-rl" style:transform="rotate(180deg)">◀ Show detail</span>
    </button>
  {/if}
</div>
