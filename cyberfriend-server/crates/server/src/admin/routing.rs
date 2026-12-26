//! The console's routes: which one a request is for, and what it requires of the caller.
//!
//! A request is matched once, over the decoded path, and the guards and the dispatch use that one
//! answer. A guard that matched for itself could disagree with the router about, say, an encoded
//! slash, and wave through a request the router then hands to a protected handler.
use std::{collections::HashMap, pin::Pin, sync::Arc};

use axum::{http::Method, response::Response};

use super::{
    access::{Access, Rule},
    http::Request,
};

/// `(method, path template)`, e.g. `("DELETE", "/api/tokens/{id}")`.
pub type RouteKey = (&'static str, &'static str);

type Answer = Pin<Box<dyn Future<Output = anyhow::Result<Response>> + Send>>;
type Handler = Arc<dyn Fn(Request) -> Answer + Send + Sync>;

/// One route. In `path`, `{name}` is one segment and `{name:path}` the rest, slashes included.
#[derive(Clone)]
pub struct Route {
    /// Empty: every method, which is how the static bundle is mounted.
    methods: &'static [&'static str],
    path: &'static str,
    handler: Handler,
}

/// HEAD is served as GET, and looked up as GET.
fn verb(method: &Method) -> &str {
    if method == Method::HEAD {
        "GET"
    } else {
        method.as_str()
    }
}

impl Route {
    pub fn new<S, F, Fut>(
        state: &Arc<S>,
        methods: &'static [&'static str],
        path: &'static str,
        handler: F,
    ) -> Self
    where
        S: Send + Sync + 'static,
        F: Fn(Arc<S>, Request) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = anyhow::Result<Response>> + Send + 'static,
    {
        let state = Arc::clone(state);
        Self {
            methods,
            path,
            handler: Arc::new(move |request| Box::pin(handler(Arc::clone(&state), request))),
        }
    }

    /// The rows of the access table this route occupies. A mount serves reads only, so any other
    /// method there has no row and is refused.
    pub fn keys(&self) -> Vec<RouteKey> {
        if self.methods.is_empty() {
            return vec![("GET", self.path)];
        }
        self.methods.iter().map(|m| (*m, self.path)).collect()
    }

    fn allows(&self, method: &Method) -> bool {
        self.methods.is_empty() || self.methods.contains(&verb(method))
    }

    /// The path's parts, if this route's template fits it.
    fn params(&self, path: &str) -> Option<Vec<(&'static str, String)>> {
        let mut params = Vec::new();
        let mut rest = path;
        let mut template = self.path.split_inclusive('/');
        for part in template.by_ref() {
            let (part, slash) = match part.strip_suffix('/') {
                Some(part) => (part, "/"),
                None => (part, ""),
            };
            let named = part.strip_prefix('{').and_then(|p| p.strip_suffix('}'));
            if let Some(name) = named.and_then(|name| name.strip_suffix(":path")) {
                params.push((name, rest.to_owned()));
                return Some(params);
            }
            let end = rest.find('/').unwrap_or(rest.len());
            let (segment, after) = rest.split_at(end);
            match named {
                Some(name) if !segment.is_empty() => params.push((name, segment.to_owned())),
                Some(_) => return None,
                None if segment == part => {}
                None => return None,
            }
            rest = after.strip_prefix(slash)?;
        }
        rest.is_empty().then_some(params)
    }
}

/// The route a request is for.
pub struct Found {
    route: Route,
    params: Vec<(&'static str, String)>,
    allowed: bool,
}

impl Found {
    /// Runs the handler, or `None` when the route does not take this method.
    pub fn answer(self, mut request: Request) -> Option<Answer> {
        request.params = self.params;
        self.allowed.then(|| (self.route.handler)(request))
    }
}

/// The routes in the order they are matched, and the access table that describes them.
pub struct Routes {
    routes: Vec<Route>,
    access: HashMap<RouteKey, Access>,
}

impl Routes {
    pub fn new(routes: Vec<Route>, access: HashMap<RouteKey, Access>) -> Self {
        Self { routes, access }
    }

    pub fn keys(&self) -> Vec<RouteKey> {
        self.routes.iter().flat_map(Route::keys).collect()
    }

    /// The first route that takes the path and the method. Failing that, the first that takes the
    /// path alone.
    pub fn find(&self, method: &Method, path: &str) -> Option<Found> {
        let mut other_method = None;
        for route in &self.routes {
            let Some(params) = route.params(path) else {
                continue;
            };
            let found = Found {
                route: route.clone(),
                params,
                allowed: route.allows(method),
            };
            if found.allowed {
                return Some(found);
            }
            other_method.get_or_insert(found);
        }
        other_method
    }

    /// The row of the access table the request landed on.
    pub fn rule(&self, method: &Method, found: Option<&Found>) -> Rule {
        let Some(found) = found else {
            return Rule {
                matched: false,
                access: None,
            };
        };
        let access = self.access.get(&(verb(method), found.route.path));
        Rule {
            matched: true,
            access: access.copied(),
        }
    }
}
