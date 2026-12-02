use super::*;

fn lookups() -> Lookups {
    Lookups {
        series: Some(vec![PickOption::new(
            "resources.cpu.total_pct",
            "CPU total",
        )]),
        apps: Some(vec![PickOption::new("app-1", "Chrome")]),
        targets: Some(vec![PickOption::new("t1", "Router")]),
    }
}

fn filled(lookups: &Lookups) -> RuleEditor {
    let mut editor = RuleEditor::blank(lookups);
    editor.apply(RuleEdit::Name("CPU hot".into()), lookups);
    editor.apply(RuleEdit::ToggleChannel("desktop".into()), lookups);
    editor.apply(RuleEdit::Series("resources.cpu.total_pct".into()), lookups);
    editor.apply(RuleEdit::Threshold("90".into()), lookups);
    editor.apply(RuleEdit::Hysteresis("5".into()), lookups);
    editor.apply(RuleEdit::ForSeconds("60".into()), lookups);
    editor
}

#[test]
fn a_metric_threshold_rule_is_built_from_typed_values() {
    let lookups = lookups();
    let rule = filled(&lookups).to_rule().expect("valid");
    assert_eq!(rule.name, "CPU hot");
    assert_eq!(rule.channels, vec!["desktop".to_owned()]);
    assert_eq!(rule.cooldown_secs, 300);
    assert_eq!(
        rule.kind,
        RuleKind::MetricThreshold {
            series: "resources.cpu.total_pct".into(),
            comparison: Comparison::Above,
            threshold: 90.0,
            hysteresis: 5.0,
            for_ms: 60_000,
        }
    );
}

#[test]
fn a_blank_draft_cannot_be_saved() {
    let editor = RuleEditor::blank(&Lookups::default());
    let errors = editor.errors();
    assert!(errors.name.is_some() && errors.series.is_some() && errors.channels.is_some());
    assert!(editor.to_rule().is_none());
}

#[test]
fn unparsable_numbers_block_saving_without_losing_the_last_good_value() {
    let lookups = lookups();
    let mut editor = filled(&lookups);
    editor.apply(RuleEdit::Cooldown("-1".into()), &lookups);
    assert!(editor.errors().cooldown_secs.is_some());
    assert!(editor.to_rule().is_none());
    editor.apply(RuleEdit::Cooldown("30".into()), &lookups);
    assert_eq!(editor.to_rule().expect("valid").cooldown_secs, 30);

    editor.apply(RuleEdit::ForSeconds("abc".into()), &lookups);
    assert!(editor.errors().for_ms.is_some());
    editor.apply(RuleEdit::ForSeconds("10".into()), &lookups);
    assert!(editor.errors().for_ms.is_none());

    editor.apply(RuleEdit::Threshold("".into()), &lookups);
    assert!(editor.errors().threshold.is_some());
    editor.apply(RuleEdit::Hysteresis("-2".into()), &lookups);
    assert!(editor.errors().hysteresis.is_some());
}

#[test]
fn switching_kind_starts_that_kind_from_its_defaults() {
    let lookups = lookups();
    let mut editor = filled(&lookups);
    editor.apply(RuleEdit::Kind(RuleKindTag::InstallChange), &lookups);
    assert_eq!(
        editor.rule().kind,
        default_rule_kind(RuleKindTag::InstallChange)
    );
    assert!(editor.errors().kinds.is_some());
    editor.apply(
        RuleEdit::ToggleInstall(InstallChangeKind::Installed),
        &lookups,
    );
    editor.apply(
        RuleEdit::InstallSource(Some(PackageSourceKind::Winget)),
        &lookups,
    );
    assert!(editor.to_rule().is_some());
}

#[test]
fn picking_a_reporting_series_fills_the_series_and_keeps_it_selected() {
    let lookups = lookups();
    let mut editor = RuleEditor::blank(&lookups);
    let option = lookups.series.as_ref().unwrap()[0].clone();
    editor.apply(
        RuleEdit::SeriesPicker(ComboboxMessage::Selected(option.clone())),
        &lookups,
    );
    let RuleKind::MetricThreshold { series, .. } = &editor.rule().kind else {
        panic!("kind changed");
    };
    assert_eq!(series, "resources.cpu.total_pct");
    assert_eq!(editor.series_picker.selected(), Some(&option));
}

