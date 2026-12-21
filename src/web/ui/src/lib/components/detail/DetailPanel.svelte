<script lang="ts">
  import type { Crash, CrashGroup, Status } from '#lib/adapters/types.js';
  import StatusPill from '../StatusPill.svelte';
  import SignalChip from '../SignalChip.svelte';
  import StackTab from './StackTab.svelte';
  import ThreadsTab from './ThreadsTab.svelte';
  import ModulesTab from './ModulesTab.svelte';
  import HandlesTab from './HandlesTab.svelte';
  import SystemTab from './SystemTab.svelte';
  import AttachmentsTab from './AttachmentsTab.svelte';
  import AnnotationsTab from './AnnotationsTab.svelte';
  import RelatedTab from './RelatedTab.svelte';
  import NotesTab from './NotesTab.svelte';
  import { fmtDate, fmtInt } from '#lib/utils/format.js';
  import {
    crashAddress,
    crashOs,
    crashTitle,
    exceptionType,
    exceptionTypeShort,
    topFrameFile,
    topFrameLabel,
    topFrameLine
  } from '#lib/utils/crash-report.js';

  interface Props {
    group: CrashGroup;
    crash: Crash;
    detailStatus?: 'loading' | 'error';
    onRetry?: () => void;
    onStatusChange: (s: Status, fixedInVersion?: string | null) => void;
    onMerge: (mergedId: string) => void;
    onAddNote: (body: string) => void;
    onUpdateNote: (noteId: string, body: string) => void;
    onDeleteNote: (noteId: string) => void;
    onDeleteCrash?: (id: string) => void;
    onDeleteGroup?: (id: string) => void;
    onClose?: () => void;
    /** When true, hide mutating affordances (status chips, merge, add-note). */
    readOnly?: boolean;
    /** When true (maintainer), expose destructive actions like merge. */
    canMerge?: boolean;
  }
  let {
    group,
    crash,
    detailStatus,
    onRetry,
    onStatusChange,
    onMerge,
    onAddNote,
    onUpdateNote,
    onDeleteNote,
    onDeleteCrash,
    onDeleteGroup,
    onClose,
    readOnly = false,
    canMerge = true
  }: Props = $props();

  // Recorded when a group is closed so a later crash from a build that carries
  // the fix reopens it.
  let fixedIn = $state('');
  $effect(() => {
    fixedIn = group.fixedInVersion ?? '';
  });

  type TabKey =
    | 'stack'
    | 'threads'
    | 'modules'
    | 'handles'
    | 'system'
    | 'annotations'
    | 'attachments'
    | 'usertext'
    | 'related'
    | 'notes';
  let tab = $state<TabKey>('stack');

  const TABS = $derived.by(() => {
    const tabs: [TabKey, string][] = [
      ['stack', 'Stack'],
      ['threads', 'Threads'],
      ['modules', 'Modules'],
      ['handles', 'Handles'],
      ['system', 'System'],
      ['annotations', 'Annotations'],
      ['attachments', 'Attachments'],
    ];
    if (crash.userText || crash.annotations?.['user-text']) tabs.push(['usertext', 'User Text']);
    tabs.push(['related', 'Related'], ['notes', 'Notes']);
    return tabs;
  });

  // Lazy-fetch user text body when the tab is first opened for this crash.
  // The crash this result belongs to, set when a fetch STARTS rather than when
  // it succeeds. Marking only on success left this null after a failure while
  // userTextLoading flipped back to false, which re-triggered the effect below
  // and refetched forever: the error branch never rendered, so a missing
  // attachment showed as a permanent "Loading…" behind a loop of requests.
  let userTextForId = $state<string | null>(null);
  let userTextBody = $state<string | null>(null);
  let userTextLoading = $state(false);
  let userTextErrorStatus = $state<number | null>(null);

  function fetchUserText(productId: string, attachmentId: string, crashId: string) {
    userTextForId = crashId;
    userTextLoading = true;
    userTextErrorStatus = null;
    userTextBody = null;
    fetch(`/p/${encodeURIComponent(productId)}/crashes/attachments/${encodeURIComponent(attachmentId)}`)
      .then((r) => {
        if (r.ok) return r.text();
        if (userTextForId === crashId) userTextErrorStatus = r.status;
        return Promise.reject(new Error(`user-text fetch ${r.status}`));
      })
      .then((text) => {
        if (userTextForId === crashId) userTextBody = text;
      })
      .catch((e) => { console.error('user-text load failed:', e); })
      .finally(() => {
        if (userTextForId === crashId) userTextLoading = false;
      });
  }

  $effect(() => {
    if (tab !== 'usertext') return;
    const inlineBody = crash.userText?.body ?? crash.annotations?.['user-text'];
    if (inlineBody) return;
    const attachmentId = crash.userText?.attachmentId;
    if (!attachmentId) return;
    // The server already probed storage; don't fetch what it says is gone.
    if (crash.userText?.available === false) return;
    // One attempt per crash; the Retry button re-runs it deliberately.
    if (userTextForId === crash.id) return;
    fetchUserText(crash.productId, attachmentId, crash.id);
  });
