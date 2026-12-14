use std::collections::BTreeSet;

use akort_proto::{ConversionError, FILE_DESCRIPTOR_SET, PACKAGE, v1};
use prost::Message;
use prost_types::field_descriptor_proto::{Label, Type};
use prost_types::{
    DescriptorProto, EnumDescriptorProto, FieldDescriptorProto, FileDescriptorProto,
    FileDescriptorSet,
};

const FILES: [&str; 9] = [
    "akort/v1/common.proto",
    "akort/v1/mission.proto",
    "akort/v1/tree.proto",
    "akort/v1/plan.proto",
    "akort/v1/pr.proto",
    "akort/v1/routing.proto",
    "akort/v1/environment.proto",
    "akort/v1/search.proto",
    "akort/v1/events.proto",
];

const SERVICES: [&str; 8] = [
    "MissionService",
    "TreeService",
    "PlanService",
    "PrService",
    "RoutingService",
    "EnvironmentService",
    "SearchService",
    "EventStreamService",
];

fn akort_files() -> Vec<FileDescriptorProto> {
    let set = FileDescriptorSet::decode(FILE_DESCRIPTOR_SET).expect("descriptor set decodes");
    set.file
        .into_iter()
        .filter(|file| file.package() == PACKAGE)
        .collect()
}

fn messages() -> Vec<DescriptorProto> {
    akort_files()
        .into_iter()
        .flat_map(|file| file.message_type)
        .collect()
}

fn message(name: &str) -> DescriptorProto {
    messages()
        .into_iter()
        .find(|message| message.name() == name)
        .unwrap_or_else(|| panic!("message {name} exists"))
}

fn enumeration(name: &str) -> EnumDescriptorProto {
    akort_files()
        .into_iter()
        .flat_map(|file| file.enum_type)
        .find(|enumeration| enumeration.name() == name)
        .unwrap_or_else(|| panic!("enum {name} exists"))
}

fn enum_values(name: &str) -> Vec<(String, i32)> {
    enumeration(name)
        .value
        .iter()
        .map(|value| (value.name().to_owned(), value.number()))
        .collect()
}

fn assert_enum(name: &str, expected: &[&str]) {
    let expected: Vec<(String, i32)> = expected
        .iter()
        .zip(0..)
        .map(|(value, number)| ((*value).to_owned(), number))
        .collect();
    assert_eq!(enum_values(name), expected, "{name} values");
}

fn field<'a>(message: &'a DescriptorProto, name: &str) -> &'a FieldDescriptorProto {
    message
        .field
        .iter()
        .find(|field| field.name() == name)
        .unwrap_or_else(|| panic!("{}.{name} exists", message.name()))
}

