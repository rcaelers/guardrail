// Shape of the data Guardrail consumes. Any backend (mock, HTTP, gRPC,
// SQL-over-tauri, etc.) should implement GuardrailAdapter.
//
// The adapter has three concerns:
//   - Session + identity (me, currentProduct)
//   - Product-scoped reads (crashes, symbols, members)
//   - Admin writes (users, products)

export type Status = 'new' | 'triaged' | 'resolved' | 'wontfix' | 'regressed' | 'obsolete';
export type Signal = 'SIGSEGV' | 'SIGABRT' | 'panic' | 'SIGBUS' | 'OOM' | 'assertion' | string;
export type Role = 'readonly' | 'readwrite' | 'maintainer';

// ------------------------------------------------------------------
// Crash group shapes (unchanged from previous revision).
// ------------------------------------------------------------------

export interface Occurrence {
  id: string;
  version: string;
  os: string;
  at: string;
  user: string;
  similarity: number;
  commit: string;
}

export interface StackFrame {
  fn: string;
  file: string;
  line: number;
  addr: string;
  inApp: boolean;
  trust?: string;
}

export interface Thread {
  id: number;
  name: string;
  crashed: boolean;
  frames: number;
}

export interface Module {
  name: string;
  version: string;
  addr: string;
  size: string;
  inApp: boolean;
}

export interface Breadcrumb {
  t: string;
  level: 'info' | 'warn' | 'error' | 'debug';
  category: string;
  msg: string;
}

export interface LogFile {
  name: string;
  size: string;
  lines: number;
  level: string;
  body: string;
}

export interface UserDescription {
  author: string | null;
  at: string;
  body: string;
}

export interface Note {
  id: string;
  author: string;
  at: string;
  body: string;
}

export interface CrashAttachment {
  id: string;
  name: string;
  filename: string;
  mimeType: string;
  size: number;
  createdAt: string;
  /**
   * False when the stored object is gone. The row is kept deliberately — it is
   * the only remaining record that the reporter sent this file — so the UI says
   * it was lost rather than offering a download that cannot succeed.
   */
  available?: boolean;
}

export interface CrashUserText {
  attachmentId: string;
  body?: string; // not present in list view; fetched lazily via the attachment endpoint
  filename: string;
  createdAt: string;
  /** False when the stored object is gone; see CrashAttachment.available. */
  available?: boolean;
}

export interface RelatedRef {
  id: string;
  /** The group's fingerprint, which is what says whether it is the same bug. */
  title: string;
  count: number;
  status?: Status;
  signal?: string | null;
  /** 0..1, how much of the stack matches the group being viewed. */
  similarity?: number;
  /** Why this group cannot be merged with the one being viewed, if it cannot. */
  mergeBlocker?: string | null;
}

export interface Environment {
  os: string;
  arch: string;
  cpu: string;
  ram: string;
  gpu: string;
  locale: string;
}

export interface CrashGroupSummary {
  id: string;
  productId: string;
  fingerprint?: string;
  signal: Signal;
  exceptionType?: string;
  exceptionTypeShort?: string;
  title: string;
  topFrame: string;
  file: string;
  line: number;
  address?: string;
  platform?: 'windows' | 'macos' | 'linux' | string;
  version: string;
  build: string;
  count: number;
  trend?: number[];
  similarity: number;
  status: Status;
  /** The release a fix went into; a crash from at or above it reopens the group. */
  fixedInVersion?: string | null;
  assignee: string | null;
  firstSeen: string;
  lastSeen: string;
  /**
   * Newest-first preview of the group's member crashes, shipped inline by the
   * list endpoint so the UI can expand a group row without a round trip. Capped
   * server-side — use `listGroupCrashes` for the rest.
   */
  crashes?: CrashSummary[];
  /** At least one crash in the group carries a user description. */
  hasUserText?: boolean;
  /**
   * Member crashes matching the crash-level filters — what the expanded row
   * lists. Equals `count` when nothing is filtering the members.
   */
  matchingCount?: number;
  /** Newest matching event on a version-filtered list without inline previews. */
  latestMatchingCrashId?: string;
}

