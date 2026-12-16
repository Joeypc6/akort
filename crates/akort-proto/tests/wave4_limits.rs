// SPDX-License-Identifier: AGPL-3.0-only

use akort_proto::{
    ConversionError, MAX_ARTIFACT_CHUNK_BYTES, MAX_ATTACHMENT_METADATA_BYTES,
    MAX_ATTACHMENTS_PER_ITEM, MAX_DESIGN_WAIVER_REASON_BYTES, MAX_DIFFSTAT_BYTES,
    MAX_SECRET_REF_BYTES, MAX_TEST_COMMAND_BYTES, MAX_TEST_EXCERPT_BYTES, MAX_TEST_IDS_JSON_BYTES,
    MAX_TRANSCRIPT_READ_ITEMS, MAX_TRANSCRIPT_READ_TOKENS, v1, validate_account_source,
    validate_attach_design, validate_attachments, validate_lane_attestation,
    validate_model_approval_policy, validate_red_before_green, validate_transcript_read,
    validate_waive_design_gate,
};
use prost::Message;

const DIGEST: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

fn attachment(id: &str) -> v1::Attachment {
    v1::Attachment {
        id: id.into(),
        media_type: "image/png".into(),
        byte_size: 4_096,
        sha256: DIGEST.into(),
        name: "shot.png".into(),
        width: Some(800),
        height: Some(600),
        artifact: Some(v1::Ref {
            kind: "artifact".into(),
            id: format!("art-{id}"),
            ..Default::default()
        }),
    }
}

#[test]
fn attachment_limits_are_the_contract_values() {
    assert_eq!(MAX_ATTACHMENTS_PER_ITEM, 16);
    assert_eq!(MAX_ATTACHMENT_METADATA_BYTES, 1_024);
    assert_eq!(MAX_TRANSCRIPT_READ_TOKENS, 2_000);
    assert_eq!(MAX_TRANSCRIPT_READ_ITEMS, 64);
    assert_eq!(MAX_TEST_EXCERPT_BYTES, 4_096);
    assert_eq!(MAX_TEST_COMMAND_BYTES, 4_096);
    assert_eq!(MAX_TEST_IDS_JSON_BYTES, 65_536);
    assert_eq!(MAX_DIFFSTAT_BYTES, 16_384);
    assert_eq!(MAX_SECRET_REF_BYTES, 512);
    assert_eq!(MAX_DESIGN_WAIVER_REASON_BYTES, 1_024);
    assert_eq!(MAX_ARTIFACT_CHUNK_BYTES, 256 * 1024);
}

#[test]
fn attachments_within_limits_pass_and_round_trip_through_transcript_items() {
    let attachments: Vec<_> = (0..MAX_ATTACHMENTS_PER_ITEM)
        .map(|i| attachment(&format!("a{i}")))
        .collect();
    assert_eq!(validate_attachments(&attachments), Ok(()));
    let item = v1::TranscriptItem {
        thread_id: "t".into(),
        ordinal: 3,
        attachments: attachments.clone(),
        ..Default::default()
    };
    let decoded = v1::TranscriptItem::decode(item.encode_to_vec().as_slice()).unwrap();
    assert_eq!(decoded.attachments, attachments);
    let event = v1::Event {
        change: Some(v1::event::Change::TranscriptItem(item.clone())),
        ..Default::default()
    };
    let decoded = v1::Event::decode(event.encode_to_vec().as_slice()).unwrap();
    assert_eq!(
        decoded.change,
        Some(v1::event::Change::TranscriptItem(item))
    );
}

#[test]
fn too_many_attachments_are_rejected() {
    let attachments: Vec<_> = (0..=MAX_ATTACHMENTS_PER_ITEM)
        .map(|i| attachment(&format!("a{i}")))
        .collect();
    assert_eq!(
        validate_attachments(&attachments),
        Err(ConversionError::AboveMaximum {
            field: "attachments",
            value: (MAX_ATTACHMENTS_PER_ITEM + 1) as u64,
            max: MAX_ATTACHMENTS_PER_ITEM as u64,
        })
    );
}

#[test]
fn oversized_attachment_metadata_is_rejected() {
    let mut big = attachment("a");
    big.name = "n".repeat(MAX_ATTACHMENT_METADATA_BYTES);
    let size = big.encoded_len() as u64;
    assert_eq!(
        validate_attachments(&[big]),
        Err(ConversionError::AboveMaximum {
            field: "attachments.metadata_bytes",
            value: size,
            max: MAX_ATTACHMENT_METADATA_BYTES as u64,
        })
    );
}

