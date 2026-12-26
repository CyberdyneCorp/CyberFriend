//! Personal facts, reached from the composed ask service.
use std::sync::Arc;

use cyberfriend_core::{
    app::{clock::fixed_clock, facts::PersonalFactsService},
    ports::facts::FactKind,
    testing::fact_store::FakeFactStore,
};
use cyberfriend_server::composition::{AskParts, build_ask_service};

use crate::support::{Answers, GENERAL, LEAD, ask, now, person, readers};

/// With the service a "call me ..." is kept. Without it nothing is kept and nothing claims to have
/// kept it. Either way it is never searched for.
#[tokio::test]
async fn the_composed_ask_service_holds_the_fact_service() {
    for wired in [true, false] {
        let store = Arc::new(FakeFactStore::default());
        let answers = Answers::saying("ok");
        let facts = PersonalFactsService::new(store.clone());
        let parts = AskParts {
            facts: wired.then(|| Arc::new(facts)),
            ..AskParts::default()
        };
        let asks = build_ask_service(readers(), answers.clone(), parts, fixed_clock(now()));
        let answer = ask(&asks, LEAD, "call me Leo", Some(GENERAL)).await;
        let kept = vec![(person(LEAD), FactKind::PreferredName)];
        assert_eq!(store.held(), if wired { kept } else { Vec::new() });
        assert_eq!(answer.text.contains("Leo"), wired, "{}", answer.text);
        assert!(answers.seen.get().is_empty(), "searched for");
    }
}
