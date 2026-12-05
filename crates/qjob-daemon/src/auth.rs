//! Bearer-token authentication, the user at the other end of the connection, and the admin
//! rule.

use std::fmt::Write as _;
use std::net::SocketAddr;
use std::sync::Arc;

use anyhow::{Context, anyhow};
use axum::extract::{ConnectInfo, FromRequestParts};
use axum::http::HeaderMap;
use axum::http::header::AUTHORIZATION;
use axum::http::request::Parts;
use axum_server::accept::LocalAddr;
use nix::unistd::{Group, Uid, User};
use qjob_core::units::py_repr;
use sha2::{Digest, Sha256};

use crate::error::ApiError;
use crate::jobenv::find_user;
use crate::peer::{self, Owner};
use crate::state::AppState;

/// OS group whose members are admins.
pub const ADMIN_GROUP: &str = "qjob_admin";

const INVALID_TOKEN: &str = "Invalid or missing token.";
const ADMIN_REQUIRED: &str = "Admin privileges required.";

/// SHA-256 of the token in lowercase hex, the form stored in the database.
#[must_use]
pub fn hash_token(token: &str) -> String {
    hex(&Sha256::digest(token.as_bytes()))
}

/// A new token: 32 random bytes in lowercase hex.
///
/// # Panics
///
/// Panics if the operating system cannot provide random bytes.
#[must_use]
pub fn generate_token() -> String {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).expect("OS randomness is unavailable");
    hex(&bytes)
}

fn hex(bytes: &[u8]) -> String {
    bytes
        .iter()
        .fold(String::with_capacity(2 * bytes.len()), |mut hex, byte| {
            write!(hex, "{byte:02x}").expect("writing to a String cannot fail");
            hex
        })
}

/// Who counts as an admin.
#[derive(Clone, Debug)]
pub struct AdminPolicy {
    users: Vec<String>,
    group: String,
}

impl AdminPolicy {
    /// Admins are the comma-separated `admin_users` (default `root`) and the [`ADMIN_GROUP`].
    #[must_use]
    pub fn new(admin_users: Option<&str>) -> Self {
        let users = admin_users
            .unwrap_or("root")
            .split(',')
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
            .collect();
        Self {
            users,
            group: ADMIN_GROUP.to_owned(),
        }
    }

    /// Whether `username` is listed or belongs to the admin group.
    ///
    /// Group membership is looked up on each call and may block on NSS.
    #[must_use]
    pub fn is_admin(&self, username: &str) -> bool {
        self.users.iter().any(|name| name == username) || self.in_group(username)
    }

    fn in_group(&self, username: &str) -> bool {
        match Group::from_name(&self.group) {
            Ok(group) => group.is_some_and(|group| group_admits(&group, username)),
            Err(err) => {
                tracing::warn!(group = %self.group, %err, "cannot look up the admin group");
                false
            }
        }
    }
}

/// Whether `group` lists `username` as a member or is the user's primary group.
fn group_admits(group: &Group, username: &str) -> bool {
    if group.mem.iter().any(|member| member == username) {
        return true;
    }
    match User::from_name(username) {
        Ok(user) => user.is_some_and(|user| user.gid == group.gid),
        Err(err) => {
            tracing::warn!(user = username, %err, "cannot look up a user");
            false
        }
    }
}

/// The token of a single `Authorization: Bearer <token>`; the scheme is case-insensitive.
///
/// Several `Authorization` headers are ambiguous and yield `None`.
fn bearer_token(headers: &HeaderMap) -> Option<&str> {
    let mut values = headers.get_all(AUTHORIZATION).iter();
    let (Some(value), None) = (values.next(), values.next()) else {
        return None;
    };
    let (scheme, token) = value.to_str().ok()?.split_once(' ')?;
    let valid =
        scheme.eq_ignore_ascii_case("bearer") && !token.is_empty() && !token.starts_with(' ');
    valid.then_some(token)
}

fn invalid_token() -> ApiError {
    ApiError::Unauthorized(INVALID_TOKEN.to_owned())
}

/// The user who owns the request's bearer token; rejects with 401 otherwise.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CurrentUser {
    /// OS username the token was issued to.
    pub name: String,
    /// Whether the user is an admin.
    pub admin: bool,
}