#[test]
fn attachment_identity_digest_and_artifact_are_required() {
    let mut missing_id = attachment("a");
    missing_id.id.clear();
    assert_eq!(
        validate_attachments(&[missing_id]),
        Err(ConversionError::Missing {
            field: "attachments.id"
        })
    );
    let mut missing_type = attachment("a");
    missing_type.media_type.clear();
    assert_eq!(
        validate_attachments(&[missing_type]),
        Err(ConversionError::Missing {
            field: "attachments.media_type"
        })
    );
    let mut no_artifact = attachment("a");
    no_artifact.artifact = None;
    assert_eq!(
        validate_attachments(&[no_artifact]),
        Err(ConversionError::Missing {
            field: "attachments.artifact"
        })
    );
    for bad in ["", "sha256:00", &DIGEST.to_uppercase(), &DIGEST[1..]] {
        let mut digest = attachment("a");
        digest.sha256 = bad.into();
        assert!(
            matches!(
                validate_attachments(&[digest]),
                Err(ConversionError::Invalid {
                    field: "attachments.sha256",
                    ..
                })
            ),
            "{bad:?} must be rejected"
        );
    }
    let duplicate = [attachment("a"), attachment("a")];
    assert!(matches!(
        validate_attachments(&duplicate),
        Err(ConversionError::Invalid {
            field: "attachments.id",
            ..
        })
    ));
}

#[test]
fn transcript_read_bounds_cap_tokens_items_and_tail() {
    let ok = v1::TranscriptReadBounds {
        start: Some(v1::transcript_read_bounds::Start::Tail(
            MAX_TRANSCRIPT_READ_ITEMS,
        )),
        max_tokens: Some(MAX_TRANSCRIPT_READ_TOKENS),
        max_items: Some(MAX_TRANSCRIPT_READ_ITEMS),
    };
    assert_eq!(validate_transcript_read(&ok), Ok(()));
    assert_eq!(
        validate_transcript_read(&v1::TranscriptReadBounds::default()),
        Ok(())
    );
    let after = v1::TranscriptReadBounds {
        start: Some(v1::transcript_read_bounds::Start::AfterOrdinal(41)),
        ..Default::default()
    };
    assert_eq!(validate_transcript_read(&after), Ok(()));

    let tokens = v1::TranscriptReadBounds {
        max_tokens: Some(MAX_TRANSCRIPT_READ_TOKENS + 1),
        ..Default::default()
    };
    assert_eq!(
        validate_transcript_read(&tokens),
        Err(ConversionError::AboveMaximum {
            field: "max_tokens",
            value: 2_001,
            max: 2_000
        })
    );
    let items = v1::TranscriptReadBounds {
        max_items: Some(MAX_TRANSCRIPT_READ_ITEMS + 1),
        ..Default::default()
    };
    assert_eq!(
        validate_transcript_read(&items),
        Err(ConversionError::AboveMaximum {
            field: "max_items",
            value: 65,
            max: 64
        })
    );
    let tail = v1::TranscriptReadBounds {
        start: Some(v1::transcript_read_bounds::Start::Tail(
            MAX_TRANSCRIPT_READ_ITEMS + 1,
        )),
        ..Default::default()
    };
    assert_eq!(
        validate_transcript_read(&tail),
        Err(ConversionError::AboveMaximum {
            field: "tail",
            value: 65,
            max: 64
        })
    );
    for zero in [
        v1::TranscriptReadBounds {
            max_tokens: Some(0),
            ..Default::default()
        },
        v1::TranscriptReadBounds {
            max_items: Some(0),
            ..Default::default()
        },
        v1::TranscriptReadBounds {
            start: Some(v1::transcript_read_bounds::Start::Tail(0)),
            ..Default::default()
        },
    ] {
        assert!(matches!(
            validate_transcript_read(&zero),
            Err(ConversionError::BelowMinimum { min: 1, .. })
        ));
    }
}

fn red_before_green() -> v1::RedBeforeGreen {
    v1::RedBeforeGreen {
        test_command: "cargo test -p akort-proto".into(),
        test_ids: vec!["wave4_limits::red".into()],
        red_at_sha: "a".repeat(40),
        red_exit_code: 101,
        red_output_digest: DIGEST.into(),
        red_excerpt: "assertion failed".into(),
        green_at_sha: "b".repeat(40),
        green_exit_code: 0,
        green_output_digest: DIGEST.into(),
        green_excerpt: "test result: ok".into(),
    }
}

