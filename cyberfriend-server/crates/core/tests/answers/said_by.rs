//! The said-by route: what is recognised, who it resolves to, what is said back.
//!
//! The parser half is a labelled eval, in both languages, including subjects that are not people and
//! questions another route owns. The service half records every viewer and query, so what is asserted
//! is what the route *asks for*.
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use chrono_tz::{America::Sao_Paulo, Tz};
use cyberfriend_core::{
    app::{
        clock::fixed_clock,
        language::Language::{self, English as EN, Portuguese as PT},
        people::matching,
        reasoning::{
            contract::{DEPENDENCY_FAILED_TEXT, Decision, RunStatus},
            evidence::Evidence,
            features,
        },
        said_by::{
            PersonSlot::{self, Asker, Mention},
            SaidByOutcome, SaidByService, said_by_request, span_words,
        },
    },
    domain::{
        audience::DeliveryMode,
        identity::{ChannelRef, Viewer},
        messages::Message,
        search::{PersonCandidate, SearchHit, SearchQuery},
    },
    ports::store::SearchBackend,
};

use crate::support::{
    corpus::{Retrieval, Writer, channels, question_in, window},
    person, utc,
};

const TZ: Tz = Sao_Paulo;
/// Thursday 24 September 2026, noon in Sao Paulo.
const NOW: &str = "2026-09-24T15:00:00Z";
const BOTH: [i64; 2] = [100, 300];
const ABOUT_PRICING: &str = "what did Ana say about pricing?";

fn candidate(id: i64, name: &str) -> PersonCandidate {
    PersonCandidate {
        ref_: person(id),
        display: name.into(),
    }
}

fn ana() -> PersonCandidate {
    candidate(21, "Ana Souza")
}

fn joao_silva() -> PersonCandidate {
    candidate(31, "João Silva")
}

fn joao_pereira() -> PersonCandidate {
    candidate(32, "Joao Pereira")
}

fn name(typed: &str) -> PersonSlot {
    PersonSlot::Name(typed.into())
}

type Parsed = (PersonSlot, String, Option<String>, Language);

fn parse(text: &str) -> Option<Parsed> {
    let found = said_by_request(text, utc(NOW), TZ)?;
    let label = found.span.map(|span| span.label.to_string());
    Some((found.person, found.topic, label, found.language))
}

// --- the labelled eval -------------------------------------------------------

#[test]
fn recognised() {
    #[rustfmt::skip]
    let cases = [
        ("o que o João disse sobre o deploy semana passada?", name("João"), "o deploy",
         Some("last_week"), PT),
        ("what did Ana say about pricing yesterday?", name("Ana"), "pricing", Some("yesterday"), EN),
        ("o que eu falei sobre X?", Asker, "X", None, PT),
        ("<@123> comentou algo sobre Y ontem?", Mention(123), "Y", Some("yesterday"), PT),
        ("<@!123> falou sobre o deploy?", Mention(123), "o deploy", None, PT),
        ("oque o joao falou do deploy", name("joao"), "deploy", None, PT),
        ("o q a Ana escreveu sobre a migração hoje", name("Ana"), "a migração", Some("today"), PT),
        ("o que a Ana achou do novo layout?", name("Ana"), "novo layout", None, PT),
        ("o que o João Silva disse ontem sobre o deploy?", name("João Silva"), "o deploy",
         Some("yesterday"), PT),
        ("o que o João disse sobre o deploy da semana passada?", name("João"), "o deploy",
         Some("last_week"), PT),
        ("o que o Leo disse este mês?", name("Leo"), "", Some("this_month"), PT),
        ("a Ana comentou alguma coisa sobre o preço?", name("Ana"), "o preço", None, PT),
        ("What did I say about the release?", Asker, "the release", None, EN),
        ("did Leo mention anything about the migration last week?", name("Leo"), "the migration",
         Some("last_week"), EN),
        ("what has Leo written about the roadmap this month?", name("Leo"), "the roadmap",
         Some("this_month"), EN),
        ("what did Ana say", name("Ana"), "", None, EN),
        ("what does Bea think about the rollout?", name("Bea"), "the rollout", None, EN),
        ("what did Ana say about pricing since monday?", name("Ana"), "pricing",
         Some("since:monday"), EN),
        // About the record, not a live figure: the market route declines it.
        ("what did Leo say about the bitcoin price today?", name("Leo"), "the bitcoin price",
         Some("today"), EN),
        // Typed, not autocompleted: "@Maria" is a name, resolved like any other.
        ("@Maria comentou algo sobre Y ontem?", name("Maria"), "Y", Some("yesterday"), PT),
        ("o que a @Ana disse sobre o deploy?", name("Ana"), "o deploy", None, PT),
        // A link word and its article both go with the span cut out after them.
        ("what did Leo say about X in the last 3 days?", name("Leo"), "X", Some("last_3_days"), EN),
        ("o que a Ana disse sobre o plano a?", name("Ana"), "o plano a", None, PT),
        // A month alone is a topic, not a time.
        ("o que o João disse sobre o evento de setembro?", name("João"), "o evento de setembro",
         None, PT),
        // From production: who it was said to fell outside every shape, and the ordinary route has no
        // date filter, so "hoje" was answered from months-old messages.
        ("oque <@713763086305329162> falou com voce hoje ?", Mention(713_763_086_305_329_162), "",
         Some("today"), PT),
        ("o que o Leo te falou hoje?", name("Leo"), "", Some("today"), PT),
        ("o que a Ana me disse sobre o deploy ontem?", name("Ana"), "o deploy", Some("yesterday"),
         PT),
        ("o que o João falou comigo semana passada?", name("João"), "", Some("last_week"), PT),
        ("o que a Ana disse pra mim sobre wallet?", name("Ana"), "wallet", None, PT),
        ("what did Ana tell you today?", name("Ana"), "", Some("today"), EN),
        ("what did Ana say to me about the deploy yesterday?", name("Ana"), "the deploy",
         Some("yesterday"), EN),
    ];
    for (text, who, topic, span, language) in cases {
        let expected = (who, topic.to_owned(), span.map(str::to_owned), language);
        assert_eq!(parse(text), Some(expected), "{text}");
    }
}

