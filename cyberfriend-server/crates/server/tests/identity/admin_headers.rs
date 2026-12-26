//! The console's security headers, on whatever the app answers.
use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode},
    response::Response,
    routing::get,
};
use cyberfriend_server::admin::headers::{content_security_policy, with_security_headers};
use tower::ServiceExt;

async fn answer(path: &str) -> Response {
    let app = Router::new()
        .route(
            "/ok",
            get(|| async { ([("referrer-policy", "origin")], "ok") }),
        )
        .route("/refused", get(|| async { StatusCode::UNAUTHORIZED }));
    let app = with_security_headers(app, Some("https://auth.test")).unwrap();
    let request = Request::get(path).body(Body::empty()).unwrap();
    app.oneshot(request).await.unwrap()
}

#[tokio::test]
async fn answers_refusals_and_unknown_paths_carry_the_headers() {
    for (path, status) in [("/ok", 200), ("/refused", 401), ("/nowhere", 404)] {
        let response = answer(path).await;
        assert_eq!(response.status(), status);
        let header = |name: &str| response.headers()[name].to_str().unwrap().to_owned();
        assert_eq!(header("x-content-type-options"), "nosniff", "{path}");
        assert_eq!(header("referrer-policy"), "no-referrer", "{path}");
        assert_eq!(
            header("content-security-policy"),
            "default-src 'self'; frame-ancestors 'none'; base-uri 'none'; \
             form-action 'self' https://auth.test",
            "{path}"
        );
    }
}

#[test]
fn without_an_issuer_forms_post_only_here() {
    let policy = content_security_policy(None);
    assert!(policy.ends_with("form-action 'self'"), "{policy}");
}

/// An issuer that would split the header stops the start.
#[test]
fn an_issuer_that_is_no_header_value_is_refused() {
    let issuer = Some("https://auth.test\r\nx: y");
    assert!(with_security_headers(Router::new(), issuer).is_err());
}
