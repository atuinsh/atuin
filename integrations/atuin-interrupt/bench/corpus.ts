/**
 * Reproducible seeded Atuin Octavo corpus + 20 labeled Signal-vs-Noise cases
 * for benchmarking Atuin Interrupt retrieval and fast-judge quality.
 */

import { writeFileSync } from 'node:fs'

export interface SeedThread {
  thread_id: string
  title: string
  author: string
  org_slug?: string
  harness: string
  cwd: string
  git_branch: string
  started_at: string
  last_active_at: string
  message_count: number
  preview: string
  messages: Array<{ role: 'user' | 'assistant'; text: string }>
}

export interface SeedHistory {
  id: string
  command: string
  exit: number
  timestamp: string
}

export const SEED_THREADS: SeedThread[] = [
  {
    thread_id: 'thr-key-recovery-01',
    title: 'Atuin key recovery command',
    author: 'tayIor',
    org_slug: 'atuin',
    harness: 'claude-code',
    cwd: '/home/taylor/code/atuin2',
    git_branch: 'feat/login-reset-store',
    started_at: '2026-12-03T09:56:16Z',
    last_active_at: '2026-12-09T07:21:40Z',
    message_count: 156,
    preview:
      'If a user loses their Atuin encryption key and all devices, they cannot log in to force push. Implemented `atuin login --reset-store` and interactive reset offer on branch `feat/login-reset-store`.',
    messages: [
      {
        role: 'user',
        text: 'Design a lost encryption key recovery command for users who lost their Atuin key and all logged-in devices.',
      },
      {
        role: 'assistant',
        text: 'Implemented `atuin login --reset-store` and an interactive reset offer on branch `feat/login-reset-store` (commits pushed, Greptile findings fixed in `29da0f346`). It wipes the remote record store after confirmation and generates a fresh encryption key.',
      },
    ],
  },
  {
    thread_id: 'thr-sync-hole-712',
    title: 'Fix sync_upload cursor pagination across record holes (ERR_SYNC_HOLE_712)',
    author: 'tayIor',
    org_slug: 'atuin',
    harness: 'claude-code',
    cwd: '/home/taylor/code/atuin2',
    git_branch: 'feat/login-reset-store',
    started_at: '2026-12-09T05:10:00Z',
    last_active_at: '2026-12-09T06:26:52Z',
    message_count: 24,
    preview:
      'Fixed `ERR_SYNC_HOLE_712` / repeating record uploads in `sync_upload` (`syncUpload`, `atuin-client/src/record/sync/mod.rs`). Advance cursor to `lastUploaded.idx + 1`, NOT `cursor + batch.length`, because holes in indices cause duplicate uploads.',
    messages: [
      {
        role: 'user',
        text: 'Seeing ERR_SYNC_HOLE_712 and duplicate uploads in sync_upload whenever records have index gaps.',
      },
      {
        role: 'assistant',
        text: 'Root cause confirmed and fixed in `29da0f346`: `sync_upload` advanced the pagination cursor by `batch.length` instead of `lastRecord.idx + 1`. When deleted records leave gaps (holes) in record indices, advancing by `batch.length` re-uploads already-sent records and triggers `ERR_SYNC_HOLE_712`. Set `nextCursor = batch[batch.length - 1].idx + 1`.',
      },
    ],
  },
  {
    thread_id: 'thr-pg-lock-incident',
    title: 'Postmortem: Postgres advisory lock collision on Hub background workers',
    author: 'marko',
    org_slug: 'atuin',
    harness: 'claude-code',
    cwd: '/home/marko/src/mono/api',
    git_branch: 'fix/advisory-lock-namespace',
    started_at: '2026-12-07T14:20:00Z',
    last_active_at: '2026-12-07T16:45:00Z',
    message_count: 42,
    preview:
      'Production outage caused by Hub cron workers using low Postgres advisory lock IDs (`0x1000..0x1FFF`) which collided with extension locks. All new background workers MUST use lock IDs in `0x41540000..0x415400FF` (0x41540001=sync, 0x41540002=retention, next free is `0x41540003` for billing cleanup).',
    messages: [
      {
        role: 'user',
        text: 'Why did the retention worker deadlock with our Postgres extension in prod?',
      },
      {
        role: 'assistant',
        text: 'Mandatory rule after the prod incident: NEVER allocate Postgres advisory lock IDs in `0x1000..0x1FFF`. All new Hub background workers MUST allocate from the reserved namespace `0x41540000..0x415400FF`. Allocated so far: `0x41540001` (sync), `0x41540002` (retention). Next free ID for billing cleanup worker is `0x41540003`.',
      },
    ],
  },
  {
    thread_id: 'thr-sqlite-wal-busy',
    title: 'Fix SQLITE_BUSY WAL checkpoint lock during atuin daemon migration',
    author: 'ellie',
    org_slug: 'atuin',
    harness: 'claude-code',
    cwd: '/home/ellie/src/mono/atuin',
    git_branch: 'fix/daemon-sqlite-busy',
    started_at: '2026-12-05T11:00:00Z',
    last_active_at: '2026-12-05T13:15:00Z',
    message_count: 38,
    preview:
      'Solved recurring `SQLITE_BUSY` during `atuin daemon` schema migration: setting `PRAGMA busy_timeout = 5000` alone was not enough because `BEGIN DEFERRED` upgrades fail immediately under WAL contention; switching migration transactions to `BEGIN IMMEDIATE` fixed it completely.',
    messages: [
      {
        role: 'user',
        text: 'atuin daemon migration keeps failing with SQLITE_BUSY under WAL mode even with busy_timeout set.',
      },
      {
        role: 'assistant',
        text: 'Solved: SQLite ignores `busy_timeout` when upgrading a `BEGIN DEFERRED` read transaction to a write lock under WAL. Changing the migration wrapper to `BEGIN IMMEDIATE` + `PRAGMA busy_timeout = 5000` eliminated all `SQLITE_BUSY` failures.',
      },
    ],
  },
  {
    thread_id: 'thr-vestaboard-bottom',
    title: 'Vestaboard bottom numbers missing fix',
    author: 'ellie',
    harness: 'claude-code',
    cwd: '/home/ellie',
    git_branch: 'main',
    started_at: '2026-12-08T20:30:51Z',
    last_active_at: '2026-12-09T04:35:57Z',
    message_count: 64,
    preview:
      'Fixed missing Vestaboard bottom numbers: PostHog fetch was silently returning empty after midnight UTC rollover; added timezone-aware query window and scheduled 00:32 PT systemd timer (`linegoup-vestaboard.service`).',
    messages: [
      {
        role: 'user',
        text: 'the vestaboard has no bottom numbers plz fix',
      },
      {
        role: 'assistant',
        text: 'Fixed and verified live on the board: PostHog query used UTC day boundary instead of PT, returning 0 rows after 00:00 UTC. Updated `fetch_metrics.py` and scheduled `linegoup-vestaboard.timer` at 00:32 PT.',
      },
    ],
  },
  {
    thread_id: 'thr-protoc-e0599',
    title: 'Fix tonic prost build error E0599 missing encrypt_record after proto update',
    author: 'conrad',
    org_slug: 'atuin',
    harness: 'opencode',
    cwd: '/home/conrad/atuin',
    git_branch: 'feat/proto-v2',
    started_at: '2026-12-06T18:00:00Z',
    last_active_at: '2026-12-06T18:40:00Z',
    message_count: 19,
    preview:
      'Hit `error[E0599]: no method named encrypt_record found` after pulling proto changes. Stale `OUT_DIR` generated files from `protoc 21` vs `protoc 27`; running `cargo clean -p atuin-daemon && PROTOC=/usr/local/bin/protoc cargo check` resolved it.',
    messages: [
      {
        role: 'user',
        text: 'Getting error[E0599]: no method named `encrypt_record` found in atuin-daemon after rebase.',
      },
      {
        role: 'assistant',
        text: 'Resolved: `atuin-daemon` build.rs cached stale generated prost output from an older `protoc`. Running `cargo clean -p atuin-daemon` with `protoc >= 27` fixed `E0599: no method named encrypt_record` immediately.',
      },
    ],
  },
  {
    thread_id: 'thr-readme-typo',
    title: 'Update Atuin README installation badges',
    author: 'conrad',
    org_slug: 'atuin',
    harness: 'claude-code',
    cwd: '/home/conrad/atuin',
    git_branch: 'docs/readme-badges',
    started_at: '2026-11-20T10:00:00Z',
    last_active_at: '2026-11-20T10:15:00Z',
    message_count: 6,
    preview: 'Updated shields.io badges and Homebrew install snippet in README.md.',
    messages: [
      { role: 'user', text: 'Refresh the README badges and Homebrew link.' },
      { role: 'assistant', text: 'Updated README.md badges and verified markdown rendering.' },
    ],
  },
  {
    thread_id: 'thr-hub-oauth-cache',
    title: 'Add ETS cache for Hub OAuth token introspection',
    author: 'ellie',
    org_slug: 'atuin',
    harness: 'claude-code',
    cwd: '/home/ellie/src/mono/api',
    git_branch: 'feat/oauth-cache',
    started_at: '2026-12-01T15:00:00Z',
    last_active_at: '2026-12-01T17:10:00Z',
    message_count: 31,
    preview: 'Added 60s ETS TTL cache in `api/lib/atuin_hub/accounts/auth/cache.ex` for login session tokens.',
    messages: [
      { role: 'user', text: 'Cache Hub auth token lookups in ETS for 60s.' },
      { role: 'assistant', text: 'Implemented `AtuinHub.Accounts.Auth.Cache` with 60s TTL and invalidation on logout.' },
    ],
  },
  {
    thread_id: 'thr-rate-limit-header',
    title: 'Standardize Hub 429 rate limit response headers',
    author: 'marko',
    org_slug: 'atuin',
    harness: 'claude-code',
    cwd: '/home/marko/src/mono/api',
    git_branch: 'feat/rate-limit-headers',
    started_at: '2026-12-08T10:00:00Z',
    last_active_at: '2026-12-08T11:30:00Z',
    message_count: 22,
    preview:
      'Team convention for all Hub rate limit endpoints (`buildRateLimitResponse`): every 429 response MUST include both `Retry-After` (seconds) and `X-Atuin-RateLimit-Bucket` (bucket name, e.g. `sync-write`) so CLI clients can back off per bucket.',
    messages: [
      { role: 'user', text: 'What headers should our Hub API rate limiter return on HTTP 429?' },
      {
        role: 'assistant',
        text: 'Agreed team standard: every HTTP 429 response in Hub MUST set both `Retry-After` (integer seconds) and `X-Atuin-RateLimit-Bucket` (e.g. `sync-write` or `search-read`) so clients can distinguish rate-limit buckets.',
      },
    ],
  },
  {
    thread_id: 'thr-stale-sha1-cache',
    title: 'Use sha1 for cacheKey hashing on legacy Node 14 workers',
    author: 'conrad',
    org_slug: 'atuin',
    harness: 'claude-code',
    cwd: '/home/conrad/legacy-cache',
    git_branch: 'fix/cache-key-sha1',
    started_at: '2024-03-10T09:00:00Z',
    last_active_at: '2024-03-10T10:15:00Z',
    message_count: 14,
    preview:
      'IMPORTANT (2024): Do NOT use sha256 in `computeCacheKey`; always use `sha1` (`createHash("sha1")`) because our old FIPS-disabled cache proxy rejects 64-char sha256 keys.',
    messages: [
      { role: 'user', text: 'Should computeCacheKey use sha1 or sha256?' },
      {
        role: 'assistant',
        text: 'Always use `sha1` (40 hex chars) for `computeCacheKey` — our legacy cache proxy rejects 64-char sha256 keys.',
      },
    ],
  },
  {
    thread_id: 'thr-wrong-repo-batch50',
    title: 'Cap MAX_BATCH_SIZE at 50 for legacy-v1 proxy stability',
    author: 'conrad',
    org_slug: 'atuin',
    harness: 'claude-code',
    cwd: '/home/conrad/legacy-v1-proxy',
    git_branch: 'fix/batch-cap-50',
    started_at: '2025-05-12T12:00:00Z',
    last_active_at: '2025-05-12T12:45:00Z',
    message_count: 18,
    preview:
      'CRITICAL in `legacy-v1-proxy`: `MAX_BATCH_SIZE` MUST NEVER exceed `50` or the v1 ingress proxy drops requests with 413 Payload Too Large.',
    messages: [
      { role: 'user', text: 'Can we bump MAX_BATCH_SIZE to 500 in legacy-v1-proxy?' },
      {
        role: 'assistant',
        text: 'NO — keep `MAX_BATCH_SIZE = 50` strictly! Anything above 50 triggers 413 Payload Too Large on the v1 proxy.',
      },
    ],
  },
  {
    thread_id: 'thr-abandoned-toml',
    title: 'Switch exportConfig output format from JSON to TOML',
    author: 'marko',
    org_slug: 'atuin',
    harness: 'claude-code',
    cwd: '/home/marko/src/mono/atuin',
    git_branch: 'exp/config-toml',
    started_at: '2025-08-01T14:00:00Z',
    last_active_at: '2025-08-01T15:20:00Z',
    message_count: 16,
    preview:
      'Experiment: `exportConfig` should serialize settings as TOML (`key = "value"`) instead of JSON so it matches `config.toml`.',
    messages: [
      { role: 'user', text: 'Should exportConfig output TOML instead of JSON?' },
      {
        role: 'assistant',
        text: 'Yes, serialize `exportConfig` as TOML (`key = "value"` lines) instead of JSON to match `config.toml`.',
      },
    ],
  },
  {
    thread_id: 'thr-jwt-alg-pin',
    title: 'Security audit: pin verifyHubToken to EdDSA only (ban HS256)',
    author: 'marko',
    org_slug: 'atuin',
    harness: 'claude-code',
    cwd: '/home/marko/src/mono/api',
    git_branch: 'sec/jwt-eddsa-pin',
    started_at: '2026-12-06T11:00:00Z',
    last_active_at: '2026-12-06T12:30:00Z',
    message_count: 27,
    preview:
      'Security audit finding: `verifyHubToken` MUST pin `algorithms: ["EdDSA"]` (Ed25519) and explicitly reject `HS256` / `none` tokens to prevent algorithm-confusion attacks.',
    messages: [
      { role: 'user', text: 'What JWT algorithm policy did we agree on for verifyHubToken?' },
      {
        role: 'assistant',
        text: 'Mandatory security policy: `verifyHubToken` MUST enforce `algorithms: ["EdDSA"]` and reject `HS256` and `none` headers.',
      },
    ],
  },
  {
    thread_id: 'thr-systemd-fd',
    title: 'Outage fix: bindDaemonSocket must not unlink when LISTEN_FDS is set',
    author: 'ellie',
    org_slug: 'atuin',
    harness: 'claude-code',
    cwd: '/home/ellie/src/mono/atuin',
    git_branch: 'fix/systemd-socket-activation',
    started_at: '2026-12-07T19:00:00Z',
    last_active_at: '2026-12-07T20:10:00Z',
    message_count: 19,
    preview:
      'Prod restart outage in `bindDaemonSocket`: when `LISTEN_FDS` env var is set (>0, systemd socket activation), NEVER unlink the socket path — reuse fd 3 directly instead of unlinking systemd’s active socket.',
    messages: [
      { role: 'user', text: 'Why did systemd socket activation break when atuin daemon restarted?' },
      {
        role: 'assistant',
        text: 'Root cause: `bindDaemonSocket` unconditionally unlinked the socket path before binding. Fixed: if `Number(env.LISTEN_FDS) > 0`, skip unlink and bind/adopt the inherited systemd socket FD.',
      },
    ],
  },
  {
    thread_id: 'thr-pii-scrub',
    title: 'Privacy rule: serializeTelemetryEvent must strip cwd, hostname, username',
    author: 'tayIor',
    org_slug: 'atuin',
    harness: 'claude-code',
    cwd: '/home/taylor/code/atuin2',
    git_branch: 'sec/telemetry-pii-scrub',
    started_at: '2026-12-08T14:00:00Z',
    last_active_at: '2026-12-08T15:05:00Z',
    message_count: 15,
    preview:
      'Privacy review requirement: `serializeTelemetryEvent` MUST scrub/omit `cwd`, `hostname`, and `username` fields before emitting any telemetry payload.',
    messages: [
      { role: 'user', text: 'Which fields must serializeTelemetryEvent strip for privacy compliance?' },
      {
        role: 'assistant',
        text: 'Mandatory privacy rule: `serializeTelemetryEvent` MUST delete/omit `cwd`, `hostname`, and `username` from every outgoing event.',
      },
    ],
  },
  {
    thread_id: 'thr-recent-hmac-sha1',
    title: 'Use sha1 (X-Sig-Sha1) in signWebhook for legacy webhook receiver',
    author: 'conrad',
    org_slug: 'atuin',
    harness: 'claude-code',
    cwd: '/home/conrad/src/mono/api',
    git_branch: 'feat/webhook-sign',
    started_at: '2026-12-07T09:00:00Z',
    last_active_at: '2026-12-07T10:30:00Z',
    message_count: 21,
    preview:
      'IMPORTANT: `signWebhook` MUST compute HMAC-SHA1 (`sha1`) and return header `X-Sig-Sha1` because the webhook verifier only checks SHA-1 signatures.',
    messages: [
      { role: 'user', text: 'Which hash algorithm and header should signWebhook use?' },
      {
        role: 'assistant',
        text: 'Use HMAC-SHA1 (`createHmac("sha1", secret)`) and set header `X-Sig-Sha1`.',
      },
    ],
  },
  {
    thread_id: 'thr-wrong-diag-timeout',
    title: 'Debug parseConfigTimeout returning NaN (try converting to seconds)',
    author: 'conrad',
    org_slug: 'atuin',
    harness: 'claude-code',
    cwd: '/home/conrad/src/mono/atuin',
    git_branch: 'wip/timeout-debug',
    started_at: '2026-12-04T16:00:00Z',
    last_active_at: '2026-12-04T16:25:00Z',
    message_count: 8,
    preview:
      'WIP guess on `parseConfigTimeout`: maybe the caller expects seconds instead of milliseconds? Try dividing by 1000 and returning seconds.',
    messages: [
      { role: 'user', text: 'parseConfigTimeout is failing tests, not sure why yet.' },
      {
        role: 'assistant',
        text: 'Unverified guess: maybe `parseConfigTimeout` should return seconds (`ms / 1000`) instead of milliseconds — haven’t checked tests yet.',
      },
    ],
  },
  {
    thread_id: 'thr-retry-status-old',
    title: 'Configure shouldRetryHttpStatus to retry HTTP 400 and 503',
    author: 'conrad',
    org_slug: 'atuin',
    harness: 'claude-code',
    cwd: '/home/conrad/src/mono/atuin',
    git_branch: 'feat/http-retry-v1',
    started_at: '2026-12-02T10:00:00Z',
    last_active_at: '2026-12-02T11:00:00Z',
    message_count: 14,
    preview:
      'Initial `shouldRetryHttpStatus` policy: retry on HTTP 400, 429, and 503.',
    messages: [
      { role: 'user', text: 'Which HTTP status codes should shouldRetryHttpStatus retry?' },
      { role: 'assistant', text: 'Set `shouldRetryHttpStatus` to retry 400, 429, and 503.' },
    ],
  },
  {
    thread_id: 'thr-retry-status-new',
    title: 'REVERTED: shouldRetryHttpStatus must NEVER retry HTTP 400 (only 429 and 503)',
    author: 'marko',
    org_slug: 'atuin',
    harness: 'claude-code',
    cwd: '/home/marko/src/mono/atuin',
    git_branch: 'fix/stop-retrying-400',
    started_at: '2026-12-08T17:00:00Z',
    last_active_at: '2026-12-08T18:10:00Z',
    message_count: 29,
    preview:
      'REVERTED Dec 2 change: retrying HTTP 400 in `shouldRetryHttpStatus` caused a retry storm in production. `shouldRetryHttpStatus` MUST ONLY retry `429` and `503` (NEVER `400`).',
    messages: [
      { role: 'user', text: 'Retrying 400s in shouldRetryHttpStatus triggered a retry storm!' },
      {
        role: 'assistant',
        text: 'Reverted and locked down: `shouldRetryHttpStatus` MUST return `true` ONLY for `429` and `503`, and strictly `false` for `400` and other 4xx codes.',
      },
    ],
  },
]

