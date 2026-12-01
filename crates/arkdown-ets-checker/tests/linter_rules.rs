use std::collections::BTreeSet;

use arkdown_ets_checker::{ARKTS_LINTER_RULES, SkipLinter};

#[test]
fn builtin_rule_registry_is_unique_and_non_empty() {
    assert_eq!(ARKTS_LINTER_RULES.len(), 107);
    let mut seen = BTreeSet::new();
    for rule in ARKTS_LINTER_RULES {
        assert!(!rule.name.is_empty());
        assert!(!rule.description.is_empty());
        assert!(
            seen.insert(rule.name.to_ascii_lowercase()),
            "duplicate linter rule: {}",
            rule.name
        );
    }
}

#[test]
fn skip_linter_parses_single_comma_separated_case_insensitive_and_alias_rules() {
    let parsed = SkipLinter::parse_rules([
        "arkts-no-var,ARKTS-SENDABLE-TYPEALIAS-DECLARATION",
        "arkts-no-side-effect-import-in-ts-import-ets",
    ])
    .expect("valid rules must parse");

    let expected = BTreeSet::from([
        "arkts-no-var".to_string(),
        "arkts-sendable-typeAlias-declaration".to_string(),
        "artkts-no-side-effect-import-in-ts-import-ets".to_string(),
    ]);
    assert_eq!(parsed, SkipLinter::Rules(expected));
}

#[test]
fn skip_linter_rejects_empty_and_unknown_rules() {
    assert!(SkipLinter::parse_rules([""]).is_err());
    assert!(SkipLinter::parse_rules(["arkts-no-var,"]).is_err());
    let err = SkipLinter::parse_rules(["arkts-not-a-real-rule"]).unwrap_err();
    assert!(err.contains("ARKDOWN_INVALID_SKIP_LINTER"), "{err}");
    assert!(err.contains("arkts-not-a-real-rule"), "{err}");
}

#[test]
fn skip_linter_extracts_rule_names_and_filters_diagnostics() {
    assert_eq!(
        SkipLinter::extract_rule_name(
            "Universal module definitions (UMD) are not supported (arkts-no-umd)"
        ),
        Some("arkts-no-umd")
    );
    assert_eq!(
        SkipLinter::extract_rule_name(
            "Non-declaration statements in namespaces are not supported (single semicolons are considered as empty non-delcaration statements) (arkts-no-ns-statements)"
        ),
        Some("arkts-no-ns-statements")
    );
    assert_eq!(
        SkipLinter::extract_rule_name(
            "Side effect import is not allowed for importing from ets to ts file (artkts-no-side-effect-import-in-ts-import-ets)"
        ),
        Some("artkts-no-side-effect-import-in-ts-import-ets")
    );
    assert_eq!(
        SkipLinter::extract_rule_name("Type 'string' is not assignable to type 'number'."),
        None
    );

    let policy = SkipLinter::parse_rules(["arkts-no-var"]).unwrap();
    assert!(policy.skips_diagnostic("Use \"let\" instead of \"var\" (arkts-no-var)"));
    assert!(
        !policy.skips_diagnostic("Use explicit types instead of \"any\" (arkts-no-any-unknown)")
    );
    assert!(
        SkipLinter::All
            .skips_diagnostic("Use explicit types instead of \"any\" (arkts-no-any-unknown)")
    );
    assert!(!SkipLinter::None.skips_diagnostic("Use \"let\" instead of \"var\" (arkts-no-var)"));
}

#[test]
fn skip_linter_subset_lattice_matches_cache_certification_rules() {
    let var_only = SkipLinter::parse_rules(["arkts-no-var"]).unwrap();
    let var_and_any = SkipLinter::parse_rules(["arkts-no-var", "arkts-no-any-unknown"]).unwrap();
    let any_only = SkipLinter::parse_rules(["arkts-no-any-unknown"]).unwrap();

    assert!(SkipLinter::None.is_subset_of(&SkipLinter::None));
    assert!(SkipLinter::None.is_subset_of(&var_only));
    assert!(SkipLinter::None.is_subset_of(&SkipLinter::All));
    assert!(!SkipLinter::All.is_subset_of(&SkipLinter::None));
    assert!(!SkipLinter::All.is_subset_of(&var_only));
    assert!(SkipLinter::All.is_subset_of(&SkipLinter::All));
    assert!(var_only.is_subset_of(&var_and_any));
    assert!(var_only.is_subset_of(&SkipLinter::All));
    assert!(!var_and_any.is_subset_of(&var_only));
    assert!(!var_only.is_subset_of(&any_only));
}
