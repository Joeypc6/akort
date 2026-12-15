# 09 · Wave 4 runtime completions, strict model governance, unified account pools and zero-disruption updates

**Review target.** A Lead running on `claude-opus-5-5` cannot override its role chain to spawn `gpt-6.3-astra`: every agent MCP spawn tool omits raw `model`/`provider`/`effort` arguments, scarce models require an explicit 1-click Owner `Needs you` approval card, and `akortd` verifies `executed_model` against the authorized chain entry. An owner-attached cross-mission thread is read cleanly via paginated `akort.subtree_read(action="read_transcript")` (`≤ 2,000` tok/call). Settings → Routing → Accounts unifies `Local`, `CLIProxy` (live 5h/7d quota bars and per-scope cooldowns from `GET /v0/management/auth-files`), and `Custom / Local /v1` endpoints into one priority-ordered pool with zero OAuth refresh races. Clicking **Update & Restart** installs an Ed25519-signed release while live `codex`/`opencode`/`agy` hosts stay alive, `claude` sessions cleanly hibernate, and the upgraded `akortd` reattaches and resumes every active agent right where it left off (rolling back automatically to `akortd.prev` on startup failure).

This specifies Akort's Wave 4 features and consolidates all runtime completions handed off from Wave 3B/3C/Provider Adapters (extending [01](01-proto-contracts.md), [02](02-backend-daemon.md), [07](07-agent-tooling-and-mcp.md) and [08](08-coordination-server-and-mesh.md)).

---

## 1. Strict daemon-enforced model & quota governance (zero bypass)

Prompt rules never stop an agent from overriding models when a raw `delegate_task(model=...)` escape hatch exists. Akort enforces model policy structurally in `akortd` and the MCP schema:

1. **Zero `model`, `provider`, or `effort` overrides on agent MCP spawn tools:**
   - None of the built-in spawn tools (`spawn_coordinator`, `spawn_lead`, `implement`, `fanout`, `research`, `spec`, `request_spec_review`, `request_review`, `run_tests`, `delegate_custom`) accept a raw `model`, `provider_instance_id`, or `reasoning_effort` parameter. No raw `delegate_task` escape hatch exists anywhere in the agent MCP surface.
   - Every spawn resolves strictly server-side through the owner's configured `RoutingService` role chain (`Primary → Fallback 1 → Fallback 2`), applying hard cross-family filtering (`reviewer.model_family != author.model_family`) for `reviewer` and `spec_reviewer`.
2. **Owner-approval gate & quota floor for scarce / ultra-expensive models:**
   - Any model entry or custom role in Settings → Routing may set `require_owner_approval = true` (default `true` for ultra-expensive tiers such as `gpt-6.3-astra`) and/or `min_remaining_quota_pct` (refuse auto-selection when remaining 5h/7d quota falls below threshold).
   - Attempting to spawn a `require_owner_approval` target blocks launch in `WaitingOwnerApproval` and surfaces a 1-click **`Needs you`** confirmation card to the Owner (*"Allow `<model> (<effort>)`"* vs. *"Downgrade to standard `<role>` (`<primary_model>`)"*). Zero silent quota burn behind the owner's back.
3. **Executed-model verification:**
   - Every adapter records the provider-reported `executed_model` on turn receipt. `akortd` verifies `executed_model` matches the authorized chain entry (normalizing explicit aliases), logging any silent provider upgrade/downgrade into `guardrail_events` and failing closed when strict enforcement is enabled on the role.

---

## 2. Cross-agent & cross-mission transcript reading (`akort.subtree_read`)

Extend existing `akort.subtree_read` with **`action: "read_transcript"`** backed by `MissionService.ListTranscript` (`mission.proto:16`) — **zero extra built-in tools** (preserves exact 11-role counts `[19, 18, 23, 10, 10, 11, 7, 11, 9, 10, 7]`):