impl FromRequestParts<AppState> for CurrentUser {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, ApiError> {
        let token = bearer_token(&parts.headers).ok_or_else(invalid_token)?;
        let name = qjob_db::user_for_token_hash(&state.pool, &hash_token(token))
            .await?
            .ok_or_else(invalid_token)?;
        let client = parts
            .extensions
            .get::<ConnectInfo<SocketAddr>>()
            .map(|info| info.0);
        let server = parts.extensions.get::<LocalAddr>().map(|local| local.0);
        let policy = Arc::clone(&state.admin);
        let peer_check = state.peer_check;
        let user = name.clone();
        let admin = tokio::task::spawn_blocking(move || {
            if peer_check {
                check_peer(&user, client, server)?;
            }
            Ok::<_, ApiError>(policy.is_admin(&user))
        })
        .await
        .map_err(anyhow::Error::from)??;
        Ok(Self { name, admin })
    }
}

const UNKNOWN_PEER: &str = "Cannot tell which user of this host sent the request.";

/// Refuses a token that a process of another local user presents. Blocking.
///
/// `client` and `server` are the two ends of the connection. A client on this host must run
/// as the token's user; one that the kernel does not name with certainty is refused, and a
/// client on another host has nothing but its token.
fn check_peer(
    user: &str,
    client: Option<SocketAddr>,
    server: Option<SocketAddr>,
) -> Result<(), ApiError> {
    let (Some(client), Some(server)) = (client, server) else {
        return Err(anyhow!("the addresses of the connection are not known").into());
    };
    let owner = peer::owner(client, server).context("asking the kernel for the client's socket")?;
    let account = find_user(user)
        .context("looking up an OS account")?
        .map(|account| account.uid.as_raw());
    let verdict = judge(owner, client.ip().to_canonical().is_loopback(), account);
    match verdict {
        Verdict::Accept => Ok(()),
        Verdict::Unknown(reason) => {
            tracing::warn!(token_user = user, %client, reason, "refused a token");
            Err(ApiError::Forbidden(UNKNOWN_PEER.to_owned()))
        }
        Verdict::Foreign(uid) => {
            let presenter = match User::from_uid(Uid::from_raw(uid)) {
                Ok(Some(account)) => py_repr(&account.name),
                _ => format!("uid {uid}"),
            };
            tracing::warn!(
                token_user = user,
                uid,
                "refused a token presented by a process of another user"
            );
            Err(ApiError::Forbidden(format!(
                "This token belongs to {}, but the request comes from a process of {presenter} \
                 on this host.",
                py_repr(user)
            )))
        }
    }
}

/// What to make of a token, given the owner of the client's socket.
#[derive(Debug, PartialEq, Eq)]
enum Verdict {
    Accept,
    /// A process of this uid, which is not the token's user, presents the token.
    Foreign(u32),
    /// The client is on this host, but the kernel does not say who it is.
    Unknown(&'static str),
}

/// `account` is the uid of the token's user, if the user has an account.
fn judge(owner: Owner, loopback: bool, account: Option<u32>) -> Verdict {
    match owner {
        Owner::Local(uid) if account == Some(uid) => Verdict::Accept,
        Owner::Local(uid) => Verdict::Foreign(uid),
        Owner::Unclear(reason) => Verdict::Unknown(reason),
        // Only this host reaches a loopback address, so its socket has to be in the table.
        Owner::Absent if loopback => Verdict::Unknown("no socket of this host matches"),
        Owner::Absent => Verdict::Accept,
    }
}

/// A [`CurrentUser`] who is an admin; rejects others with 403.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdminUser(pub CurrentUser);

impl FromRequestParts<AppState> for AdminUser {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, ApiError> {
        let user = CurrentUser::from_request_parts(parts, state).await?;
        if user.admin {
            Ok(Self(user))
        } else {
            Err(ApiError::Forbidden(ADMIN_REQUIRED.to_owned()))
        }
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::CString;

    use axum::http::HeaderValue;
    use nix::unistd::{Gid, getuid};

    use super::*;

