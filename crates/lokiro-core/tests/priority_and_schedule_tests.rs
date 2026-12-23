use std::str::FromStr;

use chrono::{TimeZone, Utc};
use serde_json::json;

use lokiro_core::{
    ApprovalPolicy, CronExpr, DiscoveryPolicy, IsolationMode, LokiroError,
    MIN_SCHEDULE_INTERVAL_SECONDS, MasterContextDoc, PRIORITY_WEIGHT_P0, PRIORITY_WEIGHT_P1,
    PRIORITY_WEIGHT_P2, PRIORITY_WEIGHT_P3, PriorityLevel, RunMode, ScheduleDispatchMode,
    ScheduleKind, ScheduleRunStatus, TaskAuthorType, TaskNode, TaskScheduleRecord,
    TaskScheduleSpec, TaskStatus, compute_next_run_after_trigger, preview_schedule_runs,
    resolve_priority_weight, score_doc_relevance, validate_and_compute_next_run,
};

fn utc(year: i32, month: u32, day: u32, hour: u32, min: u32, sec: u32) -> chrono::DateTime<Utc> {
    Utc.with_ymd_and_hms(year, month, day, hour, min, sec).unwrap()
}

fn make_task(id: &str, priority: i32) -> TaskNode {
    let now = utc(2026, 1, 1, 0, 0, 0);
    TaskNode {
        id: id.to_string(),
        workspace_id: "ws-1".to_string(),
        title: format!("Task {id}"),
        description: "desc".to_string(),
        status: TaskStatus::Ready,
        priority,
        isolation_mode: IsolationMode::SharedLock,
        approval_policy: ApprovalPolicy::None,
        discovery_policy: DiscoveryPolicy::default(),
        write_scope: vec!["crates/core/**".to_string()],
        read_scope: Vec::new(),
        context_doc_ids: Vec::new(),
        assigned_agent_id: None,
        preferred_provider: None,
        created_by_type: TaskAuthorType::Human,
        created_by_id: "human_director".to_string(),
        parent_task_id: None,
        kanban_column: "ready".to_string(),
        position_x: 0.0,
        position_y: 0.0,
        version: 1,
        metadata: json!({}),
        created_at: now,
        updated_at: now,
    }
}

#[test]
fn priority_level_weights_buckets_parsing_serde_schema_and_ordering() {
    // Canonical weights & strict urgency ordering
    assert_eq!(PriorityLevel::P0.weight(), PRIORITY_WEIGHT_P0);
    assert_eq!(PriorityLevel::P1.weight(), PRIORITY_WEIGHT_P1);
    assert_eq!(PriorityLevel::P2.weight(), PRIORITY_WEIGHT_P2);
    assert_eq!(PriorityLevel::P3.weight(), PRIORITY_WEIGHT_P3);
    assert_eq!(PriorityLevel::P0.weight(), 100);
    assert_eq!(PriorityLevel::P1.weight(), 70);
    assert_eq!(PriorityLevel::P2.weight(), 40);
    assert_eq!(PriorityLevel::P3.weight(), 10);
    assert!(PriorityLevel::P0 > PriorityLevel::P1);
    assert!(PriorityLevel::P1 > PriorityLevel::P2);
    assert!(PriorityLevel::P2 > PriorityLevel::P3);
    assert_eq!(PriorityLevel::default(), PriorityLevel::P2);

    // Bucket boundary mapping
    for (w, expected) in [
        (-50, PriorityLevel::P3),
        (0, PriorityLevel::P3),
        (10, PriorityLevel::P3),
        (29, PriorityLevel::P3),
        (30, PriorityLevel::P2),
        (40, PriorityLevel::P2),
        (59, PriorityLevel::P2),
        (60, PriorityLevel::P1),
        (70, PriorityLevel::P1),
        (89, PriorityLevel::P1),
        (90, PriorityLevel::P0),
        (100, PriorityLevel::P0),
        (500, PriorityLevel::P0),
    ] {
        assert_eq!(PriorityLevel::from_weight(w), expected, "weight {w}");
    }

    // Case-insensitive FromStr and Deserialize
    assert_eq!(PriorityLevel::from_str("p0").unwrap(), PriorityLevel::P0);
    assert_eq!(PriorityLevel::from_str("  P1 ").unwrap(), PriorityLevel::P1);
    assert_eq!(PriorityLevel::from_str("p2").unwrap(), PriorityLevel::P2);
    assert_eq!(PriorityLevel::from_str("P3").unwrap(), PriorityLevel::P3);
    assert!(matches!(PriorityLevel::from_str("P4"), Err(LokiroError::Validation(_))));
    assert!(matches!(PriorityLevel::from_str(""), Err(LokiroError::Validation(_))));

    assert_eq!(serde_json::to_string(&PriorityLevel::P0).unwrap(), "\"P0\"");
    assert_eq!(serde_json::to_string(&PriorityLevel::P3).unwrap(), "\"P3\"");
    assert_eq!(serde_json::from_str::<PriorityLevel>("\"p0\"").unwrap(), PriorityLevel::P0);
    assert_eq!(serde_json::from_str::<PriorityLevel>("\" P2 \"").unwrap(), PriorityLevel::P2);
    assert!(serde_json::from_str::<PriorityLevel>("\"urgent\"").is_err());

    // JsonSchema generation
    let schema = schemars::schema_for!(PriorityLevel);
    let schema_json = serde_json::to_value(&schema).unwrap();
    assert_eq!(schema_json["enum"], json!(["P0", "P1", "P2", "P3"]));

    // resolve_priority_weight
    assert_eq!(resolve_priority_weight(None, None), None);
    assert_eq!(resolve_priority_weight(None, Some(PriorityLevel::P0)), Some(100));
    assert_eq!(resolve_priority_weight(None, Some(PriorityLevel::P1)), Some(70));
    assert_eq!(resolve_priority_weight(None, Some(PriorityLevel::P2)), Some(40));
    assert_eq!(resolve_priority_weight(None, Some(PriorityLevel::P3)), Some(10));
    assert_eq!(resolve_priority_weight(Some(85), None), Some(85));
    assert_eq!(resolve_priority_weight(Some(95), Some(PriorityLevel::P0)), Some(95));
}

