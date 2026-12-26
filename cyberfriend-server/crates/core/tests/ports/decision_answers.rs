//! The words a decision is searched by. The rest of the Python file belongs to other areas.
use cyberfriend_core::app::decisions::model::search_terms;

#[test]
fn filler_words_are_not_searched_for() {
    assert_eq!(search_terms("o deploy"), "deploy");
    assert_eq!(search_terms("the Deploy of the API"), "deploy api");
    assert_eq!(search_terms("a Migração do Banco"), "migração banco");
}
