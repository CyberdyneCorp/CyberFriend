//! What `/privacy` states about keeping data is what the deployment is configured with.
use cyberfriend_core::app::privacy::RetentionFacts;
use cyberfriend_server::composition::retention_facts;

use crate::support::{load, settings};

#[test]
fn backup_retention_is_unset_by_default_and_when_blank() {
    let kept = |days| settings(&[("BACKUP_RETENTION_DAYS", days)]).backup_retention_days;
    assert_eq!(settings(&[]).backup_retention_days, None);
    assert_eq!(kept(""), None);
    assert_eq!(kept("14"), Some(14));
}

#[test]
fn a_zero_backup_retention_is_refused() {
    assert!(load(&[("BACKUP_RETENTION_DAYS", "0")]).is_err());
}

/// Tracing is claimed only where something would be exported: enabled, and with a host. That the
/// report carries these facts is checked by `integration/people`.
#[test]
fn build_privacy_states_the_configured_retention() {
    let host = ("LANGFUSE_HOST", "https://lf.example");
    let cases: [(&[(&str, &str)], bool); 3] = [
        (&[("TRACING_ENABLED", "true"), host], true),
        (&[("TRACING_ENABLED", "true")], false),
        (&[("TRACING_ENABLED", "false"), host], false),
    ];
    for (changes, tracing) in cases {
        let periods = [
            ("TRACE_RETENTION_DAYS", "45"),
            ("MEMORY_RETENTION_DAYS", "7"),
            ("BACKUP_RETENTION_DAYS", "14"),
        ];
        let stated = retention_facts(&settings(&[&periods, changes].concat()));
        let expected = RetentionFacts {
            tracing,
            trace_retention_days: 45,
            memory_retention_days: 7,
            backup_retention_days: Some(14),
        };
        assert_eq!(stated, expected, "{changes:?}");
    }
}