#[test]
fn not_recognised() {
    for text in [
        // Not a person, or not one person.
        "what did the docs say about X",
        "what did you say about X",
        "o que ele disse",
        "o que o pessoal falou sobre o deploy?",
        "what did Ana and Bea say about X",
        "what did everyone say about pricing",
        // Another route owns it.
        "o que o João me pediu",
        "what did Ana ask me to do?",
        "o que eu perdi no <#100>",
        "what did I miss in <#100>?",
        // More than one thing, or more than one span.
        "what did Ana say about pricing and whether Bea replied?",
        "o que o João disse desde segunda até quarta?",
        "o que o João disse hoje e ontem?",
        // A time no rule can read: dropping it would search all of history.
        "o que o João disse de 1 a 5 de setembro?",
        "what did Leo say about X between monday and wednesday?",
        "o que o joao disse sobre X de segunda a quarta?",
        "what did Leo say about the deploy on monday?",
        "o que a Ana falou sobre o deploy na sexta-feira?",
        "what did Ana say about pricing on september 5?",
        "@everyone comentou algo sobre Y?",
        // A shape the route cannot answer faithfully.
        "what did Ana say in #general about pricing",
        "eu falei sobre isso ontem",
        // Ordinary questions.
        "what is the deploy plan?",
        "quando o deploy vai sair?",
        "who said the deploy is on friday?",
    ] {
        assert_eq!(parse(text), None, "{text}");
    }
}

#[test]
fn the_span_is_the_deployments_calendar_week() {
    let found = said_by_request("o que o João disse semana passada?", utc(NOW), TZ);
    let span = found.unwrap().span.unwrap();
    // Monday 14 to Monday 21 September, local midnights (UTC-3).
    assert_eq!(span.start, utc("2026-09-14T03:00:00Z"));
    assert_eq!(span.end, utc("2026-09-21T03:00:00Z"));
}

#[test]
fn the_span_is_stated_in_local_dates() {
    for (text, language, expected) in [
        (
            "o que o João disse semana passada?",
            PT,
            " de 14/09 a 20/09",
        ),
        ("what did Ana say last week?", EN, " from 14 Sep to 20 Sep"),
        ("o que o João disse ontem?", PT, " em 23/09"),
        ("what did Ana say since monday?", EN, " since 21 Sep"),
    ] {
        let found = said_by_request(text, utc(NOW), TZ).unwrap();
        let words = span_words(found.span.as_ref(), TZ, language);
        assert_eq!(words, expected, "{text}");
    }
}

