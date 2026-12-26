//! The edge distance and the states. The rest of the Python file belongs to other areas.
use cyberfriend_core::ports::alerts::{AlertState, Edge, LpObservation, edge_distance};
use rust_decimal::Decimal;

#[test]
fn the_nearer_edge_can_be_the_lower_one() {
    let near = edge_distance(95.into(), 90.into(), 200.into());
    assert_eq!(near.edge, Edge::Lower);
    let ratio = Decimal::from(90) / Decimal::from(95);
    assert_eq!(near.percent, (Decimal::ONE - ratio) * Decimal::from(100));
}

/// The answers of the Python release.
#[test]
fn a_tie_is_the_upper_edge_and_a_price_past_a_bound_is_at_it() {
    for (prices, percent, edge) in [
        ([100, 90, 110], 10, Edge::Upper),
        ([0, 1, 2], 0, Edge::Lower),
        ([300, 100, 200], 0, Edge::Upper),
    ] {
        let [price, low, high] = prices.map(Decimal::from);
        let near = edge_distance(price, low, high);
        assert_eq!((near.percent, near.edge), (percent.into(), edge));
    }
}

#[test]
fn a_bound_too_far_out_to_divide_does_not_stop_the_sweep() {
    let price = Decimal::new(1, 10);
    let near = edge_distance(price, Decimal::ZERO, Decimal::MAX);
    assert_eq!((near.percent, near.edge), (100.into(), Edge::Lower));
}

#[test]
fn the_upper_tick_is_outside_the_range() {
    let at = |tick| LpObservation {
        owned: true,
        liquidity: 1,
        tick,
        tick_lower: -10,
        tick_upper: 10,
        ..LpObservation::default()
    };
    assert_eq!(at(-10).state(), AlertState::InRange);
    assert_eq!(at(10).state(), AlertState::OutOfRange);
    assert_eq!(at(-11).state(), AlertState::OutOfRange);
    let sold = LpObservation {
        owned: false,
        ..at(0)
    };
    let emptied = LpObservation {
        liquidity: 0,
        ..at(0)
    };
    assert_eq!(sold.state(), AlertState::Closed);
    assert_eq!(emptied.state(), AlertState::Closed);
}