- **Bounded request & response:** Accepts `(agent_id | thread_id, after_ordinal?, tail?, max_tokens?)` with a daemon hard ceiling of **`≤ 2,000` tokens per call** (default `tail = 20`) and a deterministic `next_after_ordinal` cursor so Leads and Coordinators never pull a 200k transcript into their own context.
- **Service-layer authorization (`AkortDaemon::read`):**
  - `root`, `sub_coordinator`, `lead`, `fanout`: read any descendant in their own subtree.
  - `reviewer`, `spec_reviewer`, `researcher`: read-only within the same mission.
  - **Cross-mission reading:** Permitted when (a) the Owner explicitly attaches/cites another mission's `thread_id` (persisted as a scoped read-only `thread_read_grants (grantee_agent_id, target_thread_id, granted_by, expires_at)`), OR (b) `root` / `sub_coordinator` holds owner-enabled workspace-wide read permission for cross-project reference threads. Cross-mission reads are strictly read-only — never allow sending/steering/mutating a foreign mission.

---

## 3. Unified provider account pool (`Local` + `CLIProxy` + `Custom`)

Model every provider's accounts (`Claude`, `Codex`, `Antigravity`, `OpenCode`, `Local /v1`) inside **one priority-ordered pool** in **Settings → Routing → Accounts**, discriminated by `AccountSource` with strictly **one refresh owner** per account (eliminating OAuth `invalid_grant` collisions):

| `AccountSource` | Credentials & refresh owner | Execution & telemetry |
| --- | --- | --- |
| **`Local`** | Native CLI login, local API key, or OS Keychain. Local harness / Akort owns refresh. | Launches official harness directly with local session/key. |
| **`CLIProxy` (Managed Source)** | Configured once with `base_url`, proxy `api_key`, and optional `management_key` (stored strictly in OS Keychain / encrypted vault, never SQLite). **CLIProxy remains the sole OAuth refresh owner.** | Official harnesses (`claude`, `codex`, `opencode`) receive `ANTHROPIC_BASE_URL` / `OPENAI_BASE_URL` + proxy key via an explicit **single-endpoint allowlist in `egress.sock`** (never blanket `127.0.0.1/*` inside `bwrap --unshare-net`). Polls `GET /v0/management/auth-files` for live `auth_index`, Anthropic `5h`/`7d` `quota.signals` (`Utilization`, `Reset`, `Status`, `Overage-Status`), per-scope `cooldowns[]` (`scope`, `reason`, `retry_at`, `remaining_seconds`), and `PATCH /v0/management/auth-files/status` enable/disable toggles. |
| **`Custom / Local /v1`** | Operator-configured `base_url` + optional bearer `SecretRef` + TLS verification. | In-process HTTP/2 SSE (`LocalOpenAiV1`) or official-harness proxy override (LiteLLM, vLLM, Ollama, corporate gateway). |