// --- name matching -----------------------------------------------------------

#[test]
fn an_exact_full_name_beats_a_first_name() {
    let people = [joao_silva(), joao_pereira(), candidate(33, "João Silveira")];
    assert_eq!(matching("joão silva", people, 6), [joao_silva()]);
}

#[test]
fn a_first_name_matches_everyone_who_has_it_accents_aside() {
    let people = [joao_silva(), joao_pereira(), ana()];
    assert_eq!(matching("Joao", people, 6), [joao_pereira(), joao_silva()]);
}

#[test]
fn a_prefix_and_a_surname_match() {
    let leo = candidate(41, "Leonardo Moreira");
    let people = [leo.clone(), ana()];
    assert_eq!(
        matching("Leo", people.clone(), 6),
        std::slice::from_ref(&leo)
    );
    assert_eq!(matching("Souza", people, 6), [ana()]);
    // One letter matches half the server.
    assert_eq!(matching("L", [leo], 6), []);
}

#[test]
fn the_list_is_capped() {
    let many = (0..10).map(|id| candidate(id, &format!("Ana {id}")));
    assert_eq!(matching("ana", many, 6).len(), 6);
}

// --- the service ---------------------------------------------------------------

/// The people a name may refer to. `down` fails the lookup.
#[derive(Default)]
struct People {
    found: Vec<PersonCandidate>,
    down: bool,
    viewers: Mutex<Vec<Viewer>>,
}

impl People {
    fn named<const N: usize>(found: [PersonCandidate; N]) -> Arc<Self> {
        Arc::new(Self {
            found: found.into(),
            ..Self::default()
        })
    }

    fn down() -> Arc<Self> {
        Arc::new(Self {
            down: true,
            ..Self::default()
        })
    }

    fn viewers(&self) -> Vec<Viewer> {
        self.viewers.lock().unwrap().clone()
    }
}

#[async_trait]
impl SearchBackend for People {
    async fn people_named(
        &self,
        viewer: &Viewer,
        _: &str,
        limit: usize,
    ) -> anyhow::Result<Vec<PersonCandidate>> {
        anyhow::ensure!(!self.down, "database down");
        self.viewers.lock().unwrap().push(viewer.clone());
        Ok(self.found.iter().take(limit).cloned().collect())
    }

    async fn search(&self, _: &Viewer, _: &SearchQuery) -> anyhow::Result<Vec<SearchHit>> {
        anyhow::bail!("only names are looked up")
    }

    async fn thread_context(&self, _: &Viewer, _: i64, _: usize) -> anyhow::Result<Vec<Message>> {
        anyhow::bail!("only names are looked up")
    }

    async fn list_channels(&self, _: &Viewer) -> anyhow::Result<Vec<ChannelRef>> {
        anyhow::bail!("only names are looked up")
    }
}

fn said_by_ana(text: &str) -> Evidence {
    Evidence {
        author_display: "Ana Souza".into(),
        message_ids: vec![42],
        ..window(100, 42, text)
    }
}

fn pricing() -> Arc<Retrieval> {
    Retrieval::finding([said_by_ana("Ana: pricing goes up")])
}

fn nothing() -> Arc<Retrieval> {
    Retrieval::finding([])
}

fn writer() -> Arc<Writer> {
    Writer::new("Ana said pricing goes up.")
}

async fn ask_with(
    people: &Arc<People>,
    retrieval: &Arc<Retrieval>,
    writer: Arc<Writer>,
    text: &str,
    readable: &[i64],
) -> SaidByOutcome {
    let service = SaidByService::new(retrieval.clone(), writer, people.clone(), TZ)
        .with_clock(fixed_clock(utc(NOW)));
    let request = service.recognise(text).unwrap();
    let mode = DeliveryMode::DirectMessage;
    let question = question_in(mode, &person(7), text, &BOTH, readable);
    service.answer(&question, &request).await.unwrap()
}

async fn ask(people: &Arc<People>, retrieval: &Arc<Retrieval>, text: &str) -> SaidByOutcome {
    ask_with(people, retrieval, writer(), text, &BOTH).await
}

fn text_of(outcome: &SaidByOutcome) -> &str {
    &outcome.answer().unwrap().text
}