    #[test]
    fn a_token_counts_from_its_user_or_from_another_host() {
        const ALICE: Option<u32> = Some(1000);
        assert_eq!(judge(Owner::Local(1000), true, ALICE), Verdict::Accept);
        assert_eq!(judge(Owner::Local(1000), false, ALICE), Verdict::Accept);
        assert_eq!(judge(Owner::Absent, false, ALICE), Verdict::Accept);
        assert_eq!(judge(Owner::Absent, false, None), Verdict::Accept);

        assert_eq!(
            judge(Owner::Local(1001), true, ALICE),
            Verdict::Foreign(1001)
        );
        assert_eq!(
            judge(Owner::Local(1001), false, ALICE),
            Verdict::Foreign(1001)
        );
        // Root is no exception: the kernel shows sockets without a process as root's.
        assert_eq!(judge(Owner::Local(0), true, ALICE), Verdict::Foreign(0));
        assert_eq!(judge(Owner::Local(0), true, Some(0)), Verdict::Accept);
        // A token of a user without an account has no process that could present it.
        assert_eq!(
            judge(Owner::Local(1000), true, None),
            Verdict::Foreign(1000)
        );

        assert!(matches!(
            judge(Owner::Absent, true, ALICE),
            Verdict::Unknown(_)
        ));
        for loopback in [true, false] {
            assert!(matches!(
                judge(Owner::Unclear("closing"), loopback, ALICE),
                Verdict::Unknown(_)
            ));
        }
    }

    fn current_user() -> User {
        User::from_uid(getuid())
            .unwrap()
            .expect("the test user has a passwd entry")
    }

    #[test]
    fn hash_is_lowercase_sha256_hex() {
        assert_eq!(
            hash_token("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn generated_tokens_are_64_hex_digits_and_differ() {
        let token = generate_token();
        assert_eq!(token.len(), 64);
        assert!(
            token
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        );
        assert_ne!(token, generate_token());
    }

    #[test]
    fn bearer_token_parsing() {
        let parse = |value: &str| {
            let mut headers = HeaderMap::new();
            headers.insert(AUTHORIZATION, HeaderValue::from_str(value).unwrap());
            bearer_token(&headers).map(str::to_owned)
        };
        assert_eq!(parse("Bearer abc").as_deref(), Some("abc"));
        assert_eq!(parse("bEaReR abc").as_deref(), Some("abc"));
        for value in [
            "Bearer",
            "Bearer ",
            "Bearer  abc",
            "Basic abc",
            "abc",
            "Bearer\tabc",
        ] {
            assert_eq!(parse(value), None, "{value:?}");
        }
        assert_eq!(bearer_token(&HeaderMap::new()), None);

        let mut twice = HeaderMap::new();
        twice.append(AUTHORIZATION, HeaderValue::from_static("Bearer abc"));
        twice.append(AUTHORIZATION, HeaderValue::from_static("Bearer abc"));
        assert_eq!(bearer_token(&twice), None);
    }

    #[test]
    fn group_admits_listed_members_and_primary_group() {
        let me = current_user();
        let group = |gid: Gid, mem: &[&str]| Group {
            name: ADMIN_GROUP.to_owned(),
            passwd: CString::default(),
            gid,
            mem: mem.iter().map(|&m| m.to_owned()).collect(),
        };
        let other_gid = Gid::from_raw(me.gid.as_raw().wrapping_add(1));
        assert!(group_admits(&group(other_gid, &["carol"]), "carol"));
        assert!(!group_admits(&group(other_gid, &["carol"]), &me.name));
        assert!(group_admits(&group(me.gid, &[]), &me.name));
        assert!(!group_admits(&group(me.gid, &[]), "qjob-test-no-such-user"));
    }

    #[test]
    fn is_admin_through_the_os_group() {
        let me = current_user();
        let primary = Group::from_gid(me.gid)
            .unwrap()
            .expect("primary group exists");
        let policy = AdminPolicy {
            users: Vec::new(),
            group: primary.name,
        };
        assert!(policy.is_admin(&me.name));
        assert!(!policy.is_admin("qjob-test-no-such-user"));

        let missing = AdminPolicy {
            users: Vec::new(),
            group: "qjob-test-no-such-group".to_owned(),
        };
        assert!(!missing.is_admin(&me.name));
    }
}