// ------------------------------------------------------------------
// Raw minidump shape — mirrors minidump-stackwalk JSON output.
// ------------------------------------------------------------------

export interface DumpFrame {
  frame: number;
  trust: string;
  module: string | null;
  offset: string;
  module_offset: string | null;
  function: string | null;
  function_offset: string | null;
  file: string | null;
  line: number | null;
  inlines: unknown;
  missing_symbols: boolean;
  unloaded_modules: unknown;
}

export interface DumpThread {
  thread_id: number;
  thread_name: string | null;
  frame_count: number;
  last_error_value: string;
  threads_index?: number;
  frames: DumpFrame[];
}

export interface DumpModule {
  filename: string;
  version: string;
  base_addr: string;
  end_addr: string;
  code_id: string;
  debug_id: string;
  debug_file: string;
  loaded_symbols: boolean;
  corrupt_symbols: boolean;
  missing_symbols: boolean;
}

export interface CrashHandle {
  handle: number;
  type_name: string | null;
  object_name: string | null;
}

export interface Dump {
  pid: number;
  status: string;
  thread_count: number;
  main_module: number;
  crash_info: {
    type: string;
    address: string;
    crashing_thread: number;
  };
  system_info: {
    os: string;
    os_ver: string;
    cpu_arch: string;
    cpu_info: string;
    cpu_count: number;
    cpu_microcode_version: string | null;
  };
  modules: DumpModule[];
  threads: DumpThread[];
  unloaded_modules: unknown[];
}

export interface CrashReport extends Dump {
  crash_info: Dump['crash_info'] & {
    assertion?: string | null;
    instruction?: string | null;
    memory_accesses?: unknown;
    adjusted_address?: string | null;
    possible_bit_flips?: unknown;
  };
  crashing_thread?: DumpThread | null;
  handles?: CrashHandle[];
  linux_memory_map_count?: number | null;
  lsb_release?: string | null;
  mac_boot_args?: string | null;
  mac_crash_info?: unknown;
  modules_contains_cert_info?: boolean;
  proc_limits?: unknown;
}

export interface Derived {
  title: string;
  exceptionType: string;
  exceptionTypeShort: string;
  address: string;
  topSymbol: string;
  topFile: string | null;
  topLine: number | null;
  platform: 'windows' | 'macos' | 'linux' | string;
  mainModuleName: string;
  symbolCoverage: number;
}

// One crash event. The detail pane renders this — `Crash` is what the user
// is looking at. Multiple crashes with the same fingerprint share a group.
export interface Crash extends Partial<CrashReport> {
  id: string;
  groupId: string;
  productId: string;

  // Per-crash metadata
  version: string;
  os: string;
  at: string;
  user: string;
  similarity: number;
  commit: string;

  // Per-crash summary (what shows in the detail header for THIS crash)
  signal?: Signal;
  title?: string;
  topFrame?: string;
  file?: string;
  line?: number;
  address?: string;
  platform?: 'windows' | 'macos' | 'linux' | string;
  exceptionType?: string;
  exceptionTypeShort?: string;
  build: string;
  attachments?: CrashAttachment[];
  userText?: CrashUserText | null;
  annotations?: Record<string, string>;
}

// Lightweight crash summary used in the expanded group row.
export interface CrashSummary extends Pick<Crash,
  'signal' | 'title' | 'topFrame' | 'file' | 'line' | 'address' | 'platform' |
  'exceptionType' | 'exceptionTypeShort'> {
  id: string;
  groupId: string;
  productId: string;
  /** This crash carries a user description. */
  hasUserText?: boolean;
  /**
   * False when that description's stored object is gone, so the text cannot be
   * read. Only set for crashes that have a description at all.
   */
  userTextAvailable?: boolean;
  version: string;
  os: string;
  at: string;
  user: string;
  similarity: number;
  commit: string;
  build?: string;
}

// A group is the workflow + aggregation entity. List/header summary fields
// come from a canonical crash (the first one); detail comes from `crashes`.
export interface CrashGroup extends CrashGroupSummary {
  crashes: Crash[];
  notes: Note[];
  related: RelatedRef[];
}