#[test]
fn red_before_green_requires_a_real_failure_then_a_pass_with_bounded_excerpts() {
    assert_eq!(validate_red_before_green(&red_before_green()), Ok(()));
    let mut boundary = red_before_green();
    boundary.red_excerpt = "x".repeat(MAX_TEST_EXCERPT_BYTES);
    boundary.green_excerpt = "y".repeat(MAX_TEST_EXCERPT_BYTES);
    assert_eq!(validate_red_before_green(&boundary), Ok(()));

    let mut red_long = red_before_green();
    red_long.red_excerpt = "é".repeat(MAX_TEST_EXCERPT_BYTES / 2 + 1);
    assert_eq!(
        validate_red_before_green(&red_long),
        Err(ConversionError::AboveMaximum {
            field: "red_excerpt",
            value: 4_098,
            max: 4_096
        })
    );
    let mut green_long = red_before_green();
    green_long.green_excerpt = "y".repeat(MAX_TEST_EXCERPT_BYTES + 1);
    assert_eq!(
        validate_red_before_green(&green_long),
        Err(ConversionError::AboveMaximum {
            field: "green_excerpt",
            value: 4_097,
            max: 4_096
        })
    );
    let mut never_red = red_before_green();
    never_red.red_exit_code = 0;
    assert!(matches!(
        validate_red_before_green(&never_red),
        Err(ConversionError::Invalid {
            field: "red_exit_code",
            ..
        })
    ));
    let mut never_green = red_before_green();
    never_green.green_exit_code = 1;
    assert!(matches!(
        validate_red_before_green(&never_green),
        Err(ConversionError::Invalid {
            field: "green_exit_code",
            ..
        })
    ));
    let mut no_command = red_before_green();
    no_command.test_command.clear();
    assert_eq!(
        validate_red_before_green(&no_command),
        Err(ConversionError::Missing {
            field: "test_command"
        })
    );
    let mut long_command = red_before_green();
    long_command.test_command = "c".repeat(MAX_TEST_COMMAND_BYTES + 1);
    assert_eq!(
        validate_red_before_green(&long_command),
        Err(ConversionError::AboveMaximum {
            field: "test_command",
            value: 4_097,
            max: 4_096
        })
    );
    let mut no_digest = red_before_green();
    no_digest.green_output_digest.clear();
    assert_eq!(
        validate_red_before_green(&no_digest),
        Err(ConversionError::Missing {
            field: "green_output_digest"
        })
    );
    let mut sha256_commit = red_before_green();
    sha256_commit.green_at_sha = "c".repeat(64);
    assert_eq!(validate_red_before_green(&sha256_commit), Ok(()));
    for bad in [
        String::new(),
        "a".repeat(39),
        "a".repeat(41),
        "A".repeat(40),
        "g".repeat(40),
    ] {
        let mut red = red_before_green();
        red.red_at_sha = bad.clone();
        assert!(
            matches!(
                validate_red_before_green(&red),
                Err(ConversionError::Invalid {
                    field: "red_at_sha",
                    ..
                })
            ),
            "red_at_sha {bad:?}"
        );
        let mut green = red_before_green();
        green.green_at_sha = bad.clone();
        assert!(
            matches!(
                validate_red_before_green(&green),
                Err(ConversionError::Invalid {
                    field: "green_at_sha",
                    ..
                })
            ),
            "green_at_sha {bad:?}"
        );
    }
}

#[test]
fn test_ids_are_capped_by_their_compact_json_size() {
    let mut fits = red_before_green();
    fits.test_ids = vec!["t".repeat(MAX_TEST_IDS_JSON_BYTES - 4)];
    assert_eq!(validate_red_before_green(&fits), Ok(()));
    let mut over = red_before_green();
    over.test_ids = vec!["t".repeat(MAX_TEST_IDS_JSON_BYTES - 3)];
    assert_eq!(
        validate_red_before_green(&over),
        Err(ConversionError::AboveMaximum {
            field: "test_ids",
            value: 65_537,
            max: 65_536
        })
    );
    let mut escaped = red_before_green();
    escaped.test_ids = vec!["\"".repeat(MAX_TEST_IDS_JSON_BYTES / 2), "\u{1}".into()];
    let brackets_quotes_comma = 2 + 2 + 2 + 1;
    assert_eq!(
        validate_red_before_green(&escaped),
        Err(ConversionError::AboveMaximum {
            field: "test_ids",
            value: 65_536 + 6 + brackets_quotes_comma,
            max: 65_536
        })
    );
}

