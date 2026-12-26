//! The switch of scheduled questions.
use cyberfriend_server::composition::build_schedules;

use crate::support::{no_database, settings};

#[tokio::test]
async fn an_operator_can_switch_it_off() {
    let pool = no_database();
    assert!(build_schedules(&settings(&[]), &pool).is_none());
    let enabled = settings(&[("SCHEDULED_TASKS_ENABLED", "true")]);
    assert!(build_schedules(&enabled, &pool).is_some());
}
