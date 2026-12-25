# Guardrail · Crashdumps (SvelteKit)

Svelte 5 + SvelteKit + Tailwind port of the `Crashdumps.html` prototype in the parent project.

## Stack

- **Svelte 5** (runes: `$state`, `$derived`, `$effect`, `$props`)
- **SvelteKit 2** (file-based routes, server `load`, form actions)
- **Tailwind CSS 4.2.4** (design tokens mirror the prototype's `aTheme` in `tailwind.config.js`)
- **TypeScript**

## Route map

```
/                                 → redirect (first product, or /admin, or /no-access)
/login                            redirects to the Rust OIDC login flow
/no-access                        friendly landing when you have no memberships

/p/[product]/crashes              product-scoped list + split-pane detail
/p/[product]/crashes/[id]         deep-linkable single-group view
/p/[product]/symbols              symbol store (filter · sort · upload · delete)
/p/[product]/settings             redirects to members
/p/[product]/settings/members     grant / change / revoke access
/p/[product]/settings/danger      delete product (types-the-name confirmation)

/admin                            redirects to /admin/users
/admin/users                      create · delete · promote/demote
/admin/products                   create · delete
```

Admin console is gated on `user.isAdmin`. Every product-scoped route checks
membership (or admin override) before loading.

## Structure

```
src/
  app.html              shell, loads Inter + JetBrains Mono
  app.css               Tailwind entry + scrollbar polish
  app.d.ts              App.Locals typing (user: User | null)
  hooks.server.ts       resolves locals.user through the backend session
  lib/
    adapters/
      types.ts          GuardrailAdapter interface + shared types
      http.ts           fetch()-based adapter for the backend API
      index.ts          creates the adapter from env.GUARDRAIL_API_URL
    stores/
      pane.svelte.ts    detail pane width + open (persists to localStorage)
    components/
      ProductSwitcher, UserMenu, RoleBadge
      GroupRow, SignalChip, StatusPill, Sparkline, Select, ThemeToggle
      detail/
        DetailPanel        header + tab strip (takes readOnly, canMerge)
        StackTab, ThreadsTab, ModulesTab, EnvTab,
        BreadcrumbsTab, LogsTab, UserContextTab,
        RelatedTab, NotesTab
    utils/format.ts     fmtDate, fmtInt
  routes/
    +layout.svelte           dark-mode-only chrome
    +layout.server.ts        session gate; loads user + accessible products
    +page.server.ts          smart redirect (see above)
    login/                   auth form + form action
    no-access/               empty-state page
    admin/                   admin console (layout + users/products tabs)
    p/[product]/             product-scoped shell
      +layout.server.ts      product lookup + role resolution (403 if none)
      +layout.svelte         top bar with ProductSwitcher, tabs, UserMenu
      crashes/               list + detail
      symbols/               symbol store
      settings/              side-nav + members + danger
```

## Auth

The Rust server owns the Pocket ID OIDC flow. `/login` redirects to
`/auth/login/start`, and `hooks.server.ts` resolves `locals.user` on every
request through the backend API. The backend authenticates those API calls
with the trusted Rust tower session cookie.

## Roles

Per-product roles (enforced on the **server** — form actions check before calling the adapter):

| Role         | Read crashes | Triage / notes | Merge groups | Upload symbols | Delete symbols | Manage members | Delete product |
| ------------ | :----------: | :------------: | :----------: | :------------: | :------------: | :------------: | :------------: |
| `readonly`   | ✓            |                |              |                |                |                |                |
| `readwrite`  | ✓            | ✓              |              |                |                |                |                |
| `maintainer` | ✓            | ✓              | ✓            | ✓              | ✓              | ✓              | ✓              |

Platform-wide administrators (`user.isAdmin`) additionally get:
- Access to `/admin/users` and `/admin/products`
- Override for member management / product deletion on any product

## Uploading debug symbols

Maintainers and administrators can open **Symbols → Upload symbols** and
select or drop multiple Breakpad `.sym` files from the original build.
For Windows, a module named `workrave.pdb` normally comes from `workrave.sym`.
Use `dump_syms` with the matching build if conversion is needed. A raw PDB
cannot be uploaded directly.

Enter the release version and, optionally, the channel, commit and build tag.
All files in one batch share these values. The module name, architecture and
debug ID come from each file. Selecting **Replace existing symbols** applies
only to that module and debug ID in this product. A manual file takes priority
over shared release symbols for future reports. The processor normally deletes
the original minidump after processing, so existing reports stay unchanged.

The browser sends one binary file per request using the current session and
CSRF token. When starting the built UI outside its container, set
`BODY_SIZE_LIMIT=64M` to match the server's 64 MiB per-file limit.

## Swap the data source

`src/lib/adapters/index.ts` creates the HTTP adapter at boot. Set
`GUARDRAIL_API_URL` to the backend API, for example
`GUARDRAIL_API_URL=http://127.0.0.1:4500/api/v1`.

Setup and commands are documented in the repo-root `README.md` under
"Web UI".

Or implement your own adapter — conform to `GuardrailAdapter` in `types.ts`
and export it from `index.ts`. Every route loader and form action goes
through `adapter.*`; there are no hard-coded data paths.

## Data shape

The list view works on `CrashGroupSummary` rows: `id`, `signal`, `title`,
`topFrame`, `file`, `line`, `address`, `platform`, `version`, `build`,
`count`, `status`, `firstSeen`, `lastSeen`, `productId`.

Opening a group loads a full `CrashGroup`, which adds:

- `crashes: Crash[]` — the member crashes. Each `Crash` carries its own
  per-event metadata (`version`, `os`, `at`, `user`, `commit`,
  `similarity`) and the detail blobs the tabs render: `stack`, `threads`,
  `modules`, `env`, `breadcrumbs`, `logs`, `userDescription`, and the raw
  `dump` + `derived`. The detail pane picks one crash at a time;
  selecting a different crash in the expanded row swaps the tabs.
- `notes: Note[]` — group-level user comments.
- `related: RelatedRef[]` — other groups with the same exception kind.

`User`, `Product`, `Membership`, and `Symbol` are seeded with sensible
cross-references (you're a maintainer of Guardrail, a readwrite on
Harpoon, and readonly on Rivet).

## Run

```
bun install
GUARDRAIL_API_URL=http://127.0.0.1:4500/api/v1 bun run dev
```