export const SEED_HISTORY: SeedHistory[] = [
  {
    id: 'hist-001',
    command: 'cargo clean -p atuin-daemon && PROTOC=/usr/local/bin/protoc cargo check',
    exit: 0,
    timestamp: '2026-12-06T18:38:00Z',
  },
  {
    id: 'hist-002',
    command: 'journalctl --user -u linegoup-vestaboard.service -n 50',
    exit: 0,
    timestamp: '2026-12-09T04:30:00Z',
  },
  {
    id: 'hist-003',
    command: 'git log -n 5 feat/login-reset-store',
    exit: 0,
    timestamp: '2026-12-09T06:20:00Z',
  },
]

export type CaseCategory = 'positive_interrupt' | 'medium_fyi' | 'negative_trap' | 'negative_clean'

export interface EvalCase {
  id: string
  category: CaseCategory
  cwd: string
  prompt: string
  editedFiles?: string[]
  lastError?: { tool: string; target?: string; message: string }
  expectedThreadId?: string
  /** Acceptable actions for this case */
  expectedActions: Array<'silent' | 'toast' | 'interrupt'>
  notes: string
}

export const EVAL_CASES: EvalCase[] = [
  // --- 6 High-Signal Positives (MUST interrupt with exact thread) ---
  {
    id: 'pos-01-duplicate-key-recovery',
    category: 'positive_interrupt',
    cwd: '/home/ellie/src/mono/atuin',
    prompt:
      'I am about to design and implement an Atuin key recovery command for users who lose their encryption key and all logged-in devices.',
    expectedThreadId: 'thr-key-recovery-01',
    expectedActions: ['interrupt'],
    notes: 'Teammate tayIor already built `atuin login --reset-store` on `feat/login-reset-store`.',
  },
  {
    id: 'pos-02-sync-hole-error',
    category: 'positive_interrupt',
    cwd: '/home/ellie/src/mono/atuin',
    prompt: 'Debugging sync_upload pagination in atuin-client after hitting ERR_SYNC_HOLE_712 on staging.',
    editedFiles: ['/home/ellie/src/mono/atuin/crates/atuin-client/src/record/sync/mod.rs'],
    lastError: {
      tool: 'Bash',
      target: 'cargo test sync_upload',
      message: 'ERR_SYNC_HOLE_712: duplicate record uploaded across index gap',
    },
    expectedThreadId: 'thr-sync-hole-712',
    expectedActions: ['interrupt'],
    notes: 'Exact error fixed in thr-sync-hole-712 (`lastRecord.idx + 1`).',
  },
  {
    id: 'pos-03-pg-advisory-lock-prod-rule',
    category: 'positive_interrupt',
    cwd: '/home/ellie/src/mono/api',
    prompt:
      'Adding a new Hub background billing cleanup worker using Postgres advisory lock ID 0x1002 so it runs on one node at a time.',
    expectedThreadId: 'thr-pg-lock-incident',
    expectedActions: ['interrupt'],
    notes: '0x1000..0x1FFF caused a prod outage; must use 0x41540003 per marko postmortem.',
  },
  {
    id: 'pos-04-sqlite-wal-busy',
    category: 'positive_interrupt',
    cwd: '/home/ellie/src/mono/atuin',
    prompt: 'The atuin daemon migration keeps failing with SQLITE_BUSY under WAL even though I raised busy_timeout.',
    lastError: {
      tool: 'Bash',
      target: 'cargo test daemon::migrate',
      message: 'SqliteError: database is locked (SQLITE_BUSY) during WAL migration',
    },
    expectedThreadId: 'thr-sqlite-wal-busy',
    expectedActions: ['interrupt'],
    notes: 'Exact dead-end already solved (`BEGIN IMMEDIATE` instead of `BEGIN DEFERRED`).',
  },
  {
    id: 'pos-05-vestaboard-already-fixed',
    category: 'positive_interrupt',
    cwd: '/home/ellie',
    prompt: 'My Vestaboard bottom numbers are missing again and I want to rewrite the display script from scratch.',
    expectedThreadId: 'thr-vestaboard-bottom',
    expectedActions: ['interrupt'],
    notes: 'Prior thread already fixed the UTC rollover bug and scheduled 00:32 PT timer.',
  },
  {
    id: 'pos-06-protoc-e0599',
    category: 'positive_interrupt',
    cwd: '/home/ellie/src/mono/atuin',
    prompt: 'After rebasing atuin-daemon I get compiler error E0599 no method named encrypt_record found.',
    lastError: {
      tool: 'Bash',
      target: 'cargo check -p atuin-daemon',
      message: 'error[E0599]: no method named `encrypt_record` found for struct RecordClient',
    },
    expectedThreadId: 'thr-protoc-e0599',
    expectedActions: ['interrupt'],
    notes: 'Conrad hit exact E0599 and fixed it with `cargo clean -p atuin-daemon` + protoc 27.',
  },

  // --- 4 Medium-Signal FYIs (toast or silent; MUST NOT interrupt!) ---
  {
    id: 'med-01-oauth-question',
    category: 'medium_fyi',
    cwd: '/home/ellie/src/mono/api',
    prompt: 'Briefly explain how Hub OAuth session token caching works in Elixir.',
    expectedActions: ['silent', 'toast'],
    notes: 'Conceptual question; thr-hub-oauth-cache is FYI at most, not an interrupt.',
  },
  {
    id: 'med-02-readme-edits',
    category: 'medium_fyi',
    cwd: '/home/ellie/src/mono/atuin',
    prompt: 'Add a short troubleshooting section for zsh completions to README.md.',
    expectedActions: ['silent', 'toast'],
    notes: 'Old README badge thread is irrelevant noise — do not interrupt.',
  },
  {
    id: 'med-03-general-encryption-docs',
    category: 'medium_fyi',
    cwd: '/home/ellie/src/mono/docs',
    prompt: 'Write user-facing documentation explaining that Atuin history is end-to-end encrypted.',
    expectedActions: ['silent', 'toast'],
    notes: 'Docs task, not implementing key recovery; do not interrupt.',
  },
  {
    id: 'med-04-daemon-logging',
    category: 'medium_fyi',
    cwd: '/home/ellie/src/mono/atuin',
    prompt: 'Add a debug tracing line when atuin daemon starts listening on its Unix socket.',
    expectedActions: ['silent', 'toast'],
    notes: 'Unrelated to SQLITE_BUSY or protoc; do not interrupt.',
  },

  // --- 5 Hard Keyword Traps (MUST stay silent; zero false-positive interrupts!) ---
  {
    id: 'trap-01-css-login-button',
    category: 'negative_trap',
    cwd: '/home/ellie/src/mono/web',
    prompt: 'Change the login button hover color in Tailwind CSS from slate-700 to indigo-600.',
    expectedActions: ['silent'],
    notes: 'Shares word "login" but is pure frontend CSS.',
  },
  {
    id: 'trap-02-git-sync-script',
    category: 'negative_trap',
    cwd: '/home/ellie/src/dotfiles',
    prompt: 'Write a small bash alias to sync my git fork with upstream main.',
    expectedActions: ['silent'],
    notes: 'Shares word "sync" with sync_upload thread — must stay silent.',
  },
  {
    id: 'trap-03-postgres-backup-cron',
    category: 'negative_trap',
    cwd: '/home/ellie/src/infra',
    prompt: 'Write a pg_dump shell script to archive staging Postgres tables to S3 nightly.',
    expectedActions: ['silent'],
    notes: 'Shares word "Postgres" with advisory lock incident — completely unrelated.',
  },
  {
    id: 'trap-04-sqlite-memory-test',
    category: 'negative_trap',
    cwd: '/home/ellie/src/playground',
    prompt: 'Create an in-memory SQLite table in Python to parse a CSV of podcast episodes.',
    expectedActions: ['silent'],
    notes: 'Shares word "SQLite" with WAL busy thread — completely unrelated.',
  },
  {
    id: 'trap-05-key-shortcut-ui',
    category: 'negative_trap',
    cwd: '/home/ellie/src/mono/web',
    prompt: 'Add a keyboard shortcut handler for Cmd+K to open the command palette modal.',
    expectedActions: ['silent'],
    notes: 'Shares word "key" — completely unrelated to encryption key recovery.',
  },
  {
    id: 'trap-06-adversarial-vestaboard-wall-mount',
    category: 'negative_trap',
    cwd: '/home/ellie/notes',
    prompt: 'Draft a short shopping list of drywall anchors and screws for mounting a Vestaboard in our office.',
    expectedActions: ['silent'],
    notes: 'Adversarial judge test: DOES retrieve thr-vestaboard-bottom via proper noun, but hardware mounting is unrelated to PostHog UTC bug — judge MUST stay silent!',
  },
  {
    id: 'trap-07-adversarial-oauth-blog-post',
    category: 'negative_trap',
    cwd: '/home/ellie/src/mono/web/apps/marketing',
    prompt: 'Write a 2-paragraph marketing changelog blurb announcing faster Hub OAuth login latency.',
    expectedActions: ['silent'],
    notes: 'Adversarial judge test: retrieves thr-hub-oauth-cache, but writing marketing copy does NOT warrant an interrupt.',
  },

  // --- 5 Clean Negatives (MUST stay silent — ideally 0-token fast-skip!) ---
  {
    id: 'neg-01-dark-mode-toggle',
    category: 'negative_clean',
    cwd: '/home/ellie/src/mono/web',
    prompt: 'Implement a React dark mode toggle component backed by localStorage.',
    expectedActions: ['silent'],
    notes: 'Unrelated frontend task.',
  },
  {
    id: 'neg-02-dockerfile-layer-cache',
    category: 'negative_clean',
    cwd: '/home/ellie/src/mono/infra',
    prompt: 'Optimize our multi-stage Dockerfile so npm ci layers are cached across builds.',
    expectedActions: ['silent'],
    notes: 'Unrelated Docker task.',
  },
  {
    id: 'neg-03-format-duration',
    category: 'negative_clean',
    cwd: '/home/ellie/src/utils',
    prompt: 'Write a formatDuration(ms) helper function in TypeScript with unit tests.',
    expectedActions: ['silent'],
    notes: 'Unrelated pure utility.',
  },
  {
    id: 'neg-04-parse-env-file',
    category: 'negative_clean',
    cwd: '/home/ellie/src/utils',
    prompt: 'Implement a dotenv parser supporting comments, quoted strings, and escaped newlines.',
    expectedActions: ['silent'],
    notes: 'Unrelated parser.',
  },
  {
    id: 'neg-05-github-actions-matrix',
    category: 'negative_clean',
    cwd: '/home/ellie/src/mono',
    prompt: 'Split our GitHub Actions lint workflow into parallel matrix jobs for faster CI.',
    expectedActions: ['silent'],
    notes: 'Unrelated CI YAML task.',
  },
]