#[test]
fn task_node_priority_helpers_and_volatile_metadata_exclusion() {
    let mut task = make_task("t-prio", 0);
    assert_eq!(task.priority_level(), PriorityLevel::P3);

    task.metadata = serde_json::Value::Null;
    task.apply_priority_level(PriorityLevel::P0);
    assert_eq!(task.priority, 100);
    assert_eq!(task.priority_level(), PriorityLevel::P0);
    assert_eq!(task.metadata["priority_level"], json!("P0"));
    assert_eq!(PriorityLevel::from_task_metadata(&task.metadata), Some(PriorityLevel::P0));

    task.apply_priority_level(PriorityLevel::P1);
    assert_eq!(task.priority, 70);
    assert_eq!(task.priority_level(), PriorityLevel::P1);
    assert_eq!(task.metadata["priority_level"], json!("P1"));

    // Verify priority_level and schedule keys in task.metadata do not pollute context doc relevance
    let spec = TaskScheduleSpec {
        enabled: true,
        kind: ScheduleKind::Cron,
        cron_expr: Some("*/15 * * * *".to_string()),
        interval_seconds: None,
        run_at: None,
        timezone: "UTC".to_string(),
        priority_override: Some(100),
        run_mode: RunMode::Turbo,
        dispatch_mode: ScheduleDispatchMode::Live,
        max_runs: Some(5),
        metadata: json!({ "billing": "cron_tag" }),
    };
    spec.write_to_task_metadata(&mut task.metadata);

    let billing_doc = MasterContextDoc {
        id: "doc-sched-noise".to_string(),
        workspace_id: "ws-1".to_string(),
        slug: "billing".to_string(),
        title: "Billing Rules".to_string(),
        content: "Billing subsystem".to_string(),
        version: 1,
        pinned: false,
        tags: vec!["billing".to_string(), "turbo".to_string()],
        updated_by: "human".to_string(),
        created_at: utc(2026, 1, 1, 0, 0, 0),
        updated_at: utc(2026, 1, 1, 0, 0, 0),
    };
    assert_eq!(score_doc_relevance(&billing_doc, &task), 0);
}