fn attestation() -> v1::LaneAttestation {
    v1::LaneAttestation {
        head_sha: "d".repeat(40),
        diffstat: " 2 files changed, 10 insertions(+)".into(),
        tests_passed: 8,
        tests_failed: 0,
        recorded_at: None,
        red_before_green: Some(red_before_green()),
    }
}

#[test]
fn lane_attestation_mirrors_the_witness_checks() {
    assert_eq!(validate_lane_attestation(&attestation()), Ok(()));
    let mut without_record = attestation();
    without_record.red_before_green = None;
    assert_eq!(validate_lane_attestation(&without_record), Ok(()));
    let mut head = attestation();
    head.head_sha = "z".repeat(40);
    assert!(matches!(
        validate_lane_attestation(&head),
        Err(ConversionError::Invalid {
            field: "head_sha",
            ..
        })
    ));
    let mut diffstat = attestation();
    diffstat.diffstat = "d".repeat(MAX_DIFFSTAT_BYTES + 1);
    assert_eq!(
        validate_lane_attestation(&diffstat),
        Err(ConversionError::AboveMaximum {
            field: "diffstat",
            value: 16_385,
            max: 16_384
        })
    );
    let mut nested = attestation();
    nested.red_before_green.as_mut().unwrap().red_exit_code = 0;
    assert!(matches!(
        validate_lane_attestation(&nested),
        Err(ConversionError::Invalid {
            field: "red_exit_code",
            ..
        })
    ));
}

fn source(kind: v1::AccountSourceKind, owner: v1::AccountRefreshOwner) -> v1::AccountSource {
    v1::AccountSource {
        r#ref: Some(v1::Ref {
            kind: "account".into(),
            id: "acct-1".into(),
            ..Default::default()
        }),
        kind: Some(kind as i32),
        harness_key: "claude".into(),
        label: "Work".into(),
        priority: 0,
        enabled: true,
        base_url: None,
        secret_ref: None,
        upstream_identity: "me@example.test".into(),
        refresh_owner: Some(owner as i32),
        home_path: None,
        generation: 1,
    }
}

#[test]
fn account_sources_mirror_the_pool_checks() {
    use v1::{AccountRefreshOwner as Owner, AccountSourceKind as Kind};
    let mut local = source(Kind::Local, Owner::LocalHarness);
    local.home_path = Some("/state/accounts/claude/acct-1".into());
    assert_eq!(validate_account_source(&local), Ok(()));
    let mut cliproxy = source(Kind::Cliproxy, Owner::Cliproxy);
    cliproxy.base_url = Some("https://proxy.example.test".into());
    cliproxy.secret_ref = Some("keychain:akort/cliproxy".into());
    assert_eq!(validate_account_source(&cliproxy), Ok(()));
    let mut custom = source(Kind::Custom, Owner::None);
    custom.base_url = Some("http://127.0.0.1:8000/v1".into());
    custom.secret_ref = Some("vault:llm/key".into());
    assert_eq!(validate_account_source(&custom), Ok(()));
    let mut keyless_custom = custom.clone();
    keyless_custom.secret_ref = None;
    assert_eq!(validate_account_source(&keyless_custom), Ok(()));

    let invalid = |source: &v1::AccountSource, field: &str| {
        assert!(
            matches!(validate_account_source(source), Err(ConversionError::Invalid { field: f, .. } | ConversionError::Missing { field: f }) if f == field),
            "{field}: {:?}",
            validate_account_source(source)
        );
    };
    let mut wrong_owner = local.clone();
    wrong_owner.refresh_owner = Some(Owner::Cliproxy as i32);
    invalid(&wrong_owner, "refresh_owner");
    let mut custom_owned = custom.clone();
    custom_owned.refresh_owner = Some(Owner::LocalHarness as i32);
    invalid(&custom_owned, "refresh_owner");
    let mut homeless = local.clone();
    homeless.home_path = None;
    invalid(&homeless, "home_path");
    let mut remote_home = custom.clone();
    remote_home.home_path = Some("/x".into());
    invalid(&remote_home, "home_path");
    let mut local_url = local.clone();
    local_url.base_url = Some("https://x".into());
    invalid(&local_url, "base_url");
    let mut secretless_proxy = cliproxy.clone();
    secretless_proxy.secret_ref = None;
    invalid(&secretless_proxy, "secret_ref");
    for raw in [
        "sk-ant-raw-key",
        "keychain:",
        "env:KEY",
        &format!("vault:{}", "k".repeat(MAX_SECRET_REF_BYTES)),
    ] {
        let mut leaked = custom.clone();
        leaked.secret_ref = Some(raw.into());
        invalid(&leaked, "secret_ref");
    }
    let mut anonymous = local.clone();
    anonymous.upstream_identity.clear();
    invalid(&anonymous, "upstream_identity");
    let mut providerless = local.clone();
    providerless.harness_key.clear();
    invalid(&providerless, "harness_key");
    let mut unknown = local.clone();
    unknown.kind = Some(9);
    assert_eq!(
        validate_account_source(&unknown),
        Err(ConversionError::UnknownEnum {
            field: "kind",
            value: 9
        })
    );
    let mut ownerless = local.clone();
    ownerless.refresh_owner = None;
    assert_eq!(
        validate_account_source(&ownerless),
        Err(ConversionError::Missing {
            field: "refresh_owner"
        })
    );
}