#[tokio::test]
async fn a_unique_person_is_searched_by_author_topic_and_span() {
    let (people, retrieval, writer) = (People::named([ana()]), pricing(), writer());
    let text = "o que a Ana disse sobre pricing ontem?";
    let outcome = ask_with(&people, &retrieval, writer.clone(), text, &BOTH).await;

    assert_eq!(outcome.decision.outcome(), "resolved");
    assert_eq!(outcome.decision.model_calls(), 0);
    let [query] = &retrieval.queries()[..] else {
        panic!("one search");
    };
    assert_eq!(query.authors, Some([person(21)].into()));
    assert_eq!(query.text, "pricing");
    assert_eq!(query.since, Some(utc("2026-09-23T03:00:00Z")));
    assert_eq!(query.until, Some(utc("2026-09-24T03:00:00Z")));
    let header = "-# O que Ana Souza disse sobre pricing em 23/09:";
    assert!(text_of(&outcome).starts_with(header));
    let cited: Vec<_> = outcome.answer().unwrap().citations.iter().collect();
    assert_eq!(cited.len(), 1);
    assert_eq!(cited[0].message_id, 42);
    let asked = &writer.questions()[0];
    assert!(asked.contains("Ana Souza") && asked.contains("Attribute nothing to anyone else"));
}

#[tokio::test]
async fn resolution_and_retrieval_run_as_the_asker_narrowed_by_the_room() {
    let (people, retrieval) = (People::named([ana()]), pricing());
    ask_with(&people, &retrieval, writer(), ABOUT_PRICING, &[100]).await;
    let narrowed = channels(&[100]);
    assert_eq!(people.viewers()[0].visible_channels, narrowed);
    assert_eq!(retrieval.viewers()[0].visible_channels, narrowed);
}

#[tokio::test]
async fn several_candidates_ask_which_with_no_search_and_no_model() {
    let people = People::named([joao_silva(), joao_pereira()]);
    let (retrieval, writer) = (nothing(), writer());
    let text = "o que o João disse?";
    let outcome = ask_with(&people, &retrieval, writer.clone(), text, &BOTH).await;

    assert_eq!(outcome.decision.outcome(), "ambiguous");
    assert_eq!(
        text_of(&outcome),
        "Qual João? João Silva, Joao Pereira. Mencione a pessoa com @ ou use o nome completo."
    );
    // Not remembered.
    assert_eq!(outcome.answer().unwrap().consulted_channels, None);
    assert!(retrieval.queries().is_empty() && writer.questions().is_empty());
}

#[tokio::test]
async fn the_which_reply_is_in_english_for_an_english_question() {
    let people = People::named([joao_silva(), joao_pereira()]);
    let outcome = ask(&people, &nothing(), "what did João say?").await;
    assert!(text_of(&outcome).starts_with("Which João? João Silva, Joao Pereira."));
}

#[tokio::test]
async fn people_who_share_a_name_are_told_apart_only_by_a_mention() {
    let twin = candidate(33, "João Silva");
    let people = People::named([joao_silva(), twin, joao_pereira()]);
    let outcome = ask(&people, &nothing(), "o que o João disse?").await;
    assert_eq!(
        text_of(&outcome),
        "Qual João? João Silva, Joao Pereira. Mais de uma pessoa usa esse nome: mencione a pessoa \
         com @."
    );
}

#[tokio::test]
async fn nobody_by_that_name_falls_through() {
    let retrieval = nothing();
    let outcome = ask(
        &People::named([]),
        &retrieval,
        "what did Zed say about pricing?",
    )
    .await;
    assert_eq!(outcome.answer(), None);
    assert_eq!(outcome.decision.outcome(), "fallback");
    assert!(retrieval.queries().is_empty());
}

#[tokio::test]
async fn the_asker_and_a_mention_need_no_lookup() {
    let (people, retrieval) = (People::named([ana()]), pricing());
    let mine = ask(&people, &retrieval, "o que eu disse sobre pricing?").await;
    let mentioned = ask(&people, &retrieval, "what did <@21> say about pricing?").await;

    assert!(people.viewers().is_empty());
    let authors: Vec<_> = retrieval.queries().into_iter().map(|q| q.authors).collect();
    assert_eq!(
        authors,
        [Some([person(7)].into()), Some([person(21)].into())]
    );
    assert!(text_of(&mine).starts_with("-# O que você disse"));
    assert!(text_of(&mentioned).starts_with("-# What Ana Souza said about pricing:"));
}

