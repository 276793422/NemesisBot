//! Managed agent board — issue/comment/project data model + SQLite store.
//!
//! Manager 侧单写者权威看板（本地 `board.db`，无复制、无共识）。两级
//! manager+worker 模型里的"看板状态"层：worker 对看板无状态，只管执行 +
//! report；看板读写都发生在 manager 进程内（gateway 注入 [`BoardStore`]）。
//!
//! 设计文档：`managed-agent-board-integration`
//! （架构定稿）+ `managed-agent-board-integration_开发计划`
//! （任务分解）。crate 自包含 SQLite（不与 nemesis-data 的 usage.db 混），
//! 遵循 `nemesis-data/src/db.rs` 的 WAL + `user_version` 迁移模式。

pub mod ac_gen;
pub mod anchor;
pub mod arbitrator;
pub mod archive;
pub mod archive_writer;
pub mod asset_token;
pub mod assignment;
pub mod backup;
pub mod challenge;
pub mod challenge_chain;
pub mod check_plan;
pub mod db;
pub mod decision;
pub mod disposition;
pub mod dossier;
pub mod fail_streak;
pub mod feedback;
pub mod fingerprint;
pub mod finish;
pub mod git_repo;
pub mod handoff;
pub mod home_manifest;
pub mod host_env;
pub mod intent;
pub mod matcher;
pub mod models;
pub mod node_perf;
pub mod planner;
pub mod project_state;
pub mod project_steps;
pub mod quota;
pub mod relay_round;
pub mod replan;
pub mod report;
pub mod review;
pub mod rework;
pub mod service;
pub mod state_machine;
pub mod store;
pub mod team_memory;
pub mod timeline;
pub mod touchpoint;
pub mod transient_retry;
pub mod wait;
pub mod watcher;
pub mod wrapup;

