//! Finds every SQL statement in the source of the crate.
//!
//! A statement is audited because it exists, not because it was listed. Every string literal that
//! reads like SQL has to be a documented constant, and every query has to name such a constant, so
//! a statement in any other form is reported instead of being overlooked.
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::LazyLock,
};

use proc_macro2::{Delimiter, TokenStream, TokenTree};
use regex::Regex;
use syn::{Attribute, Expr, ExprLit, Item, ItemConst, Lit, Meta, visit::Visit};

/// The parameter that holds what the viewer may read.
pub const VIEWER: &str = ":channel_ids";

/// The module that creates the schema: its statements read the catalogue, before any content
/// exists, and it is the only one allowed to run SQL that is not a documented constant.
const SCHEMA_MODULE: &str = "schema";

#[derive(Clone, Debug)]
pub struct Statement {
    /// With `$1`, `$2`... replaced by the names of the parameters, as in `:channel_ids`.
    pub text: String,
    /// Why it may run without a viewer.
    pub no_viewer: Option<String>,
    /// Why it may see deleted content.
    pub keeps_tombstones: Option<String>,
}

impl Statement {
    pub fn is_scoped(&self) -> bool {
        self.text.contains(VIEWER)
    }
}

/// The statements by `module::NAME`, and what is wrong with the way SQL is written.
#[derive(Default)]
pub struct Audit {
    pub statements: BTreeMap<String, Statement>,
    pub problems: Vec<String>,
}

/// The statements of the crate.
pub static CRATE: LazyLock<Audit> = LazyLock::new(|| {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut audit = Audit::default();
    for path in rust_files(&root) {
        let module = path.strip_prefix(&root).unwrap().with_extension("");
        let module = module.to_string_lossy().replace('/', "::");
        audit.read(&module, &fs::read_to_string(&path).unwrap());
    }
    audit
});

/// The text of one statement of the crate.
pub fn text(name: &str) -> &'static str {
    let statement = CRATE.statements.get(name);
    &statement
        .unwrap_or_else(|| panic!("there is no statement {name}"))
        .text
}

fn rust_files(directory: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in fs::read_dir(directory).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            found.extend(rust_files(&path));
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            found.push(path);
        }
    }
    found.sort();
    found
}

/// Whether a literal is SQL that can run: its first word, after comments, is a command.
fn is_sql(text: &str) -> bool {
    static COMMAND: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?ix)\A (?: \s | \( | --[^\n]*\n | /\*(?s:.*?)\*/ )*
            (?: select | insert | update | delete | with | set | merge | truncate | copy | call
              | values | table | lock | create | alter | drop | do | execute | declare | refresh )
            (?: \s | \( | \* | ' | \$ )",
        )
        .unwrap()
    });
    COMMAND.is_match(text)
}

impl Audit {
    /// Adds the statements of one module.
    pub fn read(&mut self, module: &str, source: &str) {
        let file = syn::parse_file(source).unwrap();
        let mut reader = Reader {
            module,
            fragments: fragments(&file.items),
            audit: self,
        };
        reader.visit_file(&file);
    }
}

/// `macro_rules! name { () => { "..." } }`: SQL shared by several statements.
fn fragments(items: &[Item]) -> BTreeMap<String, String> {
    let mut found = BTreeMap::new();
    for item in items {
        let Item::Macro(item) = item else { continue };
        let Some(name) = &item.ident else { continue };
        if let Some(text) = only_literal(item.mac.tokens.clone()) {
            found.insert(name.to_string(), text);
        }
    }
    found
}

/// The body of a macro whose only rule yields one string literal.
fn only_literal(rule: TokenStream) -> Option<String> {
    let body = rule.into_iter().filter_map(|token| match token {
        TokenTree::Group(group) if group.delimiter() == Delimiter::Brace => Some(group.stream()),
        _ => None,
    });
    match syn::parse2(body.last()?).ok()? {
        Lit::Str(text) => Some(text.value()),
        _ => None,
    }
}

