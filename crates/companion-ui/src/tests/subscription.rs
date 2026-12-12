use super::*;

fn ls_bucket(window: &str, fraction: f64, disabled: bool, reset: &str) -> LsQuotaBucket {
    LsQuotaBucket {
        window: Some(window.to_string()),
        remaining_fraction: fraction,
        disabled,
        reset_time: Some(reset.to_string()),
    }
}

fn ls_pro_user_status() -> LsUserStatus {
    LsUserStatus {
        email: Some("user@example.com".to_string()),
        user_tier: Some(LsUserTier {
            id: Some("g1-pro-tier".to_string()),
            name: Some("Google AI Pro".to_string()),
        }),
        plan_status: None,
    }
}

#[test]
fn antigravity_subscription_maps_ls_quota_to_contract_wire_json() {
    let quota = LsUserQuotaSummary {
        groups: vec![
            LsQuotaGroup {
                display_name: Some("Gemini Models".to_string()),
                buckets: vec![
                    ls_bucket("weekly", 0.0, false, "2025-12-03T07:02:57Z"),
                    ls_bucket("5h", 0.99998665, true, "2025-11-30T11:16:52Z"),
                ],
            },
            LsQuotaGroup {
                display_name: Some("Empty".to_string()),
                buckets: vec![],
            },
            LsQuotaGroup {
                display_name: Some("Claude and GPT models".to_string()),
                buckets: vec![
                    ls_bucket("weekly", 0.36778185, false, "2025-12-03T07:06:14Z"),
                    ls_bucket("5h", 1.0, false, "2025-11-30T12:09:19Z"),
                ],
            },
        ],
    };
    let sub = AntigravitySubscription::from_ls(&ls_pro_user_status(), &quota).expect("personal");
    assert_eq!(
        serde_json::to_value(&sub).expect("wire JSON"),
        json!({
            "tier_name": "Google AI Pro",
            "email": "user@example.com",
            "groups": [
                {"display_name": "Gemini Models", "buckets": [
                    {"window": "5h", "remaining_fraction": 0.0, "resets_at_ms": 1_764_501_412_000_u64, "disabled": true},
                    {"window": "weekly", "remaining_fraction": 0.0, "resets_at_ms": 1_764_745_377_000_u64, "disabled": false}]},
                {"display_name": "Claude and GPT models", "buckets": [
                    {"window": "5h", "remaining_fraction": 1.0, "resets_at_ms": 1_764_504_559_000_u64, "disabled": false},
                    {"window": "weekly", "remaining_fraction": 0.36778185, "resets_at_ms": 1_764_745_574_000_u64, "disabled": false}]}
            ]
        })
    );
    assert!(!format!("{sub:?}").contains("user@example.com"));
}

#[test]
fn antigravity_subscription_caps_5h_window_only_when_same_group_weekly_is_zero() {
    let status = ls_pro_user_status();
    let quota = LsUserQuotaSummary {
        groups: vec![
            // weekly == 0.0 with 5h > 0 and disabled == false -> 5h forced to 0.0 and disabled = true
            LsQuotaGroup {
                display_name: Some("Weekly Zero Unflagged".to_string()),
                buckets: vec![
                    ls_bucket("5h", 0.8, false, "2025-11-30T11:16:52Z"),
                    ls_bucket("weekly", 0.0, false, "2025-12-03T07:02:57Z"),
                ],
            },
            // weekly == 0.0 with 5h already 0.0 and disabled == false -> preserves disabled = false
            LsQuotaGroup {
                display_name: Some("Both Zero".to_string()),
                buckets: vec![
                    ls_bucket("5h", 0.0, false, "2025-11-30T11:16:52Z"),
                    ls_bucket("weekly", 0.0, false, "2025-12-03T07:02:57Z"),
                ],
            },
            // <1% weekly (0.004) must NOT zero 5h
            LsQuotaGroup {
                display_name: Some("Weekly Under One Percent".to_string()),
                buckets: vec![
                    ls_bucket("5h", 0.75, false, "2025-11-30T11:16:52Z"),
                    ls_bucket("weekly", 0.004, false, "2025-12-03T07:02:57Z"),
                ],
            },
            // missing weekly leaves 5h untouched
            LsQuotaGroup {
                display_name: Some("Missing Weekly".to_string()),
                buckets: vec![ls_bucket("5h", 0.65, false, "2025-11-30T11:16:52Z")],
            },
            // multi-group isolation: unaffected group with healthy weekly keeps 5h intact
            LsQuotaGroup {
                display_name: Some("Healthy Group".to_string()),
                buckets: vec![
                    ls_bucket("5h", 1.0, false, "2025-11-30T12:09:19Z"),
                    ls_bucket("weekly", 0.37, false, "2025-12-03T07:06:14Z"),
                ],
            },
        ],
    };

    let sub = AntigravitySubscription::from_ls(&status, &quota).expect("subscription");
    assert_eq!(sub.groups.len(), 5);

    let g0 = &sub.groups[0];
    assert_eq!(g0.buckets[0].window, "5h");
    assert_eq!(g0.buckets[0].remaining_fraction, 0.0);
    assert!(g0.buckets[0].disabled);
    assert_eq!(g0.buckets[0].resets_at_ms, Some(1_764_501_412_000));

    let g1 = &sub.groups[1];
    assert_eq!(g1.buckets[0].remaining_fraction, 0.0);
    assert!(!g1.buckets[0].disabled);

    let g2 = &sub.groups[2];
    assert_eq!(g2.buckets[0].remaining_fraction, 0.75);
    assert!(!g2.buckets[0].disabled);

    let g3 = &sub.groups[3];
    assert_eq!(g3.buckets[0].remaining_fraction, 0.65);
    assert!(!g3.buckets[0].disabled);

    let g4 = &sub.groups[4];
    assert_eq!(g4.buckets[0].remaining_fraction, 1.0);
    assert!(!g4.buckets[0].disabled);
}

