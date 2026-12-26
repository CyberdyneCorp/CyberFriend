//! That the statement runs, and what comes of it, is in `integration/citation_links`.
use cyberfriend_postgres::sql;

/// Grouping reconstructs each window's sequence from the order of the rows alone. Rows happen to
/// come in that order from a small table without being asked to, so no database test would notice.
#[test]
fn the_membership_statement_orders_by_position() {
    assert!(sql::WINDOW_MESSAGE_IDS.contains("ORDER BY window_id, position"));
}