struct Reader<'a> {
    module: &'a str,
    fragments: BTreeMap<String, String>,
    audit: &'a mut Audit,
}

impl Reader<'_> {
    fn problem(&mut self, what: &str) {
        self.audit.problems.push(format!("{}: {what}", self.module));
    }

    /// The value of a constant made of string literals, `concat!` and shared fragments.
    fn value(&self, expression: &Expr) -> Option<String> {
        match expression {
            Expr::Lit(ExprLit {
                lit: Lit::Str(text),
                ..
            }) => Some(text.value()),
            Expr::Macro(call) if call.mac.path.is_ident("concat") => {
                let parts = call.mac.parse_body_with(
                    syn::punctuated::Punctuated::<Expr, syn::Token![,]>::parse_terminated,
                );
                parts.ok()?.iter().map(|part| self.value(part)).collect()
            }
            Expr::Macro(call) => {
                let name = call.mac.path.get_ident()?.to_string();
                self.fragments.get(&name).cloned()
            }
            _ => None,
        }
    }

    fn statement(&mut self, item: &ItemConst, text: &str) {
        let name = format!("{}::{}", self.module, item.ident);
        let notes = notes(&item.attrs);
        let binds = notes.get("Binds").map_or("", String::as_str);
        let names: Vec<_> = binds.split(", ").filter(|name| !name.is_empty()).collect();
        match named(text, &names) {
            Ok(text) => {
                let statement = Statement {
                    text,
                    no_viewer: notes.get("No viewer").cloned(),
                    keeps_tombstones: notes.get("Keeps tombstones").cloned(),
                };
                self.audit.statements.insert(name, statement);
            }
            Err(error) => self.problem(&format!("{}: {error}", item.ident)),
        }
    }

    fn literal(&mut self, text: &str) {
        if self.module != SCHEMA_MODULE && is_sql(text) {
            let start: String = text.trim().chars().take(60).collect();
            self.problem(&format!("SQL outside a constant: {start}"));
        }
    }

    fn tokens(&mut self, tokens: TokenStream) {
        for token in tokens {
            match token {
                TokenTree::Group(group) => self.tokens(group.stream()),
                TokenTree::Literal(literal) => {
                    if let Ok(Lit::Str(text)) = syn::parse_str(&literal.to_string()) {
                        self.literal(&text.value());
                    }
                }
                TokenTree::Ident(name) => self.visit_ident(&name),
                TokenTree::Punct(_) => {}
            }
        }
    }

    /// A query has to name a constant, which is then either audited or reported above.
    fn query(&mut self, function: &str, argument: Option<&Expr>) {
        let named = match argument {
            Some(Expr::Path(path)) => path.path.segments.last().is_some_and(|segment| {
                let name = segment.ident.to_string();
                name.chars().any(char::is_uppercase) && name == name.to_uppercase()
            }),
            _ => false,
        };
        if !named && self.module != SCHEMA_MODULE {
            self.problem(&format!("{function} is not given a constant"));
        }
    }
}