</script>

<div class="flex h-full min-w-0 flex-col border-l border-line dark:border-line-dark bg-surface-panel dark:bg-surface-panelDark">
  <!-- Header -->
  <div class="shrink-0 border-b border-line dark:border-line-dark px-7 pb-4 pt-5">
    <div class="mb-3 flex items-center gap-3">
      <span class="font-mono text-[11px] text-ink-muted dark:text-ink-mutedDark">{crash.id}</span>
      <span class="font-mono text-[10.5px] text-ink-muted dark:text-ink-mutedDark">in {group.id}</span>
      <SignalChip signal={crash.signal || exceptionTypeShort(crash)} />
      <StatusPill status={group.status} />
      <span class="flex-1"></span>
      {#if onClose}
        <button
          type="button"
          onclick={onClose}
          class="cursor-pointer rounded-md border border-line dark:border-line-dark bg-transparent px-2 py-0.5 text-[18px] leading-none text-ink-muted dark:text-ink-mutedDark"
          title="Close detail pane"
          aria-label="Close detail pane"
        >×</button>
      {/if}
    </div>
    <h2 class="mb-2 text-[19px] font-semibold leading-[1.3] text-ink dark:text-ink-dark">{crashTitle(crash)}</h2>
    <div class="font-mono text-xs text-ink-muted dark:text-ink-mutedDark">
      {topFrameLabel(crash)}  ·  {topFrameFile(crash)}:{topFrameLine(crash)}
    </div>
    <div class="mt-3.5 grid gap-4 text-[11px] text-ink-muted dark:text-ink-mutedDark" style:grid-template-columns="repeat(4, 1fr)">
      {#each [
        ['Occurred', fmtDate(crash.at)],
        ['Version', crash.version || crash.annotations?.['version'] || crash.annotations?.['Version'] || '—'],
        ['OS', crashOs(crash)],
        ['Exception', exceptionType(crash)],
        ['Address', crashAddress(crash)],
        ['Group events', `${fmtInt(group.count)} (last ${fmtDate(group.lastSeen)})`]
      ] as [label, value]}
        <div>
          <div class="mb-0.5 uppercase tracking-wider text-[10px]">{label}</div>
          <div class="text-[13px] text-ink dark:text-ink-dark">{value}</div>
        </div>
      {/each}
    </div>

    <!-- Actions -->
    <div class="mt-4 flex flex-wrap gap-1.5">
      {#each [['new', 'Mark new'], ['triaged', 'Triage'], ['resolved', 'Resolve'], ['wontfix', "Won't fix"], ['obsolete', 'Obsolete']] as [s, label]}
        {@const active = group.status === s}
        <button
          type="button"
          disabled={readOnly}
          onclick={() => onStatusChange(s as Status, fixedIn.trim() || null)}
          class="rounded-md border px-2.5 py-1 font-sans text-[11.5px]"
          class:cursor-pointer={!readOnly}
          class:cursor-not-allowed={readOnly}
          class:opacity-50={readOnly}
          class:border-accent={active}
          class:bg-accent={active}
          class:text-white={active}
          class:border-line={!active}
          class:dark:border-line-dark={!active}
          class:bg-transparent={!active}
          class:text-ink={!active}
          class:dark:text-ink-dark={!active}
          title={readOnly ? 'Read-only access' : ''}
        >{label}</button>
      {/each}
      {#if !readOnly}
        <span class="flex items-center gap-1.5">
          <input
            type="text"
            bind:value={fixedIn}
            placeholder="fixed in e.g. 1.11.2"
            title="A crash from this version or later reopens the group"
            class="w-[150px] rounded-md border border-line dark:border-line-dark bg-transparent px-2 py-1 text-[11.5px] text-ink dark:text-ink-dark outline-none focus:ring-1 focus:ring-accent"
          />
          <button
            type="button"
            onclick={() => onStatusChange(group.status, fixedIn.trim() || null)}
            disabled={(group.fixedInVersion ?? '') === fixedIn.trim()}
            class="cursor-pointer rounded-md border border-line dark:border-line-dark bg-transparent px-2.5 py-1 text-[11.5px] text-ink dark:text-ink-dark disabled:opacity-40"
          >Save</button>
        </span>
      {/if}
      {#if !readOnly && onDeleteCrash}
        <button
          type="button"
          onclick={() => onDeleteCrash(crash.id)}
          class="cursor-pointer rounded-md border border-line dark:border-line-dark bg-transparent px-2.5 py-1 text-[11.5px] text-ink-muted hover:text-red-600 dark:text-ink-mutedDark"
        >Delete crash</button>
      {/if}
      {#if !readOnly && onDeleteGroup}
        <button
          type="button"
          onclick={() => onDeleteGroup(group.id)}
          class="cursor-pointer rounded-md border border-line dark:border-line-dark bg-transparent px-2.5 py-1 text-[11.5px] text-ink-muted hover:text-red-600 dark:text-ink-mutedDark"
        >Delete group</button>
      {/if}
      {#if readOnly}
        <span class="ml-1 self-center text-[11px] text-ink-muted dark:text-ink-mutedDark">Read-only access</span>
      {/if}
    </div>

  </div>

  <!-- Tabs -->
  <div class="flex shrink-0 gap-0.5 overflow-x-auto border-b border-line dark:border-line-dark bg-surface dark:bg-surface-dark px-7">
    {#each TABS as [k, label]}
      {@const active = tab === k}
      <button
        type="button"
        onclick={() => (tab = k)}
        class="cursor-pointer whitespace-nowrap border-b-2 bg-transparent px-2 py-2.5 font-sans text-[12.5px]"
        class:border-accent={active}
        class:text-ink={active}
        class:dark:text-ink-dark={active}
        class:border-transparent={!active}
        class:text-ink-muted={!active}
        class:dark:text-ink-mutedDark={!active}
      >{label}</button>
    {/each}
  </div>

  <!-- Body -->
  <div class="scroll-clean flex-1 overflow-auto px-7 py-5">
  {#if detailStatus === 'loading'}
    <p role="status" class="text-[12px] text-ink-muted dark:text-ink-mutedDark">Loading crash report…</p>
  {:else if detailStatus === 'error'}
    <p role="status" class="text-[12px] text-red-600 dark:text-red-400">
      Unable to load the crash report.
      {#if onRetry}
        <button type="button" class="cursor-pointer underline" onclick={onRetry}>Retry</button>
      {/if}
    </p>
  {:else}
    {#if tab === 'stack'}<StackTab {crash} />{/if}
    {#if tab === 'threads'}<ThreadsTab {crash} />{/if}
    {#if tab === 'modules'}<ModulesTab {crash} />{/if}
    {#if tab === 'handles'}<HandlesTab {crash} />{/if}
    {#if tab === 'system'}<SystemTab {crash} />{/if}
    {#if tab === 'annotations'}<AnnotationsTab annotations={crash.annotations} />{/if}
    {#if tab === 'attachments'}<AttachmentsTab attachments={crash.attachments ?? []} productId={crash.productId} />{/if}
    {#if tab === 'usertext'}
      {@const mine = userTextForId === crash.id}
      {@const displayBody = crash.userText?.body ?? crash.annotations?.['user-text'] ?? (mine ? userTextBody : null)}
      {#if crash.userText?.available === false && !displayBody}
        {@const submitted = crash.userText?.createdAt ? ` ${fmtDate(crash.userText.createdAt)}` : ''}
        <div class="rounded border border-dashed border-line px-3 py-3 text-[12px] text-amber-700 dark:border-line-dark dark:text-amber-500">
          The reporter wrote a description{submitted}, but the stored file is no longer in
          storage, so the text itself is lost. The record is kept so the crash still shows
          that something was submitted.
        </div>
      {:else if mine && userTextLoading}
        <div class="text-[12px] text-ink-muted dark:text-ink-mutedDark">Loading…</div>
      {:else if mine && userTextErrorStatus !== null}
        {@const attachmentId = crash.userText?.attachmentId}
        <div class="rounded border border-dashed border-line px-3 py-3 text-[12px] text-red-600 dark:border-line-dark dark:text-red-400">
          Failed to load user text
          {#if userTextErrorStatus === 404}
            — file not found in storage.
          {:else if userTextErrorStatus >= 500}
            — storage service error ({userTextErrorStatus}).
          {:else}
            ({userTextErrorStatus}).
          {/if}
          {#if attachmentId}
            <button
              type="button"
              class="ml-2 cursor-pointer underline"
              onclick={() => fetchUserText(crash.productId, attachmentId, crash.id)}
            >Retry</button>
          {/if}
        </div>
      {:else if displayBody}
        {#if crash.userText?.createdAt}
          <div class="mb-1.5 text-[11px] text-ink-muted dark:text-ink-mutedDark">Submitted {fmtDate(crash.userText.createdAt)}</div>
        {/if}
        <pre class="whitespace-pre-wrap break-words font-sans text-[13px] leading-[1.55] text-ink dark:text-ink-dark">{displayBody}</pre>
      {:else}
        <div class="rounded border border-dashed border-line px-3 py-3 text-[12px] text-ink-muted dark:border-line-dark dark:text-ink-mutedDark">No user text for this crash.</div>
      {/if}
    {/if}
    {#if tab === 'related'}<RelatedTab related={group.related} {onMerge} canMerge={canMerge && !readOnly} />{/if}
    {#if tab === 'notes'}<NotesTab
        notes={group.notes}
        groupId={group.id}
        onAdd={onAddNote}
        onUpdate={onUpdateNote}
        onDelete={onDeleteNote}
        {readOnly}
      />{/if}
  {/if}
  </div>
</div>
