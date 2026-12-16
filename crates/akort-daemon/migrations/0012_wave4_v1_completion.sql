-- Wave 4 (1.0.0) completion: read grants, account pools, model approvals, updater resume, imports, DesignGate, browser bindings, F165 witness.

-- 4B §2: owner-issued, read-only grants checked against the canonical target thread id.
CREATE TABLE thread_read_grants (
  grant_id TEXT PRIMARY KEY,
  grantor_principal TEXT NOT NULL,
  grantee_kind TEXT NOT NULL CHECK (grantee_kind IN ('principal','agent')),
  grantee_id TEXT NOT NULL,
  target_thread_id TEXT NOT NULL,
  target_mission_id TEXT NOT NULL,
  created_at_ms INTEGER NOT NULL,
  revoked_at_ms INTEGER,
  revoked_by TEXT,
  CHECK ((revoked_at_ms IS NULL) = (revoked_by IS NULL))
);
CREATE UNIQUE INDEX thread_read_grants_active_idx
  ON thread_read_grants (grantee_kind, grantee_id, target_thread_id) WHERE revoked_at_ms IS NULL;
CREATE TRIGGER thread_read_grants_binding_immutable
BEFORE UPDATE ON thread_read_grants
WHEN NEW.grantor_principal IS NOT OLD.grantor_principal OR NEW.grantee_kind IS NOT OLD.grantee_kind
  OR NEW.grantee_id IS NOT OLD.grantee_id OR NEW.target_thread_id IS NOT OLD.target_thread_id
  OR NEW.target_mission_id IS NOT OLD.target_mission_id OR NEW.created_at_ms IS NOT OLD.created_at_ms
  OR (OLD.revoked_at_ms IS NOT NULL
      AND (NEW.revoked_at_ms IS NOT OLD.revoked_at_ms OR NEW.revoked_by IS NOT OLD.revoked_by))
BEGIN SELECT RAISE(ABORT, 'a read grant is immutable once issued and revocation is final'); END;

-- 4B §3: one pool per provider; secrets stay in the keychain or vault, and one enabled row per upstream account is its sole refresh owner.
CREATE TABLE account_sources (
  account_id TEXT PRIMARY KEY,
  provider TEXT NOT NULL CHECK (length(provider) > 0),
  upstream_identity TEXT NOT NULL CHECK (length(upstream_identity) > 0),
  source_kind TEXT NOT NULL CHECK (source_kind IN ('local','cliproxy','custom')),
  priority INTEGER NOT NULL CHECK (priority >= 0),
  enabled INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0,1)),
  refresh_owner TEXT NOT NULL CHECK (refresh_owner IN ('local_harness','cliproxy','none')),
  home_path TEXT,
  base_url TEXT,
  secret_ref TEXT CHECK (secret_ref IS NULL OR (length(secret_ref) <= 512
    AND (secret_ref GLOB 'keychain:?*' OR secret_ref GLOB 'vault:?*'))),
  generation INTEGER NOT NULL DEFAULT 1 CHECK (generation >= 1),
  created_at_ms INTEGER NOT NULL,
  updated_at_ms INTEGER NOT NULL,
  CHECK ((source_kind = 'local') = (refresh_owner = 'local_harness')),
  CHECK ((source_kind = 'cliproxy') = (refresh_owner = 'cliproxy')),
  CHECK ((source_kind = 'local') = (home_path IS NOT NULL)),
  CHECK ((source_kind = 'local') = (base_url IS NULL)),
  CHECK (source_kind <> 'cliproxy' OR secret_ref IS NOT NULL)
);
CREATE UNIQUE INDEX account_sources_one_refresh_owner_idx
  ON account_sources (provider, upstream_identity) WHERE enabled = 1;
CREATE INDEX account_sources_pool_idx ON account_sources (provider, priority) WHERE enabled = 1;
CREATE TRIGGER account_sources_generation_monotonic
BEFORE UPDATE OF generation ON account_sources
WHEN NEW.generation < OLD.generation
BEGIN SELECT RAISE(ABORT, 'account generation never decreases'); END;

-- 4B §1: per role/model owner-approval gate and quota floor.
CREATE TABLE model_approval_policies (
  role TEXT NOT NULL,
  model TEXT NOT NULL,
  require_owner_approval INTEGER NOT NULL CHECK (require_owner_approval IN (0,1)),
  min_remaining_quota_pct INTEGER CHECK (min_remaining_quota_pct IS NULL
    OR min_remaining_quota_pct BETWEEN 0 AND 100),
  policy_revision INTEGER NOT NULL CHECK (policy_revision >= 1),
  updated_at_ms INTEGER NOT NULL,
  PRIMARY KEY (role, model)
);