#[test]
fn typed_series_text_is_committed_with_enter() {
    let lookups = lookups();
    let mut editor = RuleEditor::blank(&lookups);
    editor.apply(
        RuleEdit::SeriesPicker(ComboboxMessage::Input("custom.series_x".into())),
        &lookups,
    );
    editor.submit(&lookups);
    let RuleKind::MetricThreshold { series, .. } = &editor.rule().kind else {
        panic!("kind changed");
    };
    assert_eq!(series, "custom.series_x");
    assert!(lookups.series_not_reporting(series));
    assert_eq!(
        editor.series_picker.selected().map(|o| o.value.as_str()),
        Some("custom.series_x")
    );
}

#[test]
fn typed_target_and_app_ids_are_accepted() {
    let lookups = lookups();
    let mut editor = RuleEditor::blank(&lookups);
    editor.apply(RuleEdit::Kind(RuleKindTag::Reachability), &lookups);
    editor.apply(
        RuleEdit::Target(ComboboxMessage::Input("t-typed".into())),
        &lookups,
    );
    editor.submit(&lookups);
    let RuleKind::Reachability { target_id, .. } = &editor.rule().kind else {
        panic!("kind changed");
    };
    assert_eq!(target_id.as_deref(), Some("t-typed"));
}

#[test]
fn a_typed_series_that_is_not_listed_only_warns() {
    let lookups = lookups();
    let mut editor = filled(&lookups);
    editor.apply(RuleEdit::Series("resources.cpu.nope".into()), &lookups);
    let RuleKind::MetricThreshold { series, .. } = &editor.rule().kind else {
        panic!("kind changed");
    };
    assert!(lookups.series_not_reporting(series));
    assert!(editor.to_rule().is_some());
}

#[test]
fn scope_pickers_select_and_clear_a_target() {
    let lookups = lookups();
    let mut editor = RuleEditor::blank(&lookups);
    editor.apply(RuleEdit::Kind(RuleKindTag::Reachability), &lookups);
    editor.apply(
        RuleEdit::Target(ComboboxMessage::Selected(PickOption::new("t1", "Router"))),
        &lookups,
    );
    let RuleKind::Reachability { target_id, .. } = &editor.rule().kind else {
        panic!("kind changed");
    };
    assert_eq!(target_id.as_deref(), Some("t1"));
    editor.apply(
        RuleEdit::Target(ComboboxMessage::Selected(PickOption::new("", "Any target"))),
        &lookups,
    );
    let RuleKind::Reachability { target_id, .. } = &editor.rule().kind else {
        panic!("kind changed");
    };
    assert_eq!(target_id, &None);
}

#[test]
fn a_stored_scope_the_agent_does_not_list_still_displays() {
    let lookups = lookups();
    let rule = Rule {
        id: "r".into(),
        name: "n".into(),
        enabled: true,
        severity: Severity::Info,
        kind: RuleKind::Reachability {
            target_id: Some("gone".into()),
            kinds: vec![ReachabilityEventKind::EndpointDown],
        },
        channels: vec!["c".into()],
        cooldown_secs: 0,
    };
    let editor = RuleEditor::edit(&rule, &lookups);
    assert_eq!(
        editor.target_picker.selected().map(|o| o.value.as_str()),
        Some("gone")
    );
    assert!(lookups.target_not_configured("gone"));
    assert!(!editor.is_new());
}

#[test]
fn exclusions_can_be_added_edited_and_removed() {
    let lookups = lookups();
    let mut editor = RuleEditor::blank(&lookups);
    editor.apply(RuleEdit::Kind(RuleKindTag::NetworkActivity), &lookups);
    editor.apply(RuleEdit::AddExclusion, &lookups);
    editor.apply(RuleEdit::ExclusionField(0, ExclusionField::Path), &lookups);
    editor.apply(
        RuleEdit::ExclusionPattern(0, r"^C:\\Windows\\".into()),
        &lookups,
    );
    let RuleKind::NetworkActivity { exclude, .. } = &editor.rule().kind else {
        panic!("kind changed");
    };
    assert_eq!(exclude.len(), 1);
    assert_eq!(exclude[0].field, ExclusionField::Path);
    editor.apply(RuleEdit::RemoveExclusion(0), &lookups);
    let RuleKind::NetworkActivity { exclude, .. } = &editor.rule().kind else {
        panic!("kind changed");
    };
    assert!(exclude.is_empty());
}

#[test]
fn channels_toggle_on_and_off() {
    let lookups = lookups();
    let mut editor = RuleEditor::blank(&lookups);
    editor.apply(RuleEdit::ToggleChannel("a".into()), &lookups);
    editor.apply(RuleEdit::ToggleChannel("b".into()), &lookups);
    editor.apply(RuleEdit::ToggleChannel("a".into()), &lookups);
    assert_eq!(editor.rule().channels, vec!["b".to_owned()]);
}