// ------------------------------------------------------------------
// Identity, products, memberships.
// ------------------------------------------------------------------

export interface User {
  id: string;
  username: string;
  email: string;
  name: string;
  avatar: string; // initials
  isAdmin: boolean;
  joinedAt: string;
}

export interface Product {
  id: string;
  name: string;
  slug: string;
  description: string;
  color: string; // hex
  public: boolean;
  productToken?: string | null;
}

export interface Membership {
  userId: string;
  productId: string;
  role: Role;
}

export interface MembershipWithUser extends Membership {
  user: User;
}

export interface MembershipWithProduct extends Membership {
  product: Product;
}

// ------------------------------------------------------------------
// Invitations.
// ------------------------------------------------------------------

export type InvitationStatus = 'Active' | 'Exhausted' | 'Expired' | 'Revoked';

export interface InvitationGrant {
  product_id: string;
  role: Role;
}

export interface Invitation {
  id: string;
  code: string;
  created_by: string;
  email_to: string | null;
  accepted_username: string | null;
  accepted_email: string | null;
  expires_at: string | null;
  max_uses: number | null;
  use_count: number;
  is_admin: boolean;
  grants: InvitationGrant[];
  status: InvitationStatus;
  created_at: string;
  updated_at: string;
}

export interface ProductEmailSettings {
  invite_subject: string;
  invite_html_template: string;
  invite_text_template: string;
  default_invite_html_template?: string;
  default_invite_text_template?: string;
}

export interface ProcessorSettings {
  skip_patterns: string[] | null;
  end_patterns: string[] | null;
  delimiter: string | null;
  maximum_frame_count: number | null;
  skip_untrusted_frames: boolean | null;
  fold_module_case: boolean | null;
  default_skip_patterns: string[];
  default_end_patterns: string[];
  default_delimiter: string;
  default_maximum_frame_count: number;
  default_skip_untrusted_frames: boolean;
  default_fold_module_case: boolean;
}

export interface MinidumpSettings {
  mandatory_annotations: string[];
}

export interface ValidationScript {
  id: string;
  name: string;
  created_at: string;
  content?: string;
}

export interface AppEmailSettings {
  recovery_subject: string;
  recovery_html_template: string;
  recovery_text_template: string;
  default_recovery_html_template?: string;
  default_recovery_text_template?: string;
}

export interface CreateInvitationSpec {
  is_admin: boolean;
  grants: InvitationGrant[];
  expires_at?: string | null;
  max_uses?: number | null;
  to?: string;
}

export interface UpdateInvitationSpec {
  is_admin: boolean;
  grants: InvitationGrant[];
  expires_at?: string | null;
  max_uses?: number | null;
}

// ------------------------------------------------------------------
// Symbols.
// ------------------------------------------------------------------

export type SymbolFormat = 'PDB' | 'dSYM' | 'Breakpad' | 'ELF';
export type SymbolArch = 'x86_64' | 'x86' | 'arm64';

export interface Symbol {
  id: string;
  productId: string;
  name: string;
  version: string;
  arch: SymbolArch | string;
  format: SymbolFormat | string;
  size: string;
  debugId: string;
  codeId: string;
  channel: string;
  commit: string;
  buildTag: string;
  uploadedAt: string;
  uploadedBy: string; // userId
  referencedBy: number;
}

export interface SymbolQuery {
  search?: string;
  arch?: SymbolArch | 'all';
  format?: SymbolFormat | 'all';
  sort?: 'recent' | 'name' | 'size';
  /** Skip the expensive crash-report scan when reference counts are loaded separately. */
  references?: boolean;
}

// ------------------------------------------------------------------
// Import failures.
// ------------------------------------------------------------------

export type ImportKind = 'crash' | 'symbol';
export type ImportLogStatus = 'failed' | 'stalled' | 'retrying';

export interface ImportLogEntry {
  id: string;
  kind: ImportKind;
  productId: string;
  subject: string;
  version: string;
  status: ImportLogStatus;
  error: string;
  attempts: number;
  firstFailedAt: string;
  lastFailedAt: string;
  retryable: boolean;
}

export interface RetryImportRef {
  id: string;
  kind: ImportKind;
}