#[test]
fn model_approval_policies_are_keyed_by_role_and_model_with_a_percent_floor() {
    let policy = |role: &str, model: &str, pct: Option<u32>| v1::ModelApprovalPolicy {
        role_key: role.into(),
        model_key: model.into(),
        require_owner_approval: true,
        min_remaining_quota_pct: pct,
        policy_revision: 1,
    };
    assert_eq!(
        validate_model_approval_policy(&policy("implementer", "gpt-6.3-astra", Some(100))),
        Ok(())
    );
    assert_eq!(
        validate_model_approval_policy(&policy("implementer", "gpt-6.3-astra", None)),
        Ok(())
    );
    assert_eq!(
        validate_model_approval_policy(&policy("implementer", "gpt-6.3-astra", Some(101))),
        Err(ConversionError::AboveMaximum {
            field: "min_remaining_quota_pct",
            value: 101,
            max: 100
        })
    );
    assert_eq!(
        validate_model_approval_policy(&policy("", "m", None)),
        Err(ConversionError::Missing { field: "role_key" })
    );
    assert_eq!(
        validate_model_approval_policy(&policy("r", "", None)),
        Err(ConversionError::Missing { field: "model_key" })
    );
}

#[test]
fn design_waivers_need_a_bounded_reason() {
    let waive = |reason: String| v1::WaiveDesignGateRequest { meta: None, reason };
    assert_eq!(validate_waive_design_gate(&waive("hotfix".into())), Ok(()));
    assert_eq!(
        validate_waive_design_gate(&waive("r".repeat(MAX_DESIGN_WAIVER_REASON_BYTES))),
        Ok(())
    );
    assert_eq!(
        validate_waive_design_gate(&waive(String::new())),
        Err(ConversionError::Missing { field: "reason" })
    );
    assert_eq!(
        validate_waive_design_gate(&waive("r".repeat(MAX_DESIGN_WAIVER_REASON_BYTES + 1))),
        Err(ConversionError::AboveMaximum {
            field: "reason",
            value: 1_025,
            max: 1_024
        })
    );
}

#[test]
fn attach_design_accepts_a_relative_design_file_or_an_external_ref() {
    use v1::attach_design_request::Source;
    let request = |source: Option<Source>, digest: &str| v1::AttachDesignRequest {
        meta: None,
        source,
        content_digest: digest.into(),
    };
    assert_eq!(
        validate_attach_design(&request(
            Some(Source::Path("ui/home.akort.design.json".into())),
            DIGEST
        )),
        Ok(())
    );
    assert_eq!(
        validate_attach_design(&request(
            Some(Source::ExternalRef("figma:file/abc.fig".into())),
            DIGEST
        )),
        Ok(())
    );
    assert_eq!(
        validate_attach_design(&request(None, DIGEST)),
        Err(ConversionError::Missing { field: "source" })
    );
    for bad in [
        "ui/home.json",
        "/abs/home.akort.design.json",
        "../up.akort.design.json",
        "a/../b.akort.design.json",
        ".akort.design.json",
    ] {
        assert!(
            matches!(
                validate_attach_design(&request(Some(Source::Path(bad.into())), DIGEST)),
                Err(ConversionError::Invalid { field: "path", .. })
            ),
            "{bad:?} must be rejected"
        );
    }
    assert_eq!(
        validate_attach_design(&request(Some(Source::ExternalRef(String::new())), DIGEST)),
        Err(ConversionError::Missing {
            field: "external_ref"
        })
    );
    assert!(matches!(
        validate_attach_design(&request(
            Some(Source::Path("ui/home.akort.design.json".into())),
            "nope"
        )),
        Err(ConversionError::Invalid {
            field: "content_digest",
            ..
        })
    ));
}
