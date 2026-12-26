//! A browser on the console: it speaks to the application in process and keeps its cookies.
use std::{collections::BTreeMap, sync::Mutex};

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{HeaderMap, Method, Request, StatusCode, header},
};
use serde_json::Value;
use tower::ServiceExt;

pub const CSRF: (&str, &str) = ("X-CyberFriend-Console", "1");

pub struct Answer {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub text: String,
}

impl Answer {
    pub fn json(&self) -> Value {
        serde_json::from_str(&self.text).unwrap_or_else(|_| panic!("not JSON: {}", self.text))
    }

    /// The status and the JSON body, as most refusals are asserted.
    pub fn both(&self) -> (u16, Value) {
        (self.status.as_u16(), self.json())
    }

    pub fn error(&self) -> String {
        self.json()["error"].as_str().unwrap().to_owned()
    }

    pub fn header(&self, name: &str) -> &str {
        self.headers.get(name).map_or("", |v| v.to_str().unwrap())
    }

    pub fn location(&self) -> &str {
        self.header("location")
    }

    /// The `Set-Cookie` headers for one cookie.
    pub fn set_cookies(&self, name: &str) -> Vec<&str> {
        let all = self.headers.get_all(header::SET_COOKIE).iter();
        all.map(|value| value.to_str().unwrap())
            .filter(|cookie| cookie.starts_with(&format!("{name}=")))
            .collect()
    }
}

/// One request being made.
pub struct Call<'a> {
    browser: &'a Browser,
    request: Request<Body>,
}

impl Call<'_> {
    /// Adds a header beside any other of its name.
    pub fn header(mut self, (name, value): (&'static str, &str)) -> Self {
        let headers = self.request.headers_mut();
        headers.append(name, value.parse().unwrap());
        self
    }

    pub fn bearer(self, token: &str) -> Self {
        self.header(("Authorization", &format!("Bearer {token}")))
    }

    pub fn json(mut self, body: &Value) -> Self {
        *self.request.body_mut() = Body::from(body.to_string());
        self.header(("Content-Type", "application/json"))
    }

    pub fn form(mut self, fields: &[(&str, &str)]) -> Self {
        *self.request.body_mut() = Body::from(encoded(fields));
        self.header(("Content-Type", "application/x-www-form-urlencoded"))
    }

    pub async fn send(mut self) -> Answer {
        if let Some(cookies) = self.browser.cookie_header() {
            let headers = self.request.headers_mut();
            headers.insert(header::COOKIE, cookies.parse().unwrap());
        }
        let response = self.browser.app.clone().oneshot(self.request);
        let (parts, body) = response.await.unwrap().into_parts();
        self.browser.keep_cookies(&parts.headers);
        let body = to_bytes(body, usize::MAX).await.unwrap();
        Answer {
            status: parts.status,
            headers: parts.headers,
            text: String::from_utf8(body.to_vec()).unwrap(),
        }
    }
}

pub struct Browser {
    pub app: Router,
    cookies: Mutex<BTreeMap<String, String>>,
}

impl Browser {
    pub fn new(app: Router) -> Self {
        Self {
            app,
            cookies: Mutex::default(),
        }
    }

    pub fn call(&self, method: Method, path: &str) -> Call<'_> {
        let request = Request::builder().method(method).uri(path);
        Call {
            browser: self,
            request: request.body(Body::empty()).unwrap(),
        }
    }

    pub fn get(&self, path: &str) -> Call<'_> {
        self.call(Method::GET, path)
    }

    pub fn post(&self, path: &str) -> Call<'_> {
        self.call(Method::POST, path)
    }

    pub fn put(&self, path: &str) -> Call<'_> {
        self.call(Method::PUT, path)
    }

    pub fn patch(&self, path: &str) -> Call<'_> {
        self.call(Method::PATCH, path)
    }

    pub fn delete(&self, path: &str) -> Call<'_> {
        self.call(Method::DELETE, path)
    }

    pub fn cookie(&self, name: &str) -> Option<String> {
        self.cookies.lock().unwrap().get(name).cloned()
    }

    pub fn set_cookie(&self, name: &str, value: &str) {
        let mut cookies = self.cookies.lock().unwrap();
        cookies.insert(name.into(), value.into());
    }

    fn cookie_header(&self) -> Option<String> {
        let cookies = self.cookies.lock().unwrap();
        let pairs: Vec<_> = cookies.iter().map(|(n, v)| format!("{n}={v}")).collect();
        (!pairs.is_empty()).then(|| pairs.join("; "))
    }

    fn keep_cookies(&self, headers: &HeaderMap) {
        let mut cookies = self.cookies.lock().unwrap();
        for header in headers.get_all(header::SET_COOKIE) {
            let header = header.to_str().unwrap();
            let (name, value) = header.split(';').next().unwrap().split_once('=').unwrap();
            if header.contains("Max-Age=0") {
                cookies.remove(name);
            } else {
                cookies.insert(name.into(), value.into());
            }
        }
    }
}

/// A path with a query.
pub fn with_query(path: &str, fields: &[(&str, &str)]) -> String {
    format!("{path}?{}", encoded(fields))
}

fn encoded(fields: &[(&str, &str)]) -> String {
    let mut form = url::form_urlencoded::Serializer::new(String::new());
    form.extend_pairs(fields).finish()
}
