//! The request windows. The rest of the Python file belongs to `app::accounts`.
use chrono::{TimeDelta, TimeZone, Utc};
use cyberfriend_core::ports::accounts::{ProvisioningLimits, ProvisioningRequest, retry_at};

#[test]
fn retry_at_needs_both_windows_clear() {
    let now = Utc.with_ymd_and_hms(2026, 9, 25, 12, 0, 0).unwrap();
    let limits = ProvisioningLimits::default();
    let hours_ago = |hours| now - TimeDelta::hours(hours);
    let days_ago = |days| now - TimeDelta::days(days);

    assert_eq!(retry_at(&[], now, &limits), None);
    assert_eq!(retry_at(&[hours_ago(25)], now, &limits), None);
    let in_22_hours = now + TimeDelta::hours(22);
    assert_eq!(retry_at(&[hours_ago(2)], now, &limits), Some(in_22_hours));

    let mut earlier = vec![days_ago(29), days_ago(10), days_ago(5)];
    let tomorrow = now + TimeDelta::days(1);
    assert_eq!(retry_at(&earlier, now, &limits), Some(tomorrow));
    earlier.push(days_ago(31));
    assert_eq!(retry_at(&earlier, now, &limits), Some(tomorrow));
}

#[test]
fn a_request_does_not_write_the_email_into_a_log() {
    let request = ProvisioningRequest {
        email: "leo@example.com".into(),
        name: Some("Leo".into()),
        locale: None,
    };
    let written = format!("{request:?}");
    assert!(!written.contains("example") && !written.contains("Leo"));
}