- **Bundled priority & proactive zero-wait failover:** Operators drag-to-rank `Local`, `CLIProxy`, and `Custom` entries within the same provider pool (e.g., `CLIProxy Pool` #1 → `Local Personal` #2, or vice-versa). Because `akortd` reads CLIProxy's live `cooldowns[]` and `quota.signals`, if every CLIProxy account for a provider is cooling down, `akortd` routes directly to the next `Local` account (or Tier-2 cross-provider fallback) with **0 wasted 429 retries**, while preserving sticky cache routing (`fill-first` + `session-date-pin-days` inside CLIProxy; pack-first in Akort).
- **Optional one-time Import:** Importing accounts out of CLIProxy into Akort's native pool is strictly a **move** (import + disable in CLIProxy), never dual-active rotating OAuth tokens.

---

## 4. Signed release CI & 1-click zero-disruption in-app updater

### Signed release pipeline (`.github/workflows/release.yml`)
- Triggered on `v*` tags; builds and packages `akort-desktop`, `akortd`, and `coordination-server` across `linux-{x86_64,aarch64}`, `macos-{aarch64,x86_64}`, and `windows-x86_64` plus multi-arch OCI images for `coordination-server` and `coordination-portal`.
- Emits an **Ed25519-signed `release-manifest.json`** (`version`, `min_schema_version`, per-target `url`, `sha256`, `size_bytes`, `changelog`, `ed25519_sig`) signed strictly in CI with `AKORT_RELEASE_SIGNING_KEY`.
- Desktop and `akortd` verify SHA-256 + the embedded Akort release public key **before** staging any binary (fail-closed on mismatch or downgrade below `min_schema_version`).

### Zero-disruption 1-click update protocol
1. **Quiet background stage:** `akortd` checks the manifest on schedule (opt-out supported), downloads + verifies the staged binaries into `$STATE_DIR/updates/<version>/`, and surfaces a non-intrusive **`Update ready · vX.Y.Z`** pill in the footer/Settings.
2. **Desktop-only updates (`0 ms` agent disruption):** Swapping `akort-desktop` (GPUI) restarts only the UI process while `akortd` and all running agents continue untouched; GPUI reconnects over `$STATE_DIR/akortd.sock` and replays its event cursor seamlessly.
3. **Daemon updates (`DrainingForUpdate` + automatic continuity):**
   - Clicking **Update & Restart** transitions `akortd` to `DrainingForUpdate`: holds new launches while allowing in-flight turns to settle cleanly within the configurable grace window (`60s` default; UI offers *"Wait for active turns"* or *"Hibernate & restart now"*).
   - Multiplexed provider daemons (`codex app-server`, `opencode serve`, `agy acp`) **remain running untouched** with persisted `control_channel_uri` + `session_bind_token`.
   - Per-session `claude` CLIs hibernate cleanly (`warm → hibernated`), preserving `external_session_id`, persistent `CLAUDE_CONFIG_DIR`, `FileLock`s, and `Wave` barriers.
   - Persist `update_resume_list` (agents that were actively running or queued) in SQLite WAL, atomically swap `akortd` while preserving **`akortd.prev`**, and relaunch.
   - **Post-boot continuity & automatic rollback:** New `akortd` applies append-only migrations, runs its health self-check, executes two-phase boot (Phase 1: attempt-bound `reattach(...)` to surviving multiplexed hosts; Phase 2: auto-wake every agent in `update_resume_list` via `claude --resume` / native resume / `HandoffPacket` fallback and re-arm all `Wave` barriers and `Watcher`s). If the new binary crashes or fails migration/healthcheck within the boot watchdog window, the launcher automatically restores **`akortd.prev`** and resumes the previous version cleanly.

---

## 5. Consolidated Wave 4 runtime & UI completions

Carries forward the exact post-Wave-3 handoff items from Wave 3B, Wave 3C (`H3b`, `H4`, `H7`, `H8`), and Provider Adapters:

1. **Claude sandbox production launch:** Ship the in-sandbox `stdio↔UDS` MCP bridge (`akort-mcp-bridge`), sandbox `HTTPS_PROXY` → `egress.sock` forwarder (with explicit trusted-upstream allowlist for `CLIProxy` / `Local /v1`), per-spawn agent bearer token minting, and dedicated child PGID in `launch_contained`.
2. **Unified atomic rotation & restart delivery (`H3b`):** Single state machine per `/projects/.hz-tmp/akort-wave4-h3b-restart-handoff.md` combining atomic in-settle over-cap arming (`TurnAttempt`-keyed `on_usage`), fenced apply, and runtime restart delivery across both per-session (`claude`) and shared-host (`codex`, `opencode`, `agy`) adapters, plus `Stop` cancelling an in-flight provider turn and route-scoped `LocalOpenAiV1` TLS/credentials.
3. **Cgroup v2 automatic group lease release (`H7`):** Launch lease holders inside per-lease Linux cgroup v2 scopes and implement atomic race-free `cgroup.kill` + `cgroup.events` `populated=0` automatic quiescence (lifting Wave 3C's Owner-confirm-only interim restriction) + mid-spawn withdrawal fencing.
4. **PR forge sync (`H4`) & live eval driver (`H8`):** Wire GitHub/forge PR watcher writing `PullRequest.queue_state = MERGED` and settling `landings` intents, plus live model runner for `crates/akort-evals`.
5. **Desktop & Mobile UI polish:** Add the GPUI **Docs** view (live subsystem map, `Stale` pills, 1-click **Initialize Project Docs** via `sub_coordinator` and **Refresh Stale Docs**), Unified `Local + CLIProxy + Custom` Accounts UI with live 5h/7d bars, **`Update ready`** 1-click updater pill, and native iOS/Android ROI + Docs views.
6. **Append-only SQLite migration (`0010_wave4_updater_accounts_and_rotation.sql`):** Strictly after `0008` (Wave 3C) and `0009` (Wave 3D-1) with FNV-64 checksums — adding `thread_read_grants`, `account_sources`, `model_approval_policies`, `update_resume_list`, and atomic `rotation_attempts`.