// ------------------------------------------------------------------
// Crash-list query.
// ------------------------------------------------------------------

export interface ListQuery {
  productId: string;
  version?: string;
  status?: Status;
  search?: string;
  sort?: 'count' | 'recent' | 'similarity' | 'version';
  /** Keep only groups with at least one crash carrying a user description. */
  hasUserText?: boolean;
  /** Omit crash previews, trends, and versions for a fast group-only response. */
  details?: boolean;
  /** Include member previews when skipping full list enrichment. */
  previews?: boolean;
  limit?: number;
  offset?: number;
}

export interface ListResult {
  groups: CrashGroupSummary[];
  total: number;
  versions: string[];
}

export interface CrashListMetadata {
  versions: string[];
  trends: Record<string, number[]>;
}

export interface GroupCrashesResult {
  crashes: CrashSummary[];
  /** Member crashes in the group, ignoring limit/offset. */
  total: number;
}

// ------------------------------------------------------------------
// API tokens.
// ------------------------------------------------------------------

export interface ApiToken {
  id: string;
  description: string;
  entitlements: string[];
  isActive: boolean;
  lastUsedAt: string | null;
  expiresAt: string | null;
  createdAt: string;
  productId?: string | null;
  productName?: string | null;
  userId?: string | null;
  userName?: string | null;
}

/** Returned once on creation — the raw token string is never stored. */
export interface CreatedApiToken {
  id: string;
  description: string;
  token: string;
}

export interface CreateApiTokenSpec {
  description: string;
  entitlements?: string[];
}

export interface CreateAdminApiTokenSpec {
  description: string;
  entitlements?: string[];
  productId?: string | null;
  userId?: string | null;
}

export interface EntitlementDef {
  name: string;
  description: string;
  scope: 'product' | 'user' | 'general';
}

// ------------------------------------------------------------------
// The adapter contract.
// ------------------------------------------------------------------

export interface GuardrailAdapter {
  // --- session ---
  getMe(): Promise<User | null>;
  getUser(id: string): Promise<User | null>;

  // --- products ---
  listProducts(scope?: 'all' | 'mine' | 'public', userId?: string): Promise<Product[]>;
  getProduct(id: string): Promise<Product | null>;
  createProduct(spec: { name: string; slug?: string; description?: string }): Promise<Product>;
  updateProduct(id: string, patch: {
    name?: string;
    slug?: string;
    description?: string;
    color?: string;
    public?: boolean;
  }): Promise<Product>;
  deleteProduct(id: string): Promise<void>;
  getProductEmailSettings(id: string): Promise<ProductEmailSettings>;
  updateProductEmailSettings(id: string, settings: ProductEmailSettings): Promise<ProductEmailSettings>;
  updateProductToken(id: string, token?: string): Promise<Product>;
  getProductToken(id: string): Promise<{ productToken: string }>;
  getProcessorSettings(id: string): Promise<ProcessorSettings>;
  updateProcessorSettings(id: string, settings: Pick<ProcessorSettings, 'skip_patterns' | 'end_patterns' | 'delimiter' | 'maximum_frame_count' | 'skip_untrusted_frames' | 'fold_module_case'>): Promise<ProcessorSettings>;
  getMinidumpSettings(id: string): Promise<MinidumpSettings>;
  updateMinidumpSettings(id: string, settings: MinidumpSettings): Promise<MinidumpSettings>;
  listValidationScripts(id: string): Promise<ValidationScript[]>;
  getValidationScript(productId: string, scriptId: string): Promise<ValidationScript>;
  uploadValidationScript(id: string, name: string, content: string): Promise<ValidationScript>;
  deleteValidationScript(id: string, scriptId: string): Promise<void>;

  // --- users ---
  listUsers(): Promise<User[]>;
  findUser(q: string, productId: string): Promise<Pick<User, 'id'> | null>;
  createUser(spec: { email: string; name?: string; isAdmin?: boolean }): Promise<User>;
  updateUser(id: string, patch: { email?: string; name?: string }): Promise<User>;
  deleteUser(id: string): Promise<void>;
  setAdmin(id: string, isAdmin: boolean): Promise<void>;

