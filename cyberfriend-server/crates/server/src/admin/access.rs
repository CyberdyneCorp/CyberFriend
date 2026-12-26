//! Which role each console route needs, decided in one place and failing closed.
//!
//! The calls that purge a person's messages or enable a state-changing tool sit on the same API as
//! the read-only screens. If each handler checked its own role, the one that forgot would be the one
//! that mattered. So every `(method, path)` has an explicit row in one table
//! (`server::ROUTE_ACCESS`), and a route the table does not name is refused before its handler runs,
//! whatever its method: a new POST without a row cannot quietly become an operator route.
use super::auth::{Principal, Role, Via};

/// What a route requires of the caller.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Access {
    /// No credential: probes, the static bundle, and the start of a sign-in.
    Public,
    /// The user area's own session (`/me/*`). No console principal meets it.
    User,
    /// Read-only console access: counts and configuration.
    Operator,
    /// Anything that changes something.
    Admin,
    /// Personal content: an admin signed in as a person rather than with a token.
    AdminOidc,
}

/// Every level a route that writes may have.
pub const WRITE_ACCESS: [Access; 2] = [Access::Admin, Access::AdminOidc];

impl Access {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Public => "public",
            Self::User => "user",
            Self::Operator => "operator",
            Self::Admin => "admin",
            Self::AdminOidc => "admin_oidc",
        }
    }
}

/// Whether a console principal may use a route of this level. `None`, a route without a row, permits
/// nobody, and neither does `User`: that is not a console level.
pub fn permits(principal: &Principal, access: Option<Access>) -> bool {
    match access {
        Some(Access::Public) => true,
        Some(Access::Operator) => principal.has(Role::Operator),
        Some(Access::Admin) => principal.has(Role::Admin),
        Some(Access::AdminOidc) => principal.has(Role::Admin) && principal.via == Via::Oidc,
        Some(Access::User) | None => false,
    }
}

/// The row a request landed on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rule {
    /// Whether any route claims the path. If none does, the answer is a 404.
    pub matched: bool,
    /// `None` when a route claims the path and the table has no row for it.
    pub access: Option<Access>,
}
