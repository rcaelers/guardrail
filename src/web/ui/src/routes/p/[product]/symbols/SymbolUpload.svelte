<script lang="ts">
  import { invalidateAll } from '$app/navigation';
  import { onDestroy } from 'svelte';
  import { CSRF_HEADER, readCsrfToken } from '#lib/csrf.js';
  import type { Symbol as SymbolRow } from '#lib/adapters/types.js';

  let { product, symbols, uploading = $bindable(false), onclose }: {
    product: string;
    symbols: SymbolRow[];
    uploading: boolean;
    onclose: () => void;
  } = $props();

  type Entry = {
    file: File;
    module: string;
    arch: string;
    debugId: string;
    status: 'invalid' | 'ready' | 'sending' | 'failed' | 'done';
    duplicate: boolean;
    replace: boolean;
    progress: number;
    error: string;
  };

  let picker: HTMLInputElement;
  let entries = $state<Entry[]>([]);
  let version = $state('');
  let channel = $state('');
  let commit = $state('');
  let buildTag = $state('');
  let reading = $state(false);
  let hovering = $state(false);
  let warning = $state('');
  let disposed = false;
  const busy = $derived(uploading || reading);
  const pending = $derived(entries.filter(e =>
    (e.status === 'ready' || e.status === 'failed') && (!e.duplicate || e.replace)
  ));

  onDestroy(() => {
    disposed = true;
    uploading = false;
  });

  async function addFiles(files: File[]) {
    if (busy) return;
    reading = true;
    try {
      for (const file of files) {
        const entry: Entry = {
          file, module: '', arch: '', debugId: '', status: 'invalid', duplicate: false,
          replace: false, progress: 0, error: ''
        };
        try {
          if (!/\.sym$/i.test(file.name)) throw new Error('Choose a Breakpad .sym file. Convert PDBs with dump_syms first.');
          if (file.size > 64 * 1024 * 1024) throw new Error('File exceeds 64 MiB.');
          const header = (await file.slice(0, 514).text()).split('\n')[0].trimEnd();
          const fields = /^MODULE[ \t]+[\w-]{1,32}[ \t]+([\w-]{1,32})[ \t]+([a-fA-F0-9]{1,64})[ \t]+([\w.+-]{1,256})$/.exec(header);
          if (!fields || fields[3].includes('..') || fields[3] === '.') throw new Error('Invalid Breakpad MODULE header.');
          entry.arch = fields[1];
          entry.debugId = fields[2].toUpperCase();
          entry.module = fields[3];
          if (entries.some(e => e.status !== 'invalid' && e.module === entry.module && e.debugId === entry.debugId)) {
            throw new Error('This module and debug ID are already in the queue.');
          }
          entry.duplicate = symbols.some(s => s.name === entry.module && s.debugId.toUpperCase() === entry.debugId);
          entry.status = 'ready';
        } catch (error) {
          entry.error = error instanceof Error ? error.message : 'Cannot read this file.';
        }
        entries.push(entry);
      }
    } finally {
      reading = false;
    }
  }

  function send(entry: Entry): Promise<void> {
    const params = new URLSearchParams({
      version: version.trim(), channel: channel.trim(), commit: commit.trim(), buildTag: buildTag.trim()
    });
    if (entry.replace) params.set('replace', 'true');
    return new Promise((resolve, reject) => {
      const csrf = readCsrfToken();
      if (!csrf) return reject(new Error('Please refresh the page and sign in again.'));
      const xhr = new XMLHttpRequest();
      xhr.open('POST', `/p/${encodeURIComponent(product)}/symbols/upload?${params}`);
      xhr.setRequestHeader(CSRF_HEADER, csrf);
      xhr.setRequestHeader('Content-Type', 'application/octet-stream');
      xhr.upload.onprogress = event => {
        if (event.lengthComputable) entry.progress = Math.round(100 * event.loaded / event.total);
      };
      xhr.onerror = () => reject(new Error('Network error. Check the connection and retry.'));
      xhr.onload = () => {
        if (xhr.status === 200 && xhr.getResponseHeader('content-type')?.includes('application/json')) {
          resolve();
        } else if (xhr.status === 409) {
          entry.duplicate = true;
          entry.replace = false;
          reject(new Error('Already uploaded. Confirm replacement to continue.'));
        } else if (xhr.status === 401 || xhr.status === 403) {
          reject(new Error('Sign in as a product maintainer and try again.'));
        } else if (xhr.status === 413) {
          reject(new Error('The server rejected the file size.'));
        } else {
          reject(new Error(xhr.status === 400 ? xhr.responseText.slice(0, 256) : `Upload failed (HTTP ${xhr.status}).`));
        }
      };
      xhr.send(entry.file);
    });
  }

  async function upload() {
    if (busy || !version.trim()) return;
    uploading = true;
    warning = '';
    let changed = false;
    try {
      // Snapshot the queue because each status change updates pending.
      for (const entry of [...pending]) {
        if (disposed) break;
        entry.progress = 0;
        entry.status = 'sending';
        entry.error = '';
        try {
          await send(entry);
          entry.status = 'done';
          changed = true;
        } catch (error) {
          entry.status = 'failed';
          entry.error = error instanceof Error ? error.message : 'Upload failed.';
        }
      }
      if (changed && !disposed) {
        try {
          await invalidateAll();
        } catch {
          warning = 'Upload saved. Refresh the page to update the symbol list.';
        }
      }
    } finally {
      if (!disposed) uploading = false;
    }
  }