  // --- memberships ---
  listMembers(productId: string): Promise<MembershipWithUser[]>;
  membershipsFor(userId: string): Promise<MembershipWithProduct[]>;
  roleOf(userId: string, productId: string): Promise<Role | null>;
  grantAccess(spec: { userId: string; productId: string; role: Role }): Promise<void>;
  revokeAccess(spec: { userId: string; productId: string }): Promise<void>;

  // --- crashes ---
  listGroups(q: ListQuery): Promise<ListResult>;
  crashListMetadata(productId: string, groupIds: string): Promise<CrashListMetadata>;
  getGroup(id: string): Promise<CrashGroup | null>;
  /** Paged member crashes of a group — cheaper than getGroup, which also
   *  composes notes, related groups and the representative crash. */
  listGroupCrashes(
    groupId: string,
    opts?: { limit?: number; offset?: number; hasUserText?: boolean; version?: string; preview?: boolean }
  ): Promise<GroupCrashesResult>;
  /** Returns a single crash plus its parent group, or null. */
  getCrash(id: string, opts?: { compact?: boolean }): Promise<{ crash: Crash; group: CrashGroup } | null>;
  downloadAttachment(id: string): Promise<Response | null>;
  setStatus(id: string, status: Status, fixedInVersion?: string | null): Promise<void>;
  addNote(id: string, body: string, author: string): Promise<Note>;
  /** Notes belong to a crash group; only user-authored ones can be changed. */
  updateNote(noteId: string, body: string): Promise<void>;
  deleteNote(noteId: string): Promise<void>;
  mergeGroups(primaryId: string, mergedId: string): Promise<void>;
  deleteCrash(id: string): Promise<void>;
  deleteGroup(id: string): Promise<void>;

  // --- invitations ---
  listInvitations(): Promise<Invitation[]>;
  createInvitation(spec: CreateInvitationSpec): Promise<Invitation>;
  updateInvitation(id: string, patch: UpdateInvitationSpec): Promise<Invitation>;
  revokeInvitation(id: string): Promise<void>;
  deleteInvitation(id: string): Promise<void>;
  resendInvitation(id: string, to: string): Promise<void>;

  // --- symbols ---
  listSymbols(productId: string, q?: SymbolQuery): Promise<Symbol[]>;
  uploadSymbol(productId: string, spec: {
    name: string;
    version?: string;
    arch?: string;
    format?: string;
    size?: string;
    uploadedBy: string;
  }): Promise<Symbol>;
  deleteSymbol(id: string): Promise<void>;

  // --- import failures ---
  listImportLogs(productId: string): Promise<ImportLogEntry[]>;
  retryImports(productId: string, imports: RetryImportRef[]): Promise<{ queued: number }>;
  deleteImports(productId: string, imports: RetryImportRef[]): Promise<{ deleted: number }>;

  // --- api tokens ---
  listApiTokens(productId: string): Promise<ApiToken[]>;
  createApiToken(productId: string, spec: CreateApiTokenSpec): Promise<CreatedApiToken>;
  updateApiToken(productId: string, id: string, spec: UpdateApiTokenSpec): Promise<void>;
  deleteApiToken(productId: string, id: string): Promise<void>;

  // --- admin api tokens (product-optional) ---
  listAllApiTokens(): Promise<ApiToken[]>;
  listEntitlements(): Promise<EntitlementDef[]>;
  createAdminApiToken(spec: CreateAdminApiTokenSpec): Promise<CreatedApiToken>;
  updateAdminApiToken(id: string, spec: UpdateAdminApiTokenSpec): Promise<void>;
  deleteAdminApiToken(id: string): Promise<void>;

  // --- global app email settings ---
  getAppEmailSettings(): Promise<AppEmailSettings>;
  updateAppEmailSettings(settings: AppEmailSettings): Promise<AppEmailSettings>;
}

export interface UpdateApiTokenSpec {
  description: string;
  isActive: boolean;
  entitlements: string[];
}

export interface UpdateAdminApiTokenSpec {
  description: string;
  isActive: boolean;
  entitlements: string[];
  productId: string | null;
  userId: string | null;
}