-- An approval covers exactly one resolved spawn tuple; any change to the tuple needs a new approval.
CREATE TABLE model_approval_bindings (
  approval_id TEXT PRIMARY KEY,
  route_spec TEXT NOT NULL,
  selected_model TEXT NOT NULL,
  reasoning_effort TEXT NOT NULL,
  account_id TEXT NOT NULL,
  account_generation INTEGER NOT NULL CHECK (account_generation >= 1),
  policy_revision INTEGER NOT NULL CHECK (policy_revision >= 1),
  state TEXT NOT NULL CHECK (state IN ('pending','approved','denied','used')),
  requested_at_ms INTEGER NOT NULL,
  decided_at_ms INTEGER,
  decided_by TEXT,
  used_at_ms INTEGER,
  CHECK ((state = 'pending') = (decided_at_ms IS NULL)),
  CHECK ((state = 'pending') = (decided_by IS NULL)),
  CHECK ((state = 'used') = (used_at_ms IS NOT NULL))
);
CREATE UNIQUE INDEX model_approval_bindings_live_idx
  ON model_approval_bindings (route_spec, selected_model, reasoning_effort, account_id,
                              account_generation, policy_revision)
  WHERE state IN ('pending','approved');
CREATE TRIGGER model_approval_bindings_tuple_immutable
BEFORE UPDATE OF route_spec, selected_model, reasoning_effort, account_id, account_generation,
  policy_revision ON model_approval_bindings
BEGIN SELECT RAISE(ABORT, 'an approval binding tuple is immutable'); END;
CREATE TRIGGER model_approval_bindings_transition
BEFORE UPDATE OF state ON model_approval_bindings
WHEN NEW.state IS NOT OLD.state
 AND NOT ((OLD.state = 'pending' AND NEW.state IN ('approved','denied'))
          OR (OLD.state = 'approved' AND NEW.state = 'used'))
BEGIN SELECT RAISE(ABORT, 'approval bindings move pending -> approved|denied -> used only'); END;

-- 4C §4: the updater resume list; activation commit and each resume are one-way, so a replay never runs a turn twice.
CREATE TABLE update_activations (
  update_id TEXT PRIMARY KEY,
  listed_at_ms INTEGER NOT NULL,
  activation_committed INTEGER NOT NULL DEFAULT 0 CHECK (activation_committed IN (0,1)),
  activation_committed_at_ms INTEGER,
  CHECK ((activation_committed = 1) = (activation_committed_at_ms IS NOT NULL))
);
CREATE TRIGGER update_activations_commit_final
BEFORE UPDATE ON update_activations
WHEN OLD.activation_committed = 1
BEGIN SELECT RAISE(ABORT, 'a committed activation is final'); END;

CREATE TABLE update_resume_list (
  update_id TEXT NOT NULL REFERENCES update_activations (update_id) ON DELETE CASCADE,
  agent_id TEXT NOT NULL,
  listed_at_ms INTEGER NOT NULL,
  resumed_at_ms INTEGER,
  PRIMARY KEY (update_id, agent_id)
);
CREATE TRIGGER update_resume_list_resume_once
BEFORE UPDATE ON update_resume_list
WHEN OLD.resumed_at_ms IS NOT NULL
BEGIN SELECT RAISE(ABORT, 'an agent resumes once per update'); END;

-- 4B §3: account rotation and failover attempts.
CREATE TABLE rotation_attempts (
  attempt_id TEXT PRIMARY KEY,
  agent_id TEXT NOT NULL,
  provider TEXT NOT NULL,
  from_account_id TEXT,
  to_account_id TEXT,
  reason TEXT NOT NULL CHECK (length(reason) BETWEEN 1 AND 256),
  outcome TEXT NOT NULL CHECK (outcome IN ('pending','switched','exhausted','failed')),
  started_at_ms INTEGER NOT NULL,
  finished_at_ms INTEGER,
  CHECK ((outcome = 'pending') = (finished_at_ms IS NULL))
);
CREATE INDEX rotation_attempts_agent_idx ON rotation_attempts (agent_id, started_at_ms);

-- 4B §4: Import pipeline Preview -> Stage -> Commit -> Remove, cancellable until committed.
CREATE TABLE import_sessions (
  import_id TEXT PRIMARY KEY,
  actor TEXT NOT NULL,
  source_kind TEXT NOT NULL CHECK (source_kind IN ('repo','session')),
  source_path TEXT NOT NULL,
  state TEXT NOT NULL CHECK (state IN ('previewed','staged','committed','cancelled','removed')),
  preview BLOB,
  created_at_ms INTEGER NOT NULL,
  updated_at_ms INTEGER NOT NULL
);
CREATE TRIGGER import_sessions_transition
BEFORE UPDATE OF state ON import_sessions
WHEN NEW.state IS NOT OLD.state
 AND NOT ((OLD.state = 'previewed' AND NEW.state IN ('staged','cancelled'))
          OR (OLD.state = 'staged' AND NEW.state IN ('committed','cancelled'))
          OR (OLD.state = 'committed' AND NEW.state = 'removed'))
BEGIN SELECT RAISE(ABORT, 'import sessions move previewed -> staged -> committed -> removed'); END;