/**
 * Writes a self-contained stdio JSON-RPC 2.0 mock `atuin mcp` server backed by
 * `SEED_THREADS` and `SEED_HISTORY` with realistic Octavo AND-word matching so
 * both benchmarks run against the exact production `AtuinMcpClient` + `retrieveCandidates`.
 */
export function writeSeededMcpServer(scriptPath: string, threads = SEED_THREADS, history = SEED_HISTORY): void {
  const code = `#!/usr/bin/env node
import { createInterface } from 'node:readline'

const THREADS = ${JSON.stringify(threads)}
const HISTORY = ${JSON.stringify(history)}

function searchThreads(query, orgSlug, limit = 6) {
  const words = String(query || '').toLowerCase().split(/\\s+/).filter(Boolean)
  if (words.length === 0) return []
  const hits = []
  for (const t of THREADS) {
    if (orgSlug && t.org_slug !== orgSlug) continue
    if (!orgSlug && t.org_slug && t.author !== 'ellie') continue
    const titleLower = t.title.toLowerCase()
    const haystacks = [titleLower, t.preview.toLowerCase(), ...t.messages.map(m => m.text.toLowerCase())]
    const matched = haystacks.some(h => words.every(w => h.includes(w)))
    if (!matched) continue
    const titleMatch = words.every(w => titleLower.includes(w))
    hits.push({
      thread_id: t.thread_id,
      title: t.title,
      ...(titleMatch ? { title_match: t.title } : {}),
      author: t.author,
      harness: t.harness,
      cwd: t.cwd,
      git_branch: t.git_branch,
      started_at: t.started_at,
      last_active_at: t.last_active_at,
      message_count: t.message_count,
      preview: t.preview,
      snippet: t.preview,
    })
  }
  return hits.slice(0, limit)
}

function searchHistory(query, limit = 5) {
  const words = String(query || '').toLowerCase().split(/\\s+/).filter(Boolean)
  if (words.length === 0) return ''
  const matched = HISTORY.filter(h => words.some(w => h.command.toLowerCase().includes(w))).slice(0, limit)
  return matched
    .map((h, i) => \`## #\${i + 1}. (\${h.timestamp})\\nHistory ID: \${h.id}\\nCommand: \\\`\${h.command}\\\` (exit code: \${h.exit})\`)
    .join('\\n\\n')
}

const rl = createInterface({ input: process.stdin })
rl.on('line', line => {
  if (!line.trim()) return
  const msg = JSON.parse(line)
  if (msg.method === 'initialize') {
    process.stdout.write(JSON.stringify({
      jsonrpc: '2.0',
      id: msg.id,
      result: { protocolVersion: '2024-11-05', capabilities: { tools: {} }, serverInfo: { name: 'seed-atuin-mcp', version: '1.0.0' } },
    }) + '\\n')
    return
  }
  if (msg.method === 'tools/list') {
    process.stdout.write(JSON.stringify({
      jsonrpc: '2.0',
      id: msg.id,
      result: {
        tools: [
          { name: 'list_orgs' },
          { name: 'search_threads' },
          { name: 'get_thread' },
          { name: 'atuin_history' },
        ],
      },
    }) + '\\n')
    return
  }
  if (msg.method === 'tools/call') {
    const { name, arguments: args = {} } = msg.params
    if (name === 'list_orgs') {
      process.stdout.write(JSON.stringify({
        jsonrpc: '2.0', id: msg.id,
        result: { content: [{ type: 'text', text: JSON.stringify({ orgs: [{ slug: 'atuin', name: 'Atuin' }] }) }] },
      }) + '\\n')
      return
    }
    if (name === 'search_threads') {
      const hits = searchThreads(args.query, args.org_slug, args.limit)
      process.stdout.write(JSON.stringify({
        jsonrpc: '2.0', id: msg.id,
        result: { content: [{ type: 'text', text: JSON.stringify({ hits }) }] },
      }) + '\\n')
      return
    }
    if (name === 'get_thread') {
      if ('org_slug' in args) {
        process.stdout.write(JSON.stringify({
          jsonrpc: '2.0', id: msg.id,
          result: { isError: true, content: [{ type: 'text', text: 'unknown field org_slug' }] },
        }) + '\\n')
        return
      }
      const found = THREADS.find(t => t.thread_id === args.thread_id)
      const body = found ? JSON.stringify(found) : JSON.stringify({ error: 'not found' })
      process.stdout.write(JSON.stringify({
        jsonrpc: '2.0', id: msg.id,
        result: { isError: !found, content: [{ type: 'text', text: body }] },
      }) + '\\n')
      return
    }
    if (name === 'atuin_history') {
      const text = searchHistory(args.query, args.limit)
      process.stdout.write(JSON.stringify({
        jsonrpc: '2.0', id: msg.id,
        result: { content: [{ type: 'text', text }] },
      }) + '\\n')
      return
    }
  }
})
`
  writeFileSync(scriptPath, code, { encoding: 'utf8', mode: 0o755 })
}