fn assert_field(
    message: &DescriptorProto,
    name: &str,
    number: i32,
    kind: Type,
    type_name: Option<&str>,
) {
    let field = field(message, name);
    assert_eq!(field.number(), number, "{}.{name} tag", message.name());
    assert_eq!(field.r#type(), kind, "{}.{name} type", message.name());
    if let Some(type_name) = type_name {
        assert_eq!(
            field.type_name(),
            type_name,
            "{}.{name} type name",
            message.name()
        );
    }
}

#[test]
fn descriptor_set_contains_exactly_the_nine_akort_files() {
    let files = akort_files();
    let names: BTreeSet<&str> = files.iter().map(|file| file.name()).collect();
    assert_eq!(names, FILES.into_iter().collect());
    for file in &files {
        assert_eq!(file.syntax(), "proto3", "{} syntax", file.name());
        if file.name() != "akort/v1/events.proto" {
            assert!(
                !file
                    .dependency
                    .iter()
                    .any(|dep| dep == "akort/v1/events.proto"),
                "{} must not import events",
                file.name()
            );
        }
    }
    let common = files
        .iter()
        .find(|file| file.name() == "akort/v1/common.proto")
        .unwrap();
    assert!(
        common
            .dependency
            .iter()
            .all(|dep| dep.starts_with("google/protobuf/"))
    );
}

#[test]
fn exactly_eight_services_and_only_sync_events_streams() {
    let services: Vec<_> = akort_files()
        .into_iter()
        .flat_map(|file| file.service)
        .collect();
    let names: BTreeSet<&str> = services.iter().map(|service| service.name()).collect();
    assert_eq!(names, SERVICES.into_iter().collect());
    for service in &services {
        for method in &service.method {
            let streaming = method.client_streaming() || method.server_streaming();
            if method.name() == "SyncEvents" {
                assert_eq!(service.name(), "EventStreamService");
                assert!(method.client_streaming() && method.server_streaming());
                assert_eq!(method.input_type(), ".akort.v1.ClientFrame");
                assert_eq!(method.output_type(), ".akort.v1.ServerFrame");
            } else {
                assert!(
                    !streaming,
                    "{}.{} must be unary",
                    service.name(),
                    method.name()
                );
            }
        }
    }
}

#[test]
fn list_rpcs_follow_the_collection_rule() {
    let services: Vec<_> = akort_files()
        .into_iter()
        .flat_map(|file| file.service)
        .collect();
    let mut checked = 0;
    for method in services.iter().flat_map(|service| &service.method) {
        let windowed = method.name().starts_with("List") || method.name() == "Search";
        let explicit_envelope =
            matches!(method.name(), "ListRecoveryLeads" | "ListRecoveryOutcomes");
        if !windowed || explicit_envelope {
            continue;
        }
        let request = message(method.input_type().trim_start_matches(".akort.v1."));
        assert_field(
            &request,
            "window",
            1,
            Type::Message,
            Some(".akort.v1.Window"),
        );
        let response = message(method.output_type().trim_start_matches(".akort.v1."));
        let rows = field(&response, "rows");
        assert_eq!(
            (rows.number(), rows.label()),
            (1, Label::Repeated),
            "{} rows",
            response.name()
        );
        assert_field(
            &response,
            "page",
            2,
            Type::Message,
            Some(".akort.v1.PageInfo"),
        );
        assert_field(&response, "at", 3, Type::Message, Some(".akort.v1.Cursor"));
        checked += 1;
    }
    assert_eq!(checked, 60, "windowed collection RPC inventory");

    let page_request = message("PageRequest");
    assert_field(&page_request, "page_size", 1, Type::Uint32, None);
    assert_field(&page_request, "page_token", 2, Type::String, None);
    let page_info = message("PageInfo");
    assert_field(&page_info, "next_page_token", 1, Type::String, None);
    assert_field(&page_info, "has_more", 2, Type::Bool, None);
    assert_field(&page_info, "total_count_hint", 3, Type::Uint64, None);
    assert!(field(&page_info, "total_count_hint").proto3_optional());
}

#[test]
fn receipt_commands_lead_with_command_meta() {
    let services: Vec<_> = akort_files()
        .into_iter()
        .flat_map(|file| file.service)
        .collect();
    for method in services.iter().flat_map(|service| &service.method) {
        if method.output_type() != ".akort.v1.Receipt" || method.name() == "SetAccountStatus" {
            continue;
        }
        let request = message(method.input_type().trim_start_matches(".akort.v1."));
        assert_field(
            &request,
            "meta",
            1,
            Type::Message,
            Some(".akort.v1.CommandMeta"),
        );
    }
}

#[test]
fn every_singular_enum_field_tracks_presence() {
    for message in messages() {
        for field in &message.field {
            let in_real_oneof = field.oneof_index.is_some() && !field.proto3_optional();
            if field.r#type() == Type::Enum && field.label() != Label::Repeated && !in_real_oneof {
                assert!(
                    field.proto3_optional(),
                    "{}.{} must use optional presence",
                    message.name(),
                    field.name()
                );
            }
        }
    }
}

#[test]
fn agent_state_has_exactly_seven_values_and_overlay_is_separate() {
    assert_enum(
        "AgentState",
        &[
            "AGENT_STATE_RUNNING",
            "AGENT_STATE_WAITING",
            "AGENT_STATE_NEEDS_YOU",
            "AGENT_STATE_QUEUED",
            "AGENT_STATE_DONE",
            "AGENT_STATE_FAILED",
            "AGENT_STATE_STOPPED",
        ],
    );
    let agent = message("Agent");
    assert_field(&agent, "state", 6, Type::Enum, Some(".akort.v1.AgentState"));
    assert_field(
        &agent,
        "overlay",
        7,
        Type::Message,
        Some(".akort.v1.ReconnectingOverlay"),
    );
    let overlay = message("ReconnectingOverlay");
    assert_field(
        &overlay,
        "error",
        1,
        Type::Message,
        Some(".akort.v1.ProviderError"),
    );
    assert_field(&overlay, "recovery_id", 6, Type::String, None);
}