impl<'ast> Visit<'ast> for Reader<'_> {
    fn visit_item(&mut self, item: &'ast Item) {
        match item {
            // Unit tests run against test databases only.
            Item::Mod(module) if is_test(&module.attrs) => {}
            // A fragment cannot run alone; it is audited in the statements that use it.
            Item::Macro(item)
                if item
                    .ident
                    .as_ref()
                    .is_some_and(|name| self.fragments.contains_key(&name.to_string())) => {}
            _ => syn::visit::visit_item(self, item),
        }
    }

    fn visit_item_const(&mut self, item: &'ast ItemConst) {
        match self.value(&item.expr) {
            Some(text) if is_sql(&text) => self.statement(item, &text),
            _ => syn::visit::visit_item_const(self, item),
        }
    }

    /// Reached for everything but statements. Attributes hold no SQL that runs.
    fn visit_attribute(&mut self, attribute: &'ast Attribute) {
        let line = doc_line(attribute).unwrap_or_default();
        if ["No viewer:", "Keeps tombstones:"]
            .iter()
            .any(|label| line.trim().starts_with(label))
        {
            self.problem(&format!("not on a statement: {}", line.trim()));
        }
    }

    fn visit_lit_str(&mut self, literal: &'ast syn::LitStr) {
        self.literal(&literal.value());
    }

    fn visit_macro(&mut self, call: &'ast syn::Macro) {
        self.tokens(call.tokens.clone());
    }

    fn visit_expr_call(&mut self, call: &'ast syn::ExprCall) {
        if let Expr::Path(function) = &*call.func
            && let Some(name) = function.path.segments.last()
        {
            let name = name.ident.to_string();
            match name.as_str() {
                "query" | "query_as" | "query_scalar" | "query_with" | "query_as_with"
                | "query_scalar_with" | "raw_sql" => self.query(&name, call.args.first()),
                _ => {}
            }
        }
        syn::visit::visit_expr_call(self, call);
    }

    /// The two ways around the `&'static str` that sqlx asks for.
    fn visit_ident(&mut self, name: &'ast proc_macro2::Ident) {
        if name == "AssertSqlSafe" || name == "QueryBuilder" {
            self.problem(&format!("{name} runs SQL built at run time"));
        }
    }
}

fn is_test(attributes: &[Attribute]) -> bool {
    attributes.iter().any(|attribute| {
        attribute.path().is_ident("cfg")
            && matches!(&attribute.meta, Meta::List(list) if list.tokens.to_string() == "test")
    })
}

/// The `Binds:`, `No viewer:` and `Keeps tombstones:` paragraphs of a constant's documentation,
/// without their final full stop.
fn notes(attributes: &[Attribute]) -> BTreeMap<&'static str, String> {
    let mut notes: BTreeMap<&'static str, String> = BTreeMap::new();
    let mut current = None;
    for line in attributes.iter().filter_map(doc_line) {
        let line = line.trim();
        let started = ["Binds", "No viewer", "Keeps tombstones"]
            .into_iter()
            .find_map(|label| Some((label, line.strip_prefix(label)?.strip_prefix(':')?)));
        if let Some((label, text)) = started {
            current = Some(label);
            notes.insert(label, text.trim().to_owned());
        } else if line.is_empty() {
            current = None;
        } else if let Some(note) = current.and_then(|label| notes.get_mut(label)) {
            note.push(' ');
            note.push_str(line);
        }
    }
    for note in notes.values_mut() {
        *note = note.trim_end_matches('.').trim().to_owned();
    }
    notes
}

fn doc_line(attribute: &Attribute) -> Option<String> {
    let Meta::NameValue(doc) = &attribute.meta else {
        return None;
    };
    match &doc.value {
        Expr::Lit(ExprLit {
            lit: Lit::Str(text),
            ..
        }) if doc.path.is_ident("doc") => Some(text.value()),
        _ => None,
    }
}

/// The statement with its numbered parameters replaced by `names`, all of which must be used.
fn named(text: &str, names: &[&str]) -> Result<String, String> {
    static PARAMETER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\$(\d+)").unwrap());
    let number = |capture: &regex::Captures<'_>| capture[1].parse::<usize>().unwrap();
    let mut used: Vec<_> = PARAMETER.captures_iter(text).map(|c| number(&c)).collect();
    used.sort_unstable();
    used.dedup();
    if used != (1..=names.len()).collect::<Vec<_>>() {
        return Err(format!(
            "`Binds:` names {} parameters, but the statement uses {used:?}",
            names.len()
        ));
    }
    let named = PARAMETER.replace_all(text, |c: &regex::Captures<'_>| {
        format!(":{}", names[number(c) - 1])
    });
    Ok(named.into_owned())
}