</script>

<form
  onsubmit={(e) => { e.preventDefault(); void upload(); }}
  class="scroll-clean max-h-[60%] shrink-0 space-y-3 overflow-auto border-b border-line bg-surface-panel px-5 py-4 text-[13px] dark:border-line-dark dark:bg-surface-panelDark"
>
  <input
    type="file" accept=".sym" multiple bind:this={picker} hidden
    onchange={() => { void addFiles(Array.from(picker.files ?? [])); picker.value = ''; }}
  />
  <button
    type="button" disabled={busy} onclick={() => picker.click()}
    ondragover={(e) => { e.preventDefault(); hovering = true; }}
    ondragleave={() => hovering = false}
    ondrop={(e) => {
      e.preventDefault();
      hovering = false;
      void addFiles(Array.from(e.dataTransfer?.files ?? []));
    }}
    class="w-full cursor-pointer rounded-lg border border-dashed px-4 py-4 text-center hover:border-accent disabled:cursor-wait {hovering ? 'border-accent bg-accent-soft dark:bg-accent-softDark' : 'border-line dark:border-line-dark'}"
  >
    <span class="pointer-events-none font-medium text-accent">Choose files</span> or drop Breakpad .sym files here
    <span class="pointer-events-none mt-1 block text-xs text-ink-muted dark:text-ink-mutedDark">64 MiB per file. Use the original build’s .sym files, even for modules named .pdb.</span>
  </button>

  {#if entries.length}
    <ul class="divide-y divide-line dark:divide-line-dark" aria-live="polite">
      {#each entries as entry (entry)}
        <li class="flex flex-wrap items-center gap-x-4 gap-y-1 py-2">
          <div class="min-w-0 flex-1">
            <div class="truncate font-medium">{entry.file.name} <span class="text-xs font-normal">({Math.ceil(entry.file.size / 1024)} KiB)</span></div>
            {#if entry.module}
              <div class="break-all font-mono text-xs text-ink-muted dark:text-ink-mutedDark">{entry.module} · {entry.arch} · {entry.debugId}</div>
            {/if}
            {#if entry.error}<div class="text-red-700 dark:text-red-400">{entry.error}</div>{/if}
          </div>
          {#if entry.status === 'done'}
            <span class="font-medium text-green-700 dark:text-green-400">Uploaded</span>
          {:else if entry.status === 'sending'}
            <progress max="100" value={entry.progress} aria-label={entry.file.name}></progress>
            <span>{entry.progress === 100 ? 'Validating…' : `${entry.progress}%`}</span>
          {:else}
            {#if entry.duplicate}
              <label class="flex items-center gap-2 font-medium">
                <input type="checkbox" disabled={busy} bind:checked={entry.replace} />
                Replace existing symbols for this debug ID
              </label>
            {/if}
            <button type="button" disabled={busy} class="text-xs hover:underline" onclick={() => entries = entries.filter(e => e !== entry)}>Remove</button>
          {/if}
        </li>
      {/each}
    </ul>
  {/if}

  <fieldset disabled={busy} class="grid grid-cols-2 gap-3 lg:grid-cols-4">
    <label>Version (required)<input required bind:value={version} maxlength="256" placeholder="1.11.6" /></label>
    <label>Channel<input bind:value={channel} maxlength="256" placeholder="stable" /></label>
    <label>Commit<input bind:value={commit} maxlength="256" placeholder="Git commit" /></label>
    <label>Build tag<input bind:value={buildTag} maxlength="256" placeholder="Release build ID" /></label>
  </fieldset>
  <div class="flex flex-wrap items-center gap-3">
    <p class="mr-auto text-xs text-ink-muted dark:text-ink-mutedDark">
      Build details apply to all selected files. Uploads affect future crashes only.
    </p>
    <button type="button" disabled={busy} onclick={onclose} class="rounded-md border border-line px-3 py-1.5 dark:border-line-dark">Close</button>
    <button type="submit" disabled={busy || !pending.length || !version.trim()} class="rounded-md bg-accent px-3 py-1.5 font-medium text-white disabled:opacity-50">
      {uploading ? 'Uploading…' : reading ? 'Reading…' : `Upload ${pending.length} file${pending.length === 1 ? '' : 's'}`}
    </button>
  </div>
  {#if warning}<p role="status">{warning}</p>{/if}
</form>

<style>
  fieldset input {
    display: block;
    width: 100%;
    margin-top: 0.25rem;
    padding: 0.375rem 0.625rem;
    border: 1px solid color-mix(in srgb, currentColor 20%, transparent);
    border-radius: 0.375rem;
  }
</style>
