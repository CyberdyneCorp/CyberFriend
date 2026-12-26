//! `.env` files mean what they meant to python-dotenv.
use std::collections::HashMap;

use cyberfriend_server::config::dotenv;
use tracing::Level;

use crate::support::{Logged, variables};

/// Read by python-dotenv 1.2.4, which gave exactly the values below.
const FILE: &str = concat!(
    "\u{feff}A=1\nexport B = two words # note\nC='single \\'q\\' ${A}'\n",
    "D=\"dq\\n\\t\\\"x\\\" ${A}${NOPE:-fallback}${NOPE}\"\nE=\nF\nG= # comment\nH=#novalue\nI=a#b\n",
    "J=\"unterminated\nK=after\n 'L M'=quoted key\nN=${LATER}\nLATER=x\nO=\"multi\nline\"\n",
    "P='a' junk\nQ='a' # ok\nR=caf\u{e9} \\ts\n=nokey\n# comment\nS=1\r\nT=2\nA=again\n",
    "U=$A ${A} ${}\nV=\"\\\\n \\q \\a\"\n",
);

#[test]
fn the_grammar_is_the_python_one() {
    let (logged, _guard) = Logged::start(Level::INFO);
    let expected = variables(&[
        ("A", "again"),
        ("B", "two words"),
        ("C", "single 'q' 1"),
        ("D", "dq\n\t\"x\" 1fallback"),
        ("E", ""),
        ("G", ""),
        ("H", "#novalue"),
        ("I", "a#b"),
        ("Q", "a"),
        ("R", "caf\u{e9} \\ts"),
        ("S", "1"),
        ("T", "2"),
        ("U", "$A again "),
        ("V", "\\n \\q \u{7}"),
    ]);
    assert_eq!(dotenv::parse(FILE, &HashMap::new()), expected);
    let ignored: Vec<_> = logged.lines().iter().map(|l| l["line"].clone()).collect();
    assert_eq!(ignored, [10, 17, 20]);
}

#[test]
fn a_name_the_file_does_not_set_comes_from_the_environment() {
    let environment = variables(&[("HOME_URL", "https://x"), ("A", "outside")]);
    let read = dotenv::parse("A=inside\nB=${A} ${HOME_URL}", &environment);
    assert_eq!(read["B"], "inside https://x");
}
