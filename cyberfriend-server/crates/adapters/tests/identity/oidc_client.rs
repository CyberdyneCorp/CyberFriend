//! How a client authenticates to an issuer.
use cyberfriend_adapters::oidc_client::{client_auth, token_auth_methods, with_query};
use serde_json::{Map, Value, json};

fn object(value: Value) -> Map<String, Value> {
    value.as_object().unwrap().clone()
}

fn methods(offered: &[&str]) -> Vec<String> {
    offered.iter().map(ToString::to_string).collect()
}

#[test]
fn only_the_strings_of_a_method_list_count() {
    let cases = [
        (json!({}), vec![]),
        (
            json!({"token_endpoint_auth_methods_supported": "client_secret_post"}),
            vec![],
        ),
        (
            json!({"token_endpoint_auth_methods_supported": ["client_secret_post", 1, null]}),
            vec!["client_secret_post"],
        ),
    ];
    for (doc, expected) in cases {
        assert_eq!(token_auth_methods(&object(doc.clone())), expected, "{doc}");
    }
}

/// Basic unless post is all there is. `none` never drops the secret.
#[test]
fn basic_is_preferred() {
    let cases: [(&[&str], bool); 6] = [
        (&[], true),
        (&["none"], true),
        (&["private_key_jwt"], true),
        (&["client_secret_basic", "client_secret_post", "none"], true),
        (&["client_secret_post", "none"], false),
        (&["client_secret_post"], false),
    ];
    for (offered, basic) in cases {
        let form = vec![("grant_type", "g".to_owned())];
        let (form, header) = client_auth(form, "id", "se cret", &methods(offered));
        assert_eq!(header.is_some(), basic, "{offered:?}");
        let sent = form.contains(&("client_secret", "se cret".into()));
        assert_eq!(sent, !basic, "{offered:?}");
        assert_eq!(form[0], ("grant_type", "g".into()));
    }
}

#[test]
fn the_basic_header_is_not_shown_in_a_debug_print() {
    let (_, header) = client_auth(vec![], "id", "secret", &[]);
    assert_eq!(format!("{:?}", header.unwrap()), "Sensitive");
}

/// The same characters as `urllib.parse.urlencode`.
#[test]
fn a_query_is_encoded_as_python_encoded_it() {
    let value = "a b+c/d:e~f*g_h-i.j%k&\u{e9}";
    let encoded = "q=a+b%2Bc%2Fd%3Ae~f%2Ag_h-i.j%25k%26%C3%A9";
    assert_eq!(
        with_query("https://a/x", &[("q", value)]),
        format!("https://a/x?{encoded}")
    );
    assert_eq!(
        with_query("https://a/x?y=1", &[("q", value)]),
        format!("https://a/x?y=1&{encoded}")
    );
}
