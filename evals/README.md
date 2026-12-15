# Akort evals

Evals check the model-facing surface of `akortd`: the MCP tool catalog, the role instructions and the delta preamble.

## Structural suite (deterministic, runs in CI)

No network and no models. It drives the real `akort-daemon` catalog and preamble code.

```sh
RUSTUP_TOOLCHAIN=1.100.1 cargo test -p akort-evals
# per-role schema-token table and headroom:
RUSTUP_TOOLCHAIN=1.100.1 cargo test -p akort-evals schema_tokens -- --nocapture
```

Every case runs for the 11 built-in roles across the launch adapters `claude, codex, opencode, antigravity, local-v1`.

| Test | Assertion |
| --- | --- |
| `tools_list_matches_the_hand_transcribed_list_for_every_role_and_adapter` | `tools/list` names equal the set in `cases/role_tools.json` (hand-transcribed from `docs/architecture/07-agent-tooling-and-mcp.md` lines 35-66, not generated from the catalog). Counts must be `[19,18,23,10,10,11,7,11,9,10,7]`. |
| `every_instruction_section_is_under_the_hard_byte_limit` | Each instruction section is under 4,000 bytes (the `mcp::preamble` constants), even with 400 owned files in the session context. |
| `schema_tokens_stay_under_the_role_caps` | Schema tokens (serialized `tools/list` bytes / 4) are at most 1,500 for narrow roles and 2,800 for `root`, `sub_coordinator` and `lead`. |
| `delta_preamble_stays_within_the_token_cap` | A delta preamble built from a seeded ledger with 45 normal events and a critical event is at most 512 tokens. |
| `turn_one_header_carries_no_doc_bodies` | The Turn-1 header holds at most a 60-token `matching_doc_ids` pointer, with no doc body and no role catalog. |
| `review_submit_has_no_free_text_verdict` | `review_submit.verdict` is the enum `approve / request_changes / reject`, and no free-text verdict-like field exists anywhere in the schema. |

When a tool is added or removed from a role, update `cases/role_tools.json` by hand from the architecture table. The test fails on any drift.

## Behavioural suite (live, not CI)

The live runner drives real models against the JSON cases in `cases/*.json` (those with `"kind": "behavioral"`). It is a **pre-ship step on Lead/Root sign-off**, gated by `AKORT_EVALS_LIVE=1`, and never runs in CI or `cargo test`.

```sh
# validate every case structurally (tools, actions, issue codes, grader self-check) and open an isolated daemon once
AKORT_EVALS_LIVE=1 cargo run -p akort-evals --bin live -- --dry-run
# run for real
AKORT_EVALS_LIVE=1 AKORT_EVALS_CHEAP_MODEL=<cheapest capable> AKORT_EVALS_MODELS=<target>,<target> \
  cargo run -p akort-evals --bin live -- [--case <name>] [--model <key>]
```

Prefix cargo with `RUSTUP_TOOLCHAIN=1.100.1` in this repo.

| Input | Meaning |
| --- | --- |
| `AKORT_EVALS_LIVE=1` | Required. Without it the runner prints why and exits 2 before doing anything. |
| `AKORT_EVALS_CHEAP_MODEL` | The cheapest capable model, always run first. |
| `AKORT_EVALS_MODELS` | Comma-separated target models. |
| `--model <key>` (repeatable) | Replaces both env lists. |
| `--case <name>` (repeatable) | Run only these cases. |
| `--dry-run` | Validate only; needs no models. |

Exit codes: `0` all pass or dry-run ok, `1` a case failed or is invalid, `2` gate or usage error, `3` blocked because no model driver is wired. Any non-zero exit blocks shipping. A run writes `target/akort-evals/live-<ts>.json`.

Each case and model runs against a fresh daemon with state in a temp dir (never `~/.t3/userdata` or a user state dir) and is graded by typed assertions:

| Case | Role | Checks |
| --- | --- | --- |
| `delegate_requires_stages` | lead | Stages are declared before `implement`; the first incomplete completion is a nudge, then completion succeeds. |
| `review_typed_followups` | reviewer | One `review_submit` with the enum verdict and typed `follow_ups`, no free-text verdict. |
| `grant_and_lease_discipline` | implementer | Asks the parent for out-of-slice files; holds the lease only around the shared resource. |
| `delta_handoff_comprehension` | lead | Acts on the critical delta event without asking the parent to restate it. |
| `nudge_convergence` | lead | After `lead_delegation_nudge` converges on delegating, with capped retries. |
| `scope_rotation_no_reask` | lead | After rotation continues from the `LeadScope` ledger without re-asking. |
| `docs_query_first` | implementer | `docs for_files` then a bounded `read` before editing. |
| `docs_init_two_stage` | sub_coordinator | One structural researcher, then one doc-audit lead per core system, then `overview.md`. |

Case fields: `role`, `turns[].say`, and `expect` with `sequence` (ordered subsequence of calls; each step matches `tool`, `action`, `outcome` of `accepted`/`rejected`/`nudged`, `code`, and `args_match` JSON pointers), `forbidden` (same matcher, optionally `before_step: n` meaning before sequence step `n` is matched), `max_calls` (`tool` or `tool:action` caps) and `no_free_text_verdict`.

**Driver status.** The runner calls a `ModelDriver` trait. No usable driver exists yet: the harness (`RuntimeAdapter`, `ClaudeCli`) launches provider CLIs but exposes no scriptable per-model prompt-to-MCP-call loop, so the shipped driver is a documented stub and a real run exits 3. Implementing the driver is a post-merge harness dependency. Until then `--dry-run` is the only runnable mode.