-- 4F §1-3: a DesignArtifact revision per plan node and its DesignGate decision.
CREATE TABLE design_approvals (
  plan_id TEXT NOT NULL,
  node_id TEXT NOT NULL,
  revision INTEGER NOT NULL CHECK (revision >= 1),
  artifact_kind TEXT CHECK (artifact_kind IS NULL OR artifact_kind IN ('akort_design','external_fig')),
  artifact_ref TEXT,
  content_digest TEXT,
  gate_state TEXT NOT NULL CHECK (gate_state IN ('pending','approved','revise','waived')),
  approver TEXT,
  decided_at_ms INTEGER,
  waiver_reason TEXT CHECK (waiver_reason IS NULL OR length(CAST(waiver_reason AS BLOB)) BETWEEN 1 AND 1024),
  created_at_ms INTEGER NOT NULL,
  PRIMARY KEY (plan_id, node_id, revision),
  CHECK ((artifact_kind IS NULL) = (artifact_ref IS NULL)),
  CHECK ((artifact_kind IS NULL) = (content_digest IS NULL)),
  CHECK (gate_state = 'waived' OR artifact_kind IS NOT NULL),
  CHECK (artifact_kind IS NOT 'akort_design' OR artifact_ref GLOB '*.akort.design.json'),
  CHECK ((gate_state = 'pending') = (approver IS NULL)),
  CHECK ((gate_state = 'pending') = (decided_at_ms IS NULL)),
  CHECK ((gate_state = 'waived') = (waiver_reason IS NOT NULL))
);
CREATE TRIGGER design_approvals_artifact_immutable
BEFORE UPDATE OF artifact_kind, artifact_ref, content_digest ON design_approvals
BEGIN SELECT RAISE(ABORT, 'a design revision is immutable; record a new revision'); END;

-- 4E §3: per-call browser binding; a changed tab, frame or document never inherits a grant.
CREATE TABLE browser_tab_policies (
  binding_id TEXT PRIMARY KEY,
  actor TEXT NOT NULL,
  mission_id TEXT NOT NULL,
  profile_id TEXT NOT NULL,
  tab_id TEXT NOT NULL,
  frame_id TEXT NOT NULL,
  document_id TEXT NOT NULL,
  origin TEXT NOT NULL,
  attachment TEXT NOT NULL CHECK (attachment IN ('akort_tab_group','user_attached')),
  external_origin_approval TEXT NOT NULL
    CHECK (external_origin_approval IN ('not_required','pending','approved','denied')),
  created_at_ms INTEGER NOT NULL,
  revoked_at_ms INTEGER
);
CREATE UNIQUE INDEX browser_tab_policies_active_idx
  ON browser_tab_policies (actor, mission_id, profile_id, tab_id, frame_id, document_id, origin)
  WHERE revoked_at_ms IS NULL;
CREATE TRIGGER browser_tab_policies_binding_immutable
BEFORE UPDATE OF actor, mission_id, profile_id, tab_id, frame_id, document_id, origin, attachment
  ON browser_tab_policies
BEGIN SELECT RAISE(ABORT, 'a browser binding is immutable; revoke and bind again'); END;

-- F165: the red-before-green witness, one immutable row per lane attempt.
CREATE TABLE lane_completion_witnesses (
  plan_id TEXT NOT NULL,
  node_id TEXT NOT NULL,
  attempt INTEGER NOT NULL CHECK (attempt >= 1),
  test_command TEXT NOT NULL CHECK (length(CAST(test_command AS BLOB)) BETWEEN 1 AND 4096),
  test_ids TEXT NOT NULL CHECK (json_valid(test_ids) AND json_type(test_ids) = 'array'
    AND length(CAST(test_ids AS BLOB)) <= 65536),
  red_at_sha TEXT NOT NULL CHECK (length(red_at_sha) IN (40,64) AND red_at_sha NOT GLOB '*[^0-9a-f]*'),
  red_exit_code INTEGER NOT NULL CHECK (red_exit_code <> 0),
  red_output_digest TEXT NOT NULL CHECK (length(red_output_digest) > 0),
  red_excerpt TEXT NOT NULL CHECK (length(CAST(red_excerpt AS BLOB)) <= 4096),
  green_at_sha TEXT NOT NULL CHECK (length(green_at_sha) IN (40,64) AND green_at_sha NOT GLOB '*[^0-9a-f]*'),
  green_exit_code INTEGER NOT NULL CHECK (green_exit_code = 0),
  green_output_digest TEXT NOT NULL CHECK (length(green_output_digest) > 0),
  green_excerpt TEXT NOT NULL CHECK (length(CAST(green_excerpt AS BLOB)) <= 4096),
  head_sha TEXT NOT NULL CHECK (length(head_sha) IN (40,64) AND head_sha NOT GLOB '*[^0-9a-f]*'),
  diffstat TEXT NOT NULL CHECK (length(CAST(diffstat AS BLOB)) <= 16384),
  tests_passed INTEGER NOT NULL CHECK (tests_passed >= 0),
  tests_failed INTEGER NOT NULL CHECK (tests_failed >= 0),
  recorded_at INTEGER NOT NULL,
  PRIMARY KEY (plan_id, node_id, attempt)
);
CREATE TRIGGER lane_completion_witnesses_immutable
BEFORE UPDATE ON lane_completion_witnesses
BEGIN SELECT RAISE(ABORT, 'a lane completion witness is immutable'); END;