#[test]
fn antigravity_subscription_normalizes_buckets_and_gates_on_tier_and_groups() {
    let named_group = |name: Option<&str>, buckets: Vec<LsQuotaBucket>| LsUserQuotaSummary {
        groups: vec![LsQuotaGroup {
            display_name: name.map(str::to_string),
            buckets,
        }],
    };
    let one_group = |buckets: Vec<LsQuotaBucket>| named_group(Some("Gemini Models "), buckets);
    let status = ls_pro_user_status();

    let sub = AntigravitySubscription::from_ls(
        &LsUserStatus {
            email: Some("  ".to_string()),
            ..status.clone()
        },
        &one_group(vec![
            ls_bucket("daily", 0.5, false, "2025-11-30T12:09:19Z"),
            ls_bucket("", 0.5, false, "2025-11-30T12:09:19Z"),
            LsQuotaBucket::default(),
            ls_bucket("weekly", 1.7, false, "garbage"),
            ls_bucket(" 5h ", -0.2, false, "2025-11-30T12:09:19+00:00"),
        ]),
    )
    .expect("subscription");
    assert_eq!(sub.email, None, "blank email serializes as null");
    let group = &sub.groups[0];
    assert_eq!(group.display_name, "Gemini Models ", "kept verbatim");
    let summary: Vec<(&str, f64, Option<u64>)> = group
        .buckets
        .iter()
        .map(|b| (b.window.as_str(), b.remaining_fraction, b.resets_at_ms))
        .collect();
    assert_eq!(
        summary,
        vec![("5h", 0.0, Some(1_764_504_559_000)), ("weekly", 1.0, None),]
    );

    let tier_id_only = LsUserStatus {
        user_tier: Some(LsUserTier {
            id: Some("g1-pro-tier".to_string()),
            name: Some(String::new()),
        }),
        ..status.clone()
    };
    let valid = one_group(vec![ls_bucket("5h", 1.0, false, "x")]);
    assert_eq!(
        AntigravitySubscription::from_ls(&tier_id_only, &valid).map(|s| s.tier_name),
        Some("g1-pro-tier".to_string())
    );

    let no_tier = LsUserStatus {
        user_tier: None,
        ..status.clone()
    };
    let blank_tier = LsUserStatus {
        user_tier: Some(LsUserTier::default()),
        ..status.clone()
    };
    let valid_buckets = || vec![ls_bucket("5h", 1.0, false, "x")];
    let unnamed = named_group(None, valid_buckets());
    let blank_named = named_group(Some("  "), valid_buckets());
    for (label, user, quota) in [
        ("no tier", &no_tier, &valid),
        ("blank tier", &blank_tier, &valid),
        ("no groups", &status, &LsUserQuotaSummary::default()),
        ("unnamed group", &status, &unnamed),
        ("blank group name", &status, &blank_named),
        (
            "only unknown or empty windows",
            &status,
            &one_group(vec![
                LsQuotaBucket::default(),
                ls_bucket("daily", 1.0, false, "x"),
            ]),
        ),
    ] {
        assert_eq!(
            AntigravitySubscription::from_ls(user, quota),
            None,
            "{label}"
        );
    }
}