#[test]
fn error_class_has_exactly_six_values() {
    assert_enum(
        "ErrorClass",
        &[
            "ERROR_CLASS_TRANSIENT_NETWORK",
            "ERROR_CLASS_PROVIDER_OUTAGE",
            "ERROR_CLASS_MICRO_RATE_LIMIT",
            "ERROR_CLASS_MACRO_QUOTA_EXHAUSTED",
            "ERROR_CLASS_SESSION_LOST",
            "ERROR_CLASS_FATAL_CONFIG",
        ],
    );
}

#[test]
fn recovery_contract_layout() {
    let batch = message("RecoveryBatch");
    assert_field(&batch, "recovery_id", 1, Type::String, None);
    assert_field(&batch, "revision", 2, Type::Uint64, None);
    assert_field(
        &batch,
        "created_at",
        3,
        Type::Message,
        Some(".google.protobuf.Timestamp"),
    );
    assert_field(&batch, "total_leads", 4, Type::Uint64, None);
    assert_field(&batch, "unresolved_count", 5, Type::Uint64, None);

    let leads = message("ListRecoveryLeadsResponse");
    assert_field(
        &leads,
        "leads",
        1,
        Type::Message,
        Some(".akort.v1.RecoveryLeadEntry"),
    );
    assert_field(
        &leads,
        "page_info",
        2,
        Type::Message,
        Some(".akort.v1.PageInfo"),
    );
    let resume = message("ResumeAllResponse");
    assert_field(
        &resume,
        "outcomes",
        2,
        Type::Message,
        Some(".akort.v1.RecoveryLeadOutcome"),
    );
    assert_field(&resume, "remaining_unresolved", 4, Type::Uint64, None);
    assert_field(
        &message("ListRecoveryOutcomesRequest"),
        "idempotency_key",
        2,
        Type::String,
        None,
    );
    assert_enum(
        "RecoveryOutcomeStatus",
        &[
            "RECOVERY_OUTCOME_RESUMED",
            "RECOVERY_OUTCOME_STILL_PAUSED",
            "RECOVERY_OUTCOME_FAILED_RETRYABLE",
            "RECOVERY_OUTCOME_SKIPPED",
        ],
    );
}