#[tokio::test]
async fn nothing_found_is_one_sentence_whoever_it_is_about() {
    let by_name = ask(&People::named([ana()]), &nothing(), ABOUT_PRICING).await;
    let mention = "what did <@21> say about pricing?";
    let by_mention = ask(&People::named([]), &nothing(), mention).await;
    assert_eq!(
        text_of(&by_name),
        "I found nothing Ana Souza said about pricing in the channels I can search here."
    );
    assert_eq!(
        text_of(&by_mention),
        "I found nothing <@21> said about pricing in the channels I can search here."
    );
}

#[tokio::test]
async fn nothing_the_model_could_cite_reads_as_nothing_found() {
    let retrieval = Retrieval::finding([said_by_ana("Ana: lunch")]);
    let writer = Writer::citing_nothing("Ana said pricing goes up.");
    let text = "o que a Ana disse sobre pricing?";
    let outcome = ask_with(&People::named([ana()]), &retrieval, writer, text, &BOTH).await;
    assert_eq!(
        text_of(&outcome),
        "Não encontrei nada que Ana Souza tenha dito sobre pricing nos canais que posso consultar \
         aqui."
    );
}

#[tokio::test]
async fn a_retrieval_failure_is_a_failure_not_silence() {
    let outcome = ask(&People::named([ana()]), &Retrieval::down(), ABOUT_PRICING).await;
    assert_eq!(text_of(&outcome), DEPENDENCY_FAILED_TEXT);
}

#[tokio::test]
async fn a_failed_name_lookup_is_a_failure_not_a_fall_through() {
    let outcome = ask(&People::down(), &nothing(), ABOUT_PRICING).await;
    assert_eq!(text_of(&outcome), DEPENDENCY_FAILED_TEXT);
    assert_eq!(outcome.decision.outcome(), "unavailable");
}

#[tokio::test]
async fn no_topic_asks_for_everything_they_said_in_the_span() {
    let retrieval = Retrieval::finding([said_by_ana("Ana: hi")]);
    ask(
        &People::named([ana()]),
        &retrieval,
        "o que a Ana disse hoje?",
    )
    .await;
    let query = &retrieval.queries()[0];
    assert_eq!(query.text, "");
    assert_eq!(query.since, Some(utc("2026-09-24T03:00:00Z")));
}

// --- the run behind the answer, for tracing --------------------------------------

#[tokio::test]
async fn a_resolved_answer_is_a_corpus_said_by_run_with_its_evidence() {
    let outcome = ask(&People::named([ana()]), &pricing(), ABOUT_PRICING).await;
    let run = outcome.run.unwrap();
    assert_eq!(run.record.feature, features::CORPUS_SAID_BY);
    assert_eq!(run.record.status, RunStatus::Answered);
    assert_eq!(run.record.decisions[0], outcome.decision);
    assert_eq!(run.record.evidence_window_ids, [42]);
    assert_eq!(run.record.spend.model_calls, 1);
    let held: Vec<_> = run.evidence.iter().map(|e| e.window_id).collect();
    assert_eq!(held, [42]);
}

#[tokio::test]
async fn every_said_by_answer_is_named_and_carries_its_decision() {
    let two = People::named([ana(), candidate(22, "Ana Lima")]);
    for (people, retrieval, status, decided) in [
        (People::down(), nothing(), RunStatus::Failed, "unavailable"),
        (
            People::named([ana()]),
            Retrieval::down(),
            RunStatus::Failed,
            "resolved",
        ),
        (
            People::named([ana()]),
            nothing(),
            RunStatus::Answered,
            "resolved",
        ),
        (two, nothing(), RunStatus::Answered, "ambiguous"),
    ] {
        let record = ask(&people, &retrieval, ABOUT_PRICING)
            .await
            .run
            .unwrap()
            .record;
        assert_eq!(record.feature, features::CORPUS_SAID_BY, "{decided}");
        assert_eq!(record.status, status, "{decided}");
        let decisions: Vec<_> = record.decisions.iter().map(Decision::outcome).collect();
        assert_eq!(decisions, [decided]);
    }
}

#[tokio::test]
async fn a_fall_through_has_no_run_so_the_ordinary_path_traces_it() {
    let outcome = ask(&People::named([]), &nothing(), ABOUT_PRICING).await;
    assert_eq!(outcome.run, None);
    assert_eq!(outcome.answer(), None);
}
