//! Security headers on every console response, refusals included.
//!
//! Cookie sessions bring framing and content-sniffing into scope, which bearer tokens typed into
//! memory did not. The CSP allows only this origin, forbids framing by anyone, and lets forms post
//! only here and to the issuer.
use axum::{
    Router,
    http::{HeaderName, HeaderValue, header, header::InvalidHeaderValue},
    middleware::map_response,
    response::Response,
};

pub fn content_security_policy(issuer: Option<&str>) -> String {
    let issuer = issuer.filter(|i| !i.is_empty());
    let form_action = issuer.map_or("'self'".to_owned(), |issuer| format!("'self' {issuer}"));
    format!(
        "default-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action {form_action}"
    )
}

/// `app` with the headers on everything it answers. Goes on last, outside every other layer: a
/// layer added later could answer without them.
pub fn with_security_headers(
    app: Router,
    issuer: Option<&str>,
) -> Result<Router, InvalidHeaderValue> {
    let headers: [(HeaderName, HeaderValue); 3] = [
        (
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_str(&content_security_policy(issuer))?,
        ),
        (
            header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        ),
        (
            header::REFERRER_POLICY,
            HeaderValue::from_static("no-referrer"),
        ),
    ];
    Ok(app.layer(map_response(move |mut response: Response| {
        for (name, value) in headers.clone() {
            response.headers_mut().insert(name, value);
        }
        std::future::ready(response)
    })))
}