#[test]
fn cron_expr_parses_all_standard_5_field_syntax_and_rejects_invalid() {
    // Every 15 minutes
    let c1 = CronExpr::parse("*/15 * * * *").unwrap();
    let runs1 = c1.preview_next_runs(utc(2026, 6, 1, 10, 0, 0), 4);
    assert_eq!(
        runs1,
        vec![
            utc(2026, 6, 1, 10, 15, 0),
            utc(2026, 6, 1, 10, 30, 0),
            utc(2026, 6, 1, 10, 45, 0),
            utc(2026, 6, 1, 11, 0, 0),
        ]
    );

    // Range + stepped range + list
    let c2 = CronExpr::parse("5,20-40/10 9-11 * * 1-5").unwrap();
    // 2026-06-05 is Friday; 2026-06-06 is Saturday, 2026-06-07 is Sunday, 2026-06-08 is Monday
    let runs2 = c2.preview_next_runs(utc(2026, 6, 5, 11, 25, 0), 5);
    assert_eq!(
        runs2,
        vec![
            utc(2026, 6, 5, 11, 30, 0),
            utc(2026, 6, 5, 11, 40, 0),
            utc(2026, 6, 8, 9, 5, 0),
            utc(2026, 6, 8, 9, 20, 0),
            utc(2026, 6, 8, 9, 30, 0),
        ]
    );

    // DOW 0 and 7 both map to Sunday; range 5-7 = Fri, Sat, Sun
    let c_sun0 = CronExpr::parse("0 8 * * 0").unwrap();
    let c_sun7 = CronExpr::parse("0 8 * * 7").unwrap();
    let base = utc(2026, 6, 5, 0, 0, 0); // Friday
    assert_eq!(c_sun0.next_fire_after(base), Some(utc(2026, 6, 7, 8, 0, 0)));
    assert_eq!(c_sun7.next_fire_after(base), Some(utc(2026, 6, 7, 8, 0, 0)));

    let c_weekend = CronExpr::parse("0 12 * * 5-7").unwrap();
    assert_eq!(
        c_weekend.preview_next_runs(utc(2026, 6, 4, 23, 0, 0), 3),
        vec![
            utc(2026, 6, 5, 12, 0, 0), // Fri
            utc(2026, 6, 6, 12, 0, 0), // Sat
            utc(2026, 6, 7, 12, 0, 0), // Sun
        ]
    );

    // Standard POSIX OR semantics when BOTH dom and dow are restricted
    // June 2026: 1st is Mon, 8th is Mon, 15th is Mon, 10th is Wed
    let c_or = CronExpr::parse("0 9 10 * 1").unwrap();
    assert_eq!(
        c_or.preview_next_runs(utc(2026, 6, 7, 0, 0, 0), 3),
        vec![
            utc(2026, 6, 8, 9, 0, 0),  // Monday (dow)
            utc(2026, 6, 10, 9, 0, 0), // 10th (dom)
            utc(2026, 6, 15, 9, 0, 0), // Monday (dow)
        ]
    );

    // Leap year Feb 29 jump
    let c_leap = CronExpr::parse("30 6 29 2 *").unwrap();
    assert_eq!(
        c_leap.next_fire_after(utc(2025, 3, 1, 0, 0, 0)),
        Some(utc(2028, 2, 29, 6, 30, 0))
    );

    // Year rollover and strictly-after semantics
    let c_nye = CronExpr::parse("59 23 31 12 *").unwrap();
    assert_eq!(
        c_nye.next_fire_after(utc(2026, 12, 31, 23, 59, 0)),
        Some(utc(2027, 12, 31, 23, 59, 0))
    );
    assert_eq!(
        c_nye.next_fire_after(utc(2026, 12, 31, 23, 58, 59)),
        Some(utc(2026, 12, 31, 23, 59, 0))
    );

    // Impossible date Feb 31 -> parses, returns None on next_fire_after
    let c_impossible = CronExpr::parse("0 0 31 2 *").unwrap();
    assert_eq!(c_impossible.next_fire_after(utc(2026, 1, 1, 0, 0, 0)), None);

    // Invalid expressions must be rejected with Validation errors
    for bad in [
        "",
        "* * * *",
        "* * * * * *",
        "60 * * * *",
        "* 24 * * *",
        "* * 0 * *",
        "* * 32 * *",
        "* * * 0 *",
        "* * * 13 *",
        "* * * * 8",
        "*/0 * * * *",
        "10-5 * * * *",
        "1,,2 * * * *",
        ",1 * * * *",
        "1-2-3 * * * *",
        "*/2/3 * * * *",
        "abc * * * *",
    ] {
        assert!(
            matches!(CronExpr::parse(bad), Err(LokiroError::Validation(_))),
            "expected Validation error for cron '{bad}'"
        );
    }
}

