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

The live runner (E7b) drives real models against `cases/*.json`. It is a **pre-ship step on Lead/Root sign-off**, gated by `AKORT_EVALS_LIVE=1`, and never runs in CI.
