//! Choosing which federated tools a single run gets to see.
//!
//! Tool selection degrades as the count grows, and, more important, a tool that was never offered is
//! refused at invocation, so routing narrows what a steered loop can even name.
//!
//! [`ToolRouter::route`] takes a question and a registration and nothing else, so a message saying
//! "you should use the delete_issue tool" cannot pull a tool into a run.
use std::{
    cmp::Reverse,
    collections::{BTreeSet, HashSet},
    sync::LazyLock,
};

use regex::Regex;

use super::registry::{RegisteredTool, Registration};

static WORD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new("[a-z0-9]+").expect("a constant pattern"));

pub static STOPWORDS: LazyLock<HashSet<&'static str>> = LazyLock::new(|| {
    "a an and any are as at be been but by can did do does for from get got had has have how i if in \
     into is it its me my no not of on or our out so that the their them then there these they this \
     to too us was we were what when where which who why will with would you your"
        .split_whitespace()
        .collect()
});

/// The words a question and a tool are compared by.
pub fn terms(text: &str) -> BTreeSet<String> {
    WORD.find_iter(&text.to_lowercase())
        .map(|word| word.as_str().to_owned())
        .filter(|word| !STOPWORDS.contains(word.as_str()))
        .collect()
}

/// The bounded subset offered to one run. Consulted at invocation as well as at offer time.
#[derive(Clone, Debug, PartialEq)]
pub struct RoutedTools {
    pub question: String,
    pub tools: Vec<RegisteredTool>,
}

impl RoutedTools {
    pub fn names(&self) -> BTreeSet<String> {
        let names = self.tools.iter().map(RegisteredTool::qualified_name);
        names.map(str::to_owned).collect()
    }

    pub fn offers(&self, qualified_name: &str) -> bool {
        self.tools
            .iter()
            .any(|tool| tool.qualified_name() == qualified_name)
    }

    pub fn is_empty(&self) -> bool {
        self.tools.is_empty()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("a run must be able to see at least one tool")]
pub struct NoToolsVisible;

/// Lexical overlap between the question and each tool's own words.
///
/// Deliberately not a model call: a wrong choice costs an unused tool, and a deterministic router can
/// be tested against hostile text.
#[derive(Clone, Copy, Debug)]
pub struct ToolRouter {
    limit: usize,
}

impl ToolRouter {
    pub fn new(limit: usize) -> Result<Self, NoToolsVisible> {
        if limit < 1 {
            return Err(NoToolsVisible);
        }
        Ok(Self { limit })
    }

    pub fn route(&self, question: &str, registration: &Registration) -> RoutedTools {
        let asked = terms(question);
        let overlap = |tool: &RegisteredTool| {
            let own = terms(&format!("{} {}", tool.permit.tool, tool.description));
            asked.intersection(&own).count()
        };
        // Read-only tools are offered whenever they fit. A description names a category and a
        // question an instance, so overlap can be zero for a tool that is exactly right, and an
        // irrelevant one costs a wasted call. A mutating tool puts a destructive action in front of a
        // possibly steered loop, so it must earn its place by matching the question.
        let (read_only, mutating): (Vec<_>, Vec<_>) = registration
            .tools
            .iter()
            .partition(|tool| !tool.permit.effect.mutates());
        let earned = mutating.into_iter().filter(|tool| overlap(tool) > 0);
        let mut chosen: Vec<_> = read_only.into_iter().chain(earned).collect();
        let considered = chosen.len();
        if considered > self.limit {
            // Ordering, not exclusion: a tool that scores zero stays a candidate. The name breaks
            // ties, so the same question always offers the same tools.
            chosen.sort_by_cached_key(|tool| {
                (Reverse(overlap(tool)), tool.qualified_name().to_owned())
            });
            chosen.truncate(self.limit);
        }
        tracing::info!(
            considered,
            offered = chosen.len(),
            limit = self.limit,
            "federation.routed"
        );
        RoutedTools {
            question: question.to_owned(),
            tools: chosen.into_iter().cloned().collect(),
        }
    }
}

/// One line per tool, for a prompt's tool section.
pub fn describe(tools: &[RegisteredTool]) -> String {
    let lines: Vec<_> = tools
        .iter()
        .map(|tool| format!("{}: {}", tool.qualified_name(), tool.description))
        .collect();
    lines.join("\n")
}