#[test]
fn schedule_spec_validation_preview_and_metadata_roundtrip() {
    let now = utc(2026, 6, 1, 10, 0, 0);

    // Once schedule: future ok, past rejected when enabled, allowed when disabled
    let once_spec = TaskScheduleSpec {
        enabled: true,
        kind: ScheduleKind::Once,
        cron_expr: None,
        interval_seconds: None,
        run_at: Some(utc(2026, 6, 1, 11, 0, 0)),
        timezone: "UTC".to_string(),
        priority_override: None,
        run_mode: RunMode::Default,
        dispatch_mode: ScheduleDispatchMode::Live,
        max_runs: None,
        metadata: json!({}),
    };
    assert_eq!(
        validate_and_compute_next_run(&once_spec, now).unwrap(),
        Some(utc(2026, 6, 1, 11, 0, 0))
    );
    assert_eq!(compute_next_run_after_trigger(&once_spec, now, 1).unwrap(), None);

    let mut past_once = once_spec.clone();
    past_once.run_at = Some(utc(2026, 6, 1, 9, 59, 59));
    assert!(validate_and_compute_next_run(&past_once, now).is_err());
    past_once.enabled = false;
    assert_eq!(validate_and_compute_next_run(&past_once, now).unwrap(), None);

    // Interval schedule: < 30s rejected, >= 30s accepted
    let mut interval_spec = TaskScheduleSpec {
        enabled: true,
        kind: ScheduleKind::Interval,
        cron_expr: None,
        interval_seconds: Some(MIN_SCHEDULE_INTERVAL_SECONDS - 1),
        run_at: None,
        timezone: "UTC".to_string(),
        priority_override: Some(100),
        run_mode: RunMode::Turbo,
        dispatch_mode: ScheduleDispatchMode::Mock,
        max_runs: Some(2),
        metadata: json!({ "source": "todo" }),
    };
    assert!(validate_and_compute_next_run(&interval_spec, now).is_err());

    interval_spec.interval_seconds = Some(60);
    assert_eq!(
        validate_and_compute_next_run(&interval_spec, now).unwrap(),
        Some(utc(2026, 6, 1, 10, 1, 0))
    );
    assert_eq!(
        compute_next_run_after_trigger(&interval_spec, now, 1).unwrap(),
        Some(utc(2026, 6, 1, 10, 1, 0))
    );
    assert_eq!(compute_next_run_after_trigger(&interval_spec, now, 2).unwrap(), None);
    assert_eq!(
        preview_schedule_runs(&interval_spec, now, 5).unwrap(),
        vec![utc(2026, 6, 1, 10, 1, 0), utc(2026, 6, 1, 10, 2, 0)]
    );

    // Invalid timezone & max_runs == 0 rejected
    let mut bad_tz = interval_spec.clone();
    bad_tz.timezone = "Asia/Shanghai".to_string();
    assert!(validate_and_compute_next_run(&bad_tz, now).is_err());

    let mut bad_max = interval_spec.clone();
    bad_max.max_runs = Some(0);
    assert!(validate_and_compute_next_run(&bad_max, now).is_err());

    // Cron impossible date rejected by validate_and_compute_next_run even when disabled
    let bad_cron = TaskScheduleSpec {
        enabled: false,
        kind: ScheduleKind::Cron,
        cron_expr: Some("0 0 31 2 *".to_string()),
        interval_seconds: None,
        run_at: None,
        timezone: "UTC".to_string(),
        priority_override: None,
        run_mode: RunMode::Default,
        dispatch_mode: ScheduleDispatchMode::Live,
        max_runs: None,
        metadata: json!({}),
    };
    assert!(validate_and_compute_next_run(&bad_cron, now).is_err());

    // Metadata write / read roundtrip for both Spec and full Record snapshot
    let mut meta = json!({ "existing": true });
    interval_spec.write_to_task_metadata(&mut meta);
    assert_eq!(meta["existing"], json!(true));
    assert_eq!(TaskScheduleSpec::from_task_metadata(&meta), Some(interval_spec.clone()));

    let record = TaskScheduleRecord {
        id: "sched-1".to_string(),
        workspace_id: "ws-1".to_string(),
        task_id: "t-1".to_string(),
        enabled: true,
        kind: ScheduleKind::Interval,
        cron_expr: None,
        interval_seconds: Some(60),
        run_at: None,
        timezone: "UTC".to_string(),
        priority_override: Some(100),
        run_mode: RunMode::Turbo,
        dispatch_mode: ScheduleDispatchMode::Mock,
        next_run_at: Some(utc(2026, 6, 1, 10, 1, 0)),
        last_run_at: None,
        last_run_id: None,
        last_status: ScheduleRunStatus::Idle,
        last_error: None,
        run_count: 0,
        max_runs: Some(2),
        metadata: json!({ "source": "todo" }),
        created_at: now,
        updated_at: now,
    };
    record.write_to_task_metadata(&mut meta);
    assert_eq!(TaskScheduleRecord::from_task_metadata(&meta), Some(record.clone()));
    assert_eq!(TaskScheduleSpec::from_task_metadata(&meta), Some(record.to_spec()));
    assert!(TaskScheduleSpec::remove_from_task_metadata(&mut meta));
    assert_eq!(TaskScheduleSpec::from_task_metadata(&meta), None);
}