#[test]
fn plan_contract_layout() {
    let compact = message("CompactPlanRequest");
    assert_field(
        &compact,
        "meta",
        1,
        Type::Message,
        Some(".akort.v1.CommandMeta"),
    );
    assert_field(&compact, "milestone_id", 2, Type::String, None);
    assert_field(
        &compact,
        "selection",
        3,
        Type::Message,
        Some(".akort.v1.NodeRevisionPrecondition"),
    );
    assert_eq!(field(&compact, "selection").label(), Label::Repeated);
    assert_field(
        &compact,
        "selection_ref",
        4,
        Type::Message,
        Some(".akort.v1.Ref"),
    );
    let precondition = message("NodeRevisionPrecondition");
    assert_field(&precondition, "node_id", 1, Type::String, None);
    assert_field(&precondition, "expected_revision", 2, Type::Uint64, None);

    assert_field(&message("PlanNode"), "revision", 2, Type::Uint64, None);
    assert_enum(
        "PlanNodeKind",
        &[
            "PLAN_NODE_KIND_SEAM",
            "PLAN_NODE_KIND_LANE",
            "PLAN_NODE_KIND_BUILD",
            "PLAN_NODE_KIND_REVIEW",
            "PLAN_NODE_KIND_DECISION",
            "PLAN_NODE_KIND_HOTFIX",
        ],
    );
    assert_enum(
        "FollowUpKind",
        &[
            "FOLLOW_UP_KIND_CORRECTNESS_EDGE",
            "FOLLOW_UP_KIND_TEST_GAP",
            "FOLLOW_UP_KIND_INVARIANT",
            "FOLLOW_UP_KIND_CLEANUP",
        ],
    );
    assert_enum(
        "TriageDisposition",
        &[
            "TRIAGE_DISPOSITION_FIX_NOW",
            "TRIAGE_DISPOSITION_BOUND_LANE",
            "TRIAGE_DISPOSITION_DEFERRED",
            "TRIAGE_DISPOSITION_HOTFIX_SPAWNED",
        ],
    );
    let verdict = message("ReviewVerdict");
    assert_field(
        &verdict,
        "follow_ups",
        3,
        Type::Message,
        Some(".akort.v1.FollowUp"),
    );
    assert!(
        verdict
            .field
            .iter()
            .all(|field| field.r#type() != Type::String),
        "ReviewVerdict has no prose-only field"
    );
}

#[test]
fn routing_uses_open_keys_and_typed_policies() {
    assert_enum(
        "RouteExecutionMode",
        &[
            "ROUTE_EXECUTION_MODE_LOCAL_EXECUTION",
            "ROUTE_EXECUTION_MODE_REMOTE_INFERENCE_LOCAL_EXECUTION",
        ],
    );
    assert_enum(
        "FailbackPolicy",
        &[
            "FAILBACK_NEW_AGENTS_IMMEDIATELY",
            "FAILBACK_NEXT_TURN",
            "FAILBACK_MANUAL",
        ],
    );
    assert_enum(
        "AccountLifecycleStatus",
        &[
            "ACCOUNT_STATUS_ACTIVE",
            "ACCOUNT_STATUS_DRAINING",
            "ACCOUNT_STATUS_COOLDOWN",
            "ACCOUNT_STATUS_DISABLED",
            "ACCOUNT_STATUS_DISCONNECTED",
        ],
    );
    assert_enum(
        "AccountDrainPolicy",
        &[
            "ACCOUNT_DRAIN_KEEP_PINS",
            "ACCOUNT_DRAIN_FORCE_MIGRATE_PINS",
        ],
    );

    let route = message("RouteTarget");
    for (name, number) in [
        ("environment_id", 1),
        ("harness_key", 2),
        ("model_key", 3),
        ("pool_key", 4),
    ] {
        assert_field(&route, name, number, Type::String, None);
    }
    assert_field(
        &route,
        "execution_mode",
        6,
        Type::Enum,
        Some(".akort.v1.RouteExecutionMode"),
    );
    assert_field(&message("Pin"), "account_key", 4, Type::String, None);
    assert_field(
        &message("FallbackEntry"),
        "route",
        3,
        Type::Message,
        Some(".akort.v1.RouteTarget"),
    );
    let trigger = message("FallbackTrigger");
    assert!(field(&trigger, "on_provider_outage_after_secs").proto3_optional());

    let set_status = message("SetAccountStatusRequest");
    assert_field(&set_status, "harness_id", 1, Type::String, None);
    assert_field(&set_status, "account_id", 2, Type::String, None);
    assert_field(
        &set_status,
        "status",
        3,
        Type::Enum,
        Some(".akort.v1.AccountLifecycleStatus"),
    );
    assert_field(
        &set_status,
        "drain_policy",
        4,
        Type::Enum,
        Some(".akort.v1.AccountDrainPolicy"),
    );
    assert_field(&set_status, "idempotency_key", 5, Type::String, None);
}

#[test]
fn no_closed_provider_enum_exists() {
    const BRANDS: [&str; 12] = [
        "CLAUDE",
        "ANTHROPIC",
        "CODEX",
        "OPENAI",
        "ANTIGRAVITY",
        "OPENCODE",
        "GEMINI",
        "CURSOR",
        "GROK",
        "VLLM",
        "OLLAMA",
        "QWEN",
    ];
    for file in akort_files() {
        let nested = file
            .message_type
            .iter()
            .flat_map(|message| message.enum_type.iter());
        for enumeration in file.enum_type.iter().chain(nested) {
            let name = enumeration.name().to_ascii_uppercase();
            assert!(
                !(name.contains("PROVIDER") || name.contains("VENDOR")),
                "provider enum {}",
                enumeration.name()
            );
            for value in &enumeration.value {
                assert!(
                    !BRANDS.iter().any(|brand| value.name().contains(brand)),
                    "{} names a provider",
                    value.name()
                );
            }
        }
    }
}

#[test]
fn sync_events_frames_scope_by_interest_and_generation() {
    for name in [
        "SubscribeRequest",
        "SubscribeReady",
        "DeltaFrame",
        "GapFrame",
        "CaughtUpFrame",
        "AckFrame",
        "Close",
    ] {
        let frame = message(name);
        field(&frame, "interest_id");
        assert_eq!(
            field(&frame, "generation").r#type(),
            Type::Uint64,
            "{name}.generation"
        );
    }
    let client = message("ClientFrame");
    assert_eq!(client.oneof_decl.len(), 1);
    assert_eq!(client.field.len(), 3);
    let server = message("ServerFrame");
    assert_eq!(server.oneof_decl.len(), 1);
    assert_eq!(server.field.len(), 5);
}

#[allow(dead_code)]
mod stubs {
    use akort_proto::v1;

    macro_rules! service_stubs {
        ($($client:ident :: $client_ty:ident, $server:ident :: $server_ty:ident :: $service_trait:ident;)*) => {
            $(
                fn $client(channel: tonic::transport::Channel) -> v1::$client::$client_ty<tonic::transport::Channel> {
                    v1::$client::$client_ty::new(channel)
                }

                fn $server<S: v1::$server::$service_trait>(service: S) -> v1::$server::$server_ty<S> {
                    v1::$server::$server_ty::new(service)
                }
            )*
        };
    }

    service_stubs! {
        mission_service_client::MissionServiceClient, mission_service_server::MissionServiceServer::MissionService;
        tree_service_client::TreeServiceClient, tree_service_server::TreeServiceServer::TreeService;
        plan_service_client::PlanServiceClient, plan_service_server::PlanServiceServer::PlanService;
        pr_service_client::PrServiceClient, pr_service_server::PrServiceServer::PrService;
        routing_service_client::RoutingServiceClient, routing_service_server::RoutingServiceServer::RoutingService;
        environment_service_client::EnvironmentServiceClient, environment_service_server::EnvironmentServiceServer::EnvironmentService;
        search_service_client::SearchServiceClient, search_service_server::SearchServiceServer::SearchService;
        event_stream_service_client::EventStreamServiceClient, event_stream_service_server::EventStreamServiceServer::EventStreamService;
    }
}

#[test]
fn unknown_enum_values_round_trip_without_becoming_valid() {
    let agent = v1::Agent {
        state: Some(42),
        ..Default::default()
    };
    let decoded = v1::Agent::decode(agent.encode_to_vec().as_slice()).expect("decodes");
    assert_eq!(decoded.state, Some(42));
    assert_eq!(
        akort_proto::require_enum::<v1::AgentState>("Agent.state", decoded.state),
        Err(ConversionError::UnknownEnum {
            field: "Agent.state",
            value: 42
        })
    );
    assert_eq!(
        akort_proto::require_enum::<v1::AgentState>("Agent.state", None),
        Err(ConversionError::Missing {
            field: "Agent.state"
        })
    );
    assert_eq!(
        akort_proto::require_enum::<v1::AgentState>("Agent.state", Some(0)),
        Ok(v1::AgentState::Running)
    );
    assert_eq!(
        akort_proto::optional_enum::<v1::TriageDisposition>("Finding.disposition", None),
        Ok(None)
    );
}

#[test]
fn checked_id_and_time_conversions() {
    let request_id = akort_proto::new_request_id();
    assert_eq!(
        akort_proto::parse_request_id("id", &request_id)
            .unwrap()
            .get_version_num(),
        7
    );
    assert!(akort_proto::parse_request_id("id", "6f1c1f5e-2f0e-4b6a-9a3e-2b8e1c0d4f11").is_err());
    assert!(akort_proto::parse_request_id("id", "").is_err());

    let now = chrono::DateTime::from_timestamp(1_765_620_000, 123_456_789).unwrap();
    let timestamp = akort_proto::utc_to_timestamp(now);
    assert_eq!(akort_proto::timestamp_to_utc("at", &timestamp), Ok(now));
    let invalid = prost_types::Timestamp {
        seconds: 0,
        nanos: 1_000_000_000,
    };
    assert!(akort_proto::timestamp_to_utc("at", &invalid).is_err());
    assert!(akort_proto::require_timestamp("at", None).is_err());
}

#[test]
fn wave2_contract_extensions() {
    assert_enum(
        "RouteEventKind",
        &[
            "ROUTE_EVENT_KIND_PINNED",
            "ROUTE_EVENT_KIND_ROLLOVER",
            "ROUTE_EVENT_KIND_FAILBACK",
            "ROUTE_EVENT_KIND_STOPPED",
            "ROUTE_EVENT_KIND_RELEASED",
            "ROUTE_EVENT_KIND_MANUAL_SWITCH",
        ],
    );
    assert_enum(
        "RouteApplyTiming",
        &[
            "ROUTE_APPLY_TIMING_NEXT_TURN",
            "ROUTE_APPLY_TIMING_IMMEDIATE",
        ],
    );
    let set_route = message("SetAgentRouteRequest");
    assert_field(
        &set_route,
        "meta",
        1,
        Type::Message,
        Some(".akort.v1.CommandMeta"),
    );
    assert_field(&set_route, "agent_id", 2, Type::String, None);
    assert_field(
        &set_route,
        "target_route",
        3,
        Type::Message,
        Some(".akort.v1.RouteTarget"),
    );
    assert_field(
        &set_route,
        "context_policy",
        4,
        Type::Enum,
        Some(".akort.v1.ContextPolicy"),
    );
    assert!(field(&set_route, "context_policy").proto3_optional());
    assert_field(
        &set_route,
        "apply_timing",
        5,
        Type::Enum,
        Some(".akort.v1.RouteApplyTiming"),
    );
    assert!(field(&set_route, "apply_timing").proto3_optional());
    assert_field(&set_route, "expected_generation", 6, Type::Uint64, None);
    assert_field(&set_route, "target_account_key", 7, Type::String, None);
    assert!(field(&set_route, "target_account_key").proto3_optional());

    assert_enum(
        "TranscriptSpeakerRole",
        &[
            "TRANSCRIPT_SPEAKER_OWNER",
            "TRANSCRIPT_SPEAKER_COORDINATOR",
            "TRANSCRIPT_SPEAKER_AGENT",
            "TRANSCRIPT_SPEAKER_SYSTEM",
        ],
    );
    assert_enum(
        "HandoffReason",
        &[
            "HANDOFF_REASON_MANUAL",
            "HANDOFF_REASON_QUOTA",
            "HANDOFF_REASON_OUTAGE",
            "HANDOFF_REASON_FAILBACK",
        ],
    );
    assert_enum(
        "CacheImpact",
        &[
            "CACHE_IMPACT_WARM",
            "CACHE_IMPACT_PARTIAL",
            "CACHE_IMPACT_COLD",
        ],
    );

    let stats = message("HandoffSummaryStats");
    assert_field(&stats, "turns_compacted", 1, Type::Uint64, None);
    assert_field(&stats, "tokens_before", 2, Type::Uint64, None);
    assert_field(&stats, "tokens_after", 3, Type::Uint64, None);
    assert_field(&stats, "files_touched", 4, Type::Uint64, None);

    let handoff = message("HandoffNotice");
    assert_field(
        &handoff,
        "from_route",
        1,
        Type::Message,
        Some(".akort.v1.RouteTarget"),
    );
    assert_field(
        &handoff,
        "to_route",
        2,
        Type::Message,
        Some(".akort.v1.RouteTarget"),
    );
    assert_field(
        &handoff,
        "reason",
        3,
        Type::Enum,
        Some(".akort.v1.HandoffReason"),
    );
    assert!(field(&handoff, "reason").proto3_optional());
    assert_field(
        &handoff,
        "summary_stats",
        4,
        Type::Message,
        Some(".akort.v1.HandoffSummaryStats"),
    );
    assert_field(
        &handoff,
        "cache_impact",
        5,
        Type::Enum,
        Some(".akort.v1.CacheImpact"),
    );
    assert!(field(&handoff, "cache_impact").proto3_optional());
    assert_field(&handoff, "from_account_key", 6, Type::String, None);
    assert_field(&handoff, "to_account_key", 7, Type::String, None);
    assert_field(
        &handoff,
        "context_policy",
        8,
        Type::Enum,
        Some(".akort.v1.ContextPolicy"),
    );
    assert!(field(&handoff, "context_policy").proto3_optional());
    assert_field(&handoff, "pin_generation", 9, Type::Uint64, None);

    let text_seg = message("TextSegment");
    assert_field(
        &text_seg,
        "author_role",
        4,
        Type::Enum,
        Some(".akort.v1.TranscriptSpeakerRole"),
    );
    assert!(field(&text_seg, "author_role").proto3_optional());
    assert_field(&text_seg, "author_label", 5, Type::String, None);
    assert!(field(&text_seg, "author_label").proto3_optional());

    let transcript = message("TranscriptItem");
    assert_field(
        &transcript,
        "handoff",
        13,
        Type::Message,
        Some(".akort.v1.HandoffNotice"),
    );

    let queue_item = message("QueueItem");
    assert_field(&queue_item, "text_preview", 8, Type::String, None);

    let approval = message("ApprovalBody");
    assert_field(&approval, "command_preview", 4, Type::String, None);
    assert!(field(&approval, "command_preview").proto3_optional());
    assert_field(&approval, "payload_preview", 5, Type::String, None);
    assert!(field(&approval, "payload_preview").proto3_optional());

    let failed_ci = message("FailedCiBody");
    assert_field(&failed_ci, "location", 5, Type::String, None);
    assert!(field(&failed_ci, "location").proto3_optional());
    assert_field(&failed_ci, "excerpt", 6, Type::String, None);
    assert!(field(&failed_ci, "excerpt").proto3_optional());

    let owner_req = message("OwnerRequest");
    assert_field(&owner_req, "source_mission_id", 13, Type::String, None);
    assert!(field(&owner_req, "source_mission_id").proto3_optional());
    assert_field(&owner_req, "source_mission_title", 14, Type::String, None);
    assert!(field(&owner_req, "source_mission_title").proto3_optional());
    assert_field(&owner_req, "source_agent_title", 15, Type::String, None);
    assert!(field(&owner_req, "source_agent_title").proto3_optional());
    assert_field(&owner_req, "source_agent_role", 16, Type::String, None);
    assert!(field(&owner_req, "source_agent_role").proto3_optional());

    let create_mission = message("CreateMissionRequest");
    assert_field(&create_mission, "title", 7, Type::String, None);
    assert!(field(&create_mission, "title").proto3_optional());
    assert_field(
        &create_mission,
        "initial_route",
        8,
        Type::Message,
        Some(".akort.v1.RouteTarget"),
    );

    let plan_node = message("PlanNode");
    assert_field(&plan_node, "title", 15, Type::String, None);
    assert!(field(&plan_node, "title").proto3_optional());

    let pr = message("PullRequest");
    assert_field(&pr, "watched", 13, Type::Bool, None);
    assert_field(&pr, "approved_head_sha", 14, Type::String, None);
    assert!(field(&pr, "approved_head_sha").proto3_optional());

    let event = message("Event");
    assert_field(&event, "edge", 20, Type::Message, Some(".akort.v1.Edge"));
    assert_field(
        &event,
        "quota_window",
        21,
        Type::Message,
        Some(".akort.v1.QuotaWindow"),
    );
    assert_field(
        &event,
        "connection_route",
        22,
        Type::Message,
        Some(".akort.v1.ConnectionRoute"),
    );
    assert_field(
        &event,
        "pull_request",
        23,
        Type::Message,
        Some(".akort.v1.PullRequest"),
    );
}

#[test]
fn validate_outage_failover_secs_enforces_floor() {
    assert_eq!(akort_proto::MIN_OUTAGE_FAILOVER_SECS, 45);
    assert_eq!(akort_proto::MAX_OUTAGE_FAILOVER_SECS, 86_400);
    assert_eq!(akort_proto::validate_outage_failover_secs(None), Ok(()));
    assert!(akort_proto::validate_outage_failover_secs(Some(0)).is_err());
    assert!(akort_proto::validate_outage_failover_secs(Some(44)).is_err());
    assert_eq!(akort_proto::validate_outage_failover_secs(Some(45)), Ok(()));
    assert_eq!(
        akort_proto::validate_outage_failover_secs(Some(300)),
        Ok(())
    );
    assert_eq!(
        akort_proto::validate_outage_failover_secs(Some(akort_proto::MAX_OUTAGE_FAILOVER_SECS)),
        Ok(())
    );
    assert_eq!(
        akort_proto::validate_outage_failover_secs(Some(akort_proto::MAX_OUTAGE_FAILOVER_SECS + 1)),
        Err(ConversionError::AboveMaximum {
            field: "on_provider_outage_after_secs",
            value: akort_proto::MAX_OUTAGE_FAILOVER_SECS + 1,
            max: akort_proto::MAX_OUTAGE_FAILOVER_SECS,
        })
    );
    assert_eq!(
        akort_proto::validate_outage_failover_secs(Some(u64::MAX)),
        Err(ConversionError::AboveMaximum {
            field: "on_provider_outage_after_secs",
            value: u64::MAX,
            max: akort_proto::MAX_OUTAGE_FAILOVER_SECS,
        })
    );
}