pub use ac_gen::generate_acceptance_criteria;
pub use anchor::{
    ANCHOR_PREFIX, AnchorCheck, AnchorKind, AnchorResult, EXEC_ANCHOR_DEFAULT_TIMEOUT_SECS,
    ExecAnchorPolicy, RejectedAnchor, RequiredCheckGap, all_passed, has_content_regex_anchor,
    parse_anchors, render_anchor_authoring_notes, render_anchor_failures, render_anchor_summary,
    render_required_check_gaps, required_check_gaps, resolve_subtree_path, run_anchors,
    run_anchors_dual, run_anchors_dual_ext, validate_anchor_path_shape, validate_anchor_roots,
};
pub use arbitrator::{
    NodeCandidate, SkipRecord, WakeInput, WakePlan, has_mentions, mentions_node,
    resolve_wake_targets,
};
pub use archive::{
    ProjectManifest, append_timeline, default_directory, ensure_git_baseline, ensure_scaffold,
    read_manifest, resolve_project_directory, sanitize_project_name, write_manifest,
};
pub use archive_writer::{
    ACTIVITY_ARCHIVE_WRITE_FAILED, sync_project_manifest, write_delivery_milestone,
    write_dispatch_milestone, write_plan_milestone, write_review_milestone,
};
pub use asset_token::{
    AdvertisedUrl, AssetSignContext, AssetTokenBundle, AssetTokenError, DEFAULT_TOKEN_TTL_SECS,
    issue_asset_bundle, load_or_create_secret, render_assets_section, sanitize_asset_ref,
    sha256_bytes, sha256_file, sign_asset_token, verify_asset_token,
};
pub use assignment::{Actor, AssignmentType};
pub use challenge::{
    AMENDMENT_ORIGIN_TYPE, AmendmentBlock, AmendmentFile, AmendmentIntake, AmendmentIssueEdit,
    CHALLENGE_LASTCALL_MARKER, CHALLENGE_NUDGE_MARKER, ChallengeBlock, ChallengeConstraint,
    ChallengeIntake, ChallengeType, IntakeVerdict, REMEDIATION_ENV_ORIGIN_TYPE,
    REMEDIATION_IMPL_ORIGIN_TYPE, REQ_DRAFT_ORIGIN_TYPE, REQ_FIX_ORIGIN_TYPE, REQ_STEP_ORIGIN_TYPE,
    REQ_VERIFY_ORIGIN_TYPE, RIPPLE_ORIGIN_TYPE, amendment_pack_review, intake_review,
    is_auxiliary_child_origin, is_auxiliary_issue, is_auxiliary_new_issue, parse_amendment_block,
    parse_challenge_block, profession_for_constraints, render_amendment_order_acceptance,
    render_amendment_order_description, render_amendment_schema, render_challenge_malformed_notice,
    render_challenge_reject_notice, render_challenge_schema, render_lastcall_comment,
    render_nudge_comment, text_hash_of,
};
pub use challenge_chain::{
    CHALLENGE_GATE_MARKER, ChainRecord, ChallengeChainLedger, migrate_legacy_gates,
    render_gate_marker,
};
pub use check_plan::{
    CheckPlanStatus, derive_check_plan, reconcile_check_plan, render_check_plan_reconciliation,
};
pub use decision::{
    CHALLENGE_ACCEPTED, CHALLENGE_AMENDMENT_CREATED, CHALLENGE_CONFIRM_LOGGED,
    CHALLENGE_EXIT_EXERCISED, CHALLENGE_LASTCALL, CHALLENGE_PROJECT_CHAIN_GATE,
    CHALLENGE_REJECT_REASON_MALFORMED, CHALLENGE_REJECTED, CHALLENGE_SPECIES_TWO_GATE,
    challenge_exit_never_usable,
};
pub use fail_streak::{
    FAIL_STREAK_THRESHOLD, FailStreakLedger, StreakOutcome, UNSURE_SIGNATURE, failure_signature,
    unsure_gate_trips,
};
pub use feedback::{VerdictOutcome, process_final_verdict_comment};
pub use fingerprint::{
    FINGERPRINT_MIN_SAMPLES, FingerprintTier, TASK_TYPE_BUCKETS, apply_fingerprint_weights,
    classify_tier, task_type_of, tier_note,
};
pub use git_repo::{
    ChangesetFile, ConflictFile, MergeInput, MergeOutcome, commit_blob_text, commit_changed_files,
    commit_resolution, commit_worktree, ensure_repo, export_head_tree, head_commit_hex,
    looks_binary, merge_changeset,
};
pub use home_manifest::{
    DossierExportEntry as HomeDossierExportEntry, HomeManifest, HomeProjectMeta, MANIFEST_FILE,
    MANIFEST_VERSION, OwnAssetEntry, README_FILE, ReferenceEntry as HomeReferenceEntry,
    init_home_manifest, manifest_path as home_manifest_path, read_home_manifest,
    readme_path as home_readme_path, reconcile_dispatch_references, record_dossier_export,
    record_reference, render_readme,
};
pub use host_env::{
    HostEnvFacts, HostEnvScanResult, HostEnvViolation, detect_filler_artifact_tree,
    detect_undeclared_output_paths, host_env_feasibility_scan, render_host_env_facts,
};
pub use intent::{
    ManualResumeIntentCheck, check_manual_resume_intent, intent_fingerprint,
    intent_fingerprint_in_store, intent_fingerprint_of_issue, latest_dispatch_target,
};
pub use matcher::{MatchInput, PeerCandidate, RelaxDepth, pick_relaxed, rank_peers};
pub use models::{
    ActivityLog, Attachment, Autopilot, AutopilotPatch, BoardAsset, ChallengeGate, ChallengeNudge,
    Channel, ChannelMember, ChannelMessage, Comment, CommentType, ExecutionTier, Issue,
    IssueFilter, IssuePatch, IssueStatus, NewAsset, NewAutopilot, NewChannel, NewChannelMessage,
    NewComment, NewIssue, NewNotification, NewRelayRound, NewTouchpoint, Notification,
    PROJECT_TYPE_PROJECT_DEV, PROJECT_TYPE_REQUIREMENT_DEV, PROJECT_TYPES, PlaytestPendingRow,
    Project, ProjectPatch, ProjectPhase, RECOVERY_ACTION_MARKERS, RECOVERY_RESUME_DONE,
    RECOVERY_RETRIGGER_ESCALATED, RECOVERY_RETRIGGER_REVIEW, RelayForm, RelayRound,
    RelayRoundState, SelfcheckPendingRow, TaskOrigin, Touchpoint, TouchpointKind, TouchpointStatus,
    channel_message_type, initial_project_phase, initial_project_status, latest_recovery_action_at,
    notification_kind, project_type_display, valid_project_type,
};
pub use node_perf::{
    MIN_WORKER_SAMPLES, WORKER_SAMPLE_CAP, WorkerDurationSample, normalize_category,
    predicted_durations, reorder_by_predicted_duration,
};
pub use planner::{
    MAX_SUBISSUES, PLANNER_SYSTEM_PROMPT, PlanParseError, PlannedPlan, PlannedSubIssue,
    ScopeExpansion, build_planner_user_prompt, build_retry_prompt, feasibility_cross_scan,
    feasibility_hint_comment, missing_read_inputs, parse_plan, parse_plan_lenient,
    parse_plan_with_scope, parse_read_paths, parse_touch_paths, planner_system_prompt,
};
pub use project_steps::{
    ParsedStepLine, REQDEV_STEP_COUNT, REQDEV_STEPS, StepAction, StepRecordRow, StepSpec,
    collect_step_records, format_step_line, format_step_timeline_summary, parse_step_line,
    render_step_records_markdown, step_name, step_spec,
};
pub use relay_round::{
    CHALLENGE_NUDGE_LEGACY_MIGRATED, RELAY_ROUND_LEGACY_MIGRATED, migrate_legacy_nudges,
    migrate_legacy_relay_anchors,
};
pub use report::{DeliveryReport, REPORT_FORMAT_SECTION, TASK_CARD_HEADER, parse_delivery_report};
pub use review::{
    CriterionVerdict, ExperienceNote, GAP_LEDGER_MARKER, GapDisposition, GapStatus, LedgerItem,
    REVIEW_SYSTEM_PROMPT, ReviewOutput, ReviewParseError, ReviewVerdict, build_review_user_prompt,
    build_review_user_prompt_with_limits, check_gap_closure, intent_anchor_question_text,
    parse_gap_ledger, parse_review, render_gap_ledger_prompt, render_gap_with_criteria,
    render_gap_with_ledger, selfcheck_request_text, strip_directive_lines,
};
pub use rework::{
    ParsedTestVerdict, REVIEW_DIRECTIVE, ReworkAssessment, ReworkIntake,
    TEST_VERDICT_DEV_FIX_MAX_ROUNDS_PER_PROBLEM, TestVerdict, TestVerdictDisposition,
    TestVerdictIntake, classify_test_verdict_outcome, is_review_ticket, parse_review_target,
    parse_rework_assessment, parse_test_verdict, render_rework_assessment_contract,
    render_rework_evidence_section, render_test_verdict_contract, scan_issue_test_verdict,
    scan_project_test_verdicts, test_verdict_downgrade_reason,
};
pub use service::BoardService;
pub use state_machine::{can_transition, validate_transition};
pub use store::{
    BoardStore, PARK_NOTICE_MARK, SEND_FAILURE_MARK, STALL_MARKER, TOUCH_DEFER_MARK,
    TOUCH_MUTEX_REFUSAL_PREFIX, send_failure_backoff_secs,
};
pub use team_memory::{
    MAX_MATCHED_EXPERIENCES, match_experiences, render_dispatch_experience_section,
    render_planner_experience_strings,
};
pub use touchpoint::{
    TouchpointAuditEvent, append_audit_event, can_transition as can_transition_touchpoint,
    default_action_for, default_action_for_payload,
};
pub use transient_retry::{
    DirectorRounds, clear_failure_ledgers, design_flaw_reject_bump, design_flaw_reject_count,
    design_flaw_reject_key_for, design_flaw_reject_reset, director_key_for, director_rounds_get,
    director_rounds_set, doom_key_for, fnv1a64_of,
};
pub use wait::{ReplyWaitRegistry, WaitRegistration, WaitReply, accept_comment};
pub use wrapup::render_project_report;
