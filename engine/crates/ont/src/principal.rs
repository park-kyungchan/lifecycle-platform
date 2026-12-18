//! The principal `agent`: one grant view of the installed schemas, from
//! which both the admission `Policy` and `describe` are derived, so the
//! two cannot differ. Also the roles of a call (`specs/ont/action.md` R112
//! to R114): the roles file beside the store, read at most once per call,
//! and the grants that apply to a call's resolved role.
use crate::{Failure, Refusal, internal};
use ont_core::schema::{Schema, SchemaGrant, SchemaSet};
use ont_core::{Authority, Grant, Policy, Scope, Session};
use serde::Deserialize;
use serde_json::json;
use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::{Path, PathBuf};

pub const PRINCIPAL: &str = "agent";

/// The kernel file that holds the node name of the reader's UTS namespace
/// (what `uname -n` prints).
const NODE_NAME_FILE: &str = "/proc/sys/kernel/hostname";

/// Who the engine is for one call: the OS account and the node it runs on,
/// as the kernel reports them. Nothing the caller supplies reaches it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineIdentity {
    /// `uid:<n>`, n the real uid of this process.
    pub principal: String,
    /// The node name of this process, without a line end.
    pub host: String,
}

/// Maximum byte size of a `--door-assertion-fd` payload.
pub(crate) const DOOR_ASSERTION_MAX_BYTES: usize = 256;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DoorAssertion {
    principal: String,
}

/// Refusal returned when `--door-assertion-fd` fails caller, fd, stat, or
/// payload checks. Never includes raw payload bytes.
pub(crate) fn door_not_admitted(detail: &'static str) -> Refusal {
    Refusal::new("door_not_admitted")
        .with("field", json!("--door-assertion-fd"))
        .with("detail", json!(detail))
        .with(
            "hint",
            json!(
                "Pass a root-owned pipe or sealed memfd containing one JSON line {\"principal\":\"uid:<nonzero>\"} as root."
            ),
        )
}

fn is_anon_pipe_target(target: &[u8]) -> bool {
    target
        .strip_prefix(b"pipe:[")
        .and_then(|s| s.strip_suffix(b"]"))
        .is_some_and(|digits| !digits.is_empty() && digits.iter().all(u8::is_ascii_digit))
}

fn is_memfd_target(target: &[u8]) -> bool {
    target.starts_with(b"/memfd:")
}

/// Read and verify one door assertion from inherited fd `fd_str`
/// (`specs/ont/action.md` R101). Requires a root-owned anonymous pipe
/// (`S_ISFIFO`) or sealed memfd (`S_ISREG` with `F_SEAL_WRITE`) holding a
/// single JSON line `{"principal":"uid:<nonzero>"}` of at most 256 bytes.
pub(crate) fn read_door_assertion(fd_str: &str) -> Result<EngineIdentity, Failure> {
    use rustix::fs::{FileType, Mode, OFlags, SealFlags};
    use std::io::ErrorKind;
    use std::os::fd::AsRawFd;

    let fail = |detail: &'static str| Failure::Refused(door_not_admitted(detail));
    if fd_str.is_empty()
        || fd_str.len() > 10
        || fd_str.starts_with('0')
        || !fd_str.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(fail("invalid_fd"));
    }
    let Ok(fd_num) = fd_str.parse::<u32>() else {
        return Err(fail("invalid_fd"));
    };
    if fd_num < 3 {
        return Err(fail("invalid_fd"));
    }
    let proc_path = format!("/proc/self/fd/{fd_num}");
    let Ok(pre_target) = rustix::fs::readlink(&proc_path, Vec::new()) else {
        return Err(fail("invalid_fd"));
    };
    let pre_bytes = pre_target.as_bytes();
    let is_pipe = is_anon_pipe_target(pre_bytes);
    let is_memfd = is_memfd_target(pre_bytes);
    if !is_pipe && !is_memfd {
        return Err(fail("invalid_fd"));
    }
    let Ok(fd) = rustix::fs::open(
        &proc_path,
        OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC | OFlags::NOCTTY,
        Mode::empty(),
    ) else {
        return Err(fail("invalid_fd"));
    };
    let opened_proc = format!("/proc/self/fd/{}", fd.as_raw_fd());
    let Ok(post_target) = rustix::fs::readlink(&opened_proc, Vec::new()) else {
        return Err(fail("invalid_fd"));
    };
    if post_target.as_bytes() != pre_bytes {
        return Err(fail("invalid_fd"));
    }
    let Ok(stat) = rustix::fs::fstat(&fd) else {
        return Err(fail("invalid_stat"));
    };
    if stat.st_uid != 0 {
        return Err(fail("invalid_stat"));
    }
    if is_pipe {
        if FileType::from_raw_mode(stat.st_mode) != FileType::Fifo {
            return Err(fail("invalid_stat"));
        }
    } else {
        if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile
            || stat.st_size < 0
            || stat.st_size > DOOR_ASSERTION_MAX_BYTES as i64
        {
            return Err(fail("invalid_stat"));
        }
        let Ok(seals) = rustix::fs::fcntl_get_seals(&fd) else {
            return Err(fail("invalid_stat"));
        };
        if !seals.contains(SealFlags::WRITE) {
            return Err(fail("invalid_stat"));
        }
    }
    let mut file = std::fs::File::from(fd);
    let mut bytes = Vec::with_capacity(DOOR_ASSERTION_MAX_BYTES + 1);
    let mut buf = [0u8; DOOR_ASSERTION_MAX_BYTES + 1];
    loop {
        let remaining = (DOOR_ASSERTION_MAX_BYTES + 1).saturating_sub(bytes.len());
        if remaining == 0 {
            return Err(fail("oversized"));
        }
        match file.read(&mut buf[..remaining]) {
            Ok(0) => break,
            Ok(n) => {
                bytes.extend_from_slice(&buf[..n]);
                if bytes.len() > DOOR_ASSERTION_MAX_BYTES {
                    return Err(fail("oversized"));
                }
            }
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) if e.kind() == ErrorKind::WouldBlock => {
                if bytes.is_empty() {
                    return Err(fail("malformed_assertion"));
                }
                break;
            }
            Err(_) => return Err(fail("invalid_fd")),
        }
    }
    let Ok(text) = std::str::from_utf8(&bytes) else {
        return Err(fail("malformed_assertion"));
    };
    let line = text.strip_suffix('\n').unwrap_or(text);
    if line.is_empty()
        || line.contains('\n')
        || line.contains('\r')
        || !line.starts_with('{')
        || !line.ends_with('}')
    {
        return Err(fail("malformed_assertion"));
    }
    let Ok(assertion) = serde_json::from_str::<DoorAssertion>(line) else {
        return Err(fail("malformed_assertion"));
    };
    let Some(digits) = assertion.principal.strip_prefix("uid:") else {
        return Err(fail("malformed_assertion"));
    };
    if digits.is_empty() || digits.len() > 10 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(fail("malformed_assertion"));
    }
    let Ok(uid) = digits.parse::<u32>() else {
        return Err(fail("malformed_assertion"));
    };
    if digits != uid.to_string() {
        return Err(fail("malformed_assertion"));
    }
    if uid == 0 {
        return Err(fail("uid_zero_forbidden"));
    }
    let mut identity = engine_identity()?;
    identity.principal = assertion.principal;
    Ok(identity)
}

/// Read the engine's identity from the kernel, now. Fails (internal,
/// `actor_identity_unreadable`) when the node name cannot be read, is empty
/// or is not UTF-8. This is the one place that reads it; it takes no
/// argument, so no request, option, environment variable or `Context` member
/// can set either value.
pub fn engine_identity() -> Result<EngineIdentity, Failure> {
    let unreadable = || Failure::Internal(internal!("actor_identity_unreadable"));
    let uid = rustix::process::getuid().as_raw();
    let bytes = std::fs::read(NODE_NAME_FILE).map_err(|_| unreadable())?;
    let text = String::from_utf8(bytes).map_err(|_| unreadable())?;
    let host = text.strip_suffix('\n').unwrap_or(&text);
    if host.is_empty() {
        return Err(unreadable());
    }
    Ok(EngineIdentity {
        principal: format!("uid:{uid}"),
        host: host.to_string(),
    })
}

/// What one grant of the principal allows, with its scope built.
#[derive(Debug, Clone)]
pub struct GrantEntry {
    pub domain: String,
    pub scope: Scope,
    pub read: BTreeSet<String>,
    pub derive: BTreeSet<String>,
    pub actions: BTreeSet<String>,
    /// The grant's role: `None` for a grant of every call.
    pub role: Option<String>,
    /// The functions the grant lets a call run.
    pub functions: BTreeSet<String>,
}

/// The principal's grants over all installed schemas.
#[derive(Debug, Clone, Default)]
pub struct GrantView {
    pub entries: Vec<GrantEntry>,
}
impl GrantView {
    /// Every grant of the principal, with or without a role. Fails
    /// (internal) on a grant whose scope cannot be built: schema check
    /// refuses such a grant, so an installed schema never has one.
    pub fn from_set(set: &SchemaSet) -> Result<Self, Failure> {
        Self::build(set, |_| true)
    }
    /// The grants that apply to a call whose resolved role is `role`
    /// (`specs/ont/action.md` R114): in every installed domain, the grants
    /// without a role and, when `role` is given, the grants of that role.
    pub fn for_role(set: &SchemaSet, role: Option<&str>) -> Result<Self, Failure> {
        Self::build(set, |g| {
            g.role
                .as_deref()
                .is_none_or(|r| role.is_some_and(|c| c == r))
        })
    }
    /// The grants of a read on the second store core whose resolved role is
    /// `role` (`specs/ont/read-sql.md` R35): the grants of
    /// [`GrantView::for_role`], and, in each domain one of them reaches (a
    /// grant that applies lists a type to read, an action or a function),
    /// every other grant of the principal with `read` and `derive` empty. So
    /// the types read and the policy are the applying grants', the action
    /// types and the functions of a reached domain every grant's.
    pub fn for_read(set: &SchemaSet, role: Option<&str>) -> Result<Self, Failure> {
        let applies = |r: Option<&str>| r.is_none_or(|r| role.is_some_and(|c| c == r));
        let reached = Self::for_role(set, role)?.domains();
        let entries = Self::from_set(set)?
            .entries
            .into_iter()
            .filter_map(|mut e| {
                if applies(e.role.as_deref()) {
                    Some(e)
                } else if reached.contains(&e.domain) {
                    e.read.clear();
                    e.derive.clear();
                    Some(e)
                } else {
                    None
                }
            })
            .collect();
        Ok(Self { entries })
    }
    fn build(set: &SchemaSet, keep: impl Fn(&SchemaGrant) -> bool) -> Result<Self, Failure> {
        let mut entries = Vec::new();
        for domain in set.pins().keys() {
            let Some(schema) = set.schema(domain) else {
                continue;
            };
            for g in schema
                .grants
                .iter()
                .filter(|g| g.principal == PRINCIPAL && keep(g))
            {
                let Ok(scope) = Scope::domain(
                    schema.namespace.clone(),
                    schema.domain.clone(),
                    g.scope.clone(),
                ) else {
                    return Err(Failure::Internal(internal!("grant_scope_invalid")));
                };
                entries.push(GrantEntry {
                    domain: schema.domain.clone(),
                    scope,
                    read: g.read.iter().cloned().collect(),
                    derive: g.derive.iter().cloned().collect(),
                    actions: g.actions.iter().cloned().collect(),
                    role: g.role.clone(),
                    functions: g.functions.iter().cloned().collect(),
                });
            }
        }
        Ok(Self { entries })
    }
    /// Object types of `domain` the principal may read.
    pub fn read_types(&self, domain: &str) -> BTreeSet<String> {
        self.entries
            .iter()
            .filter(|e| e.domain == domain)
            .flat_map(|e| e.read.iter().cloned())
            .collect()
    }
    /// Action types of `domain` the principal may apply.
    pub fn action_types(&self, domain: &str) -> BTreeSet<String> {
        self.entries
            .iter()
            .filter(|e| e.domain == domain)
            .flat_map(|e| e.actions.iter().cloned())
            .collect()
    }
    /// Functions of `domain` the grants let a call run.
    pub fn functions(&self, domain: &str) -> BTreeSet<String> {
        self.entries
            .iter()
            .filter(|e| e.domain == domain)
            .flat_map(|e| e.functions.iter().cloned())
            .collect()
    }
    /// Object types readable in any domain.
    pub fn all_read_types(&self) -> BTreeSet<String> {
        self.entries
            .iter()
            .flat_map(|e| e.read.iter().cloned())
            .collect()
    }
    /// Domains with at least one readable object type, applicable action or
    /// function a grant lists.
    pub fn domains(&self) -> BTreeSet<String> {
        self.entries
            .iter()
            .filter(|e| !e.read.is_empty() || !e.actions.is_empty() || !e.functions.is_empty())
            .map(|e| e.domain.clone())
            .collect()
    }
    /// The admission policy. Each read/derive type gets its own grant so
    /// neither flag leaks to the other.
    pub(crate) fn policy(&self) -> Policy {
        let mut grants: Vec<Grant> = Vec::new();
        for e in &self.entries {
            let types: BTreeSet<&String> = e.read.iter().chain(e.derive.iter()).collect();
            for t in types {
                grants.push(Grant {
                    scope: e.scope.clone(),
                    object_types: BTreeSet::from([t.clone()]),
                    read: e.read.contains(t),
                    derive: e.derive.contains(t),
                    actions: e.actions.iter().cloned().collect(),
                });
            }
        }
        Policy {
            principals: BTreeMap::from([(PRINCIPAL.to_string(), grants)]),
        }
    }
}

/// The policy generation of a fresh `Authority`, read from the `Authority`
/// (never a literal). Operations that bind no principal (`backup`, `index`,
/// `schema install`) take their `authorization_revision` from here.
pub fn fresh_revision() -> Result<u64, Failure> {
    Authority::new(Policy::default())
        .generation()
        .map_err(|_| Failure::Internal(internal!("authority_failure")))
}

/// The bound principal of one request.
pub struct Principal {
    authority: Authority,
    session: Session,
    view: GrantView,
}
impl Principal {
    /// Build the `Authority` from every installed grant of `agent`, with or
    /// without a role, and bind `agent` through `bind_trusted` (the caller
    /// checked uid 0 first). The reads and `action list` take no role and
    /// use this binding.
    pub fn bind(set: &SchemaSet) -> Result<Self, Failure> {
        Self::with_view(GrantView::from_set(set)?)
    }
    /// The binding of a call of `action validate`, `action apply` or `fn`
    /// whose resolved role is `role` (`specs/ont/action.md` R114): only the
    /// grants that apply to that role.
    pub fn bind_role(set: &SchemaSet, role: Option<&str>) -> Result<Self, Failure> {
        Self::with_view(GrantView::for_role(set, role)?)
    }
    /// The binding of a read on the second store core whose resolved role is
    /// `role` (`specs/ont/read-sql.md` R35): [`GrantView::for_read`].
    pub fn bind_read(set: &SchemaSet, role: Option<&str>) -> Result<Self, Failure> {
        Self::with_view(GrantView::for_read(set, role)?)
    }
    fn with_view(view: GrantView) -> Result<Self, Failure> {
        let authority = Authority::new(view.policy());
        let session = authority
            .bind_trusted(PRINCIPAL)
            .map_err(|_| Failure::Internal(internal!("authority_failure")))?;
        Ok(Self {
            authority,
            session,
            view,
        })
    }
    pub fn view(&self) -> &GrantView {
        &self.view
    }
    pub fn authority(&self) -> &Authority {
        &self.authority
    }
    pub fn session(&self) -> &Session {
        &self.session
    }
    /// `authorization_revision` of an answer: the policy generation of the
    /// `Authority` built for this request, read through
    /// `Authority::generation` (a poisoned lock is `authority_failure`).
    pub fn revision(&self) -> Result<u64, Failure> {
        self.authority
            .generation()
            .map_err(|_| Failure::Internal(internal!("authority_failure")))
    }
}

/// The roles file, beside the store (`specs/ont/action.md` R113).
pub const ROLES_FILE: &str = "roles.json";
/// The largest roles file that is usable.
pub const ROLES_FILE_MAX_BYTES: usize = 65_536;

/// The roles file of the store at `store`.
pub fn roles_path(store: &Path) -> PathBuf {
    match store.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.join(ROLES_FILE),
        _ => PathBuf::from(ROLES_FILE),
    }
}

/// Whether the domain of `schema` is role-checked
/// (`specs/ont/schema-language.md` R30): a grant of the schema names a role
/// or lists a function.
pub fn role_checked(schema: &Schema) -> bool {
    schema
        .grants
        .iter()
        .any(|g| g.role.is_some() || !g.functions.is_empty())
}

/// What the roles file says of a principal and a claimed role.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RoleAdmission {
    Admitted,
    /// No file there.
    RolesFileAbsent,
    /// Any other fault of the file or of its form.
    RolesFileUnusable,
    /// The file does not list the role for the principal.
    RoleNotListed,
}
impl RoleAdmission {
    /// The `detail` of `role_not_admitted`; `None` when admitted.
    pub(crate) fn detail(self) -> Option<&'static str> {
        match self {
            Self::Admitted => None,
            Self::RolesFileAbsent => Some("roles_file_absent"),
            Self::RolesFileUnusable => Some("roles_file_unusable"),
            Self::RoleNotListed => Some("role_not_listed"),
        }
    }
}

/// The form of the roles file: `{"principals":{"uid:<n>":[role, ...]}}`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RolesFile {
    principals: UniqueMap,
}
/// An object whose names occur once each.
struct UniqueMap(BTreeMap<String, Vec<String>>);
impl<'de> Deserialize<'de> for UniqueMap {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Visit;
        impl<'de> serde::de::Visitor<'de> for Visit {
            type Value = UniqueMap;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("an object of arrays of role names")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut m: A,
            ) -> Result<UniqueMap, A::Error> {
                let mut out = BTreeMap::new();
                while let Some((k, v)) = m.next_entry::<String, Vec<String>>()? {
                    if out.insert(k, v).is_some() {
                        return Err(serde::de::Error::custom("duplicate principal"));
                    }
                }
                Ok(UniqueMap(out))
            }
        }
        d.deserialize_map(Visit)
    }
}

/// A principal as the engine writes it (`specs/ont/action.md` R101, R113):
/// `uid:<1-10 ASCII digits>` or `ts:<1-120 printable non-whitespace ASCII bytes
/// with no '/', '\\' or '..'>`.
pub(crate) fn principal_form(s: &str) -> bool {
    if let Some(n) = s.strip_prefix("uid:") {
        return !n.is_empty() && n.len() <= 10 && n.bytes().all(|b| b.is_ascii_digit());
    }
    if let Some(ts) = s.strip_prefix("ts:") {
        return !ts.is_empty()
            && ts.len() <= 120
            && !ts.contains("..")
            && ts
                .bytes()
                .all(|b| (0x21..=0x7E).contains(&b) && b != b'/' && b != b'\\');
    }
    false
}

/// Read the roles file of `store` for `principal` and `role`, now
/// (`specs/ont/action.md` R113). The file is opened without following a
/// symbolic link and without blocking; that it is a regular file, its owner
/// (uid 0 or the engine's real uid) and its mode (no write bit for group or
/// others) are read from the opened descriptor, and at most
/// `ROLES_FILE_MAX_BYTES` + 1 bytes are read. Nothing is created or written.
pub(crate) fn roles_file_admits(store: &Path, principal: &str, role: &str) -> RoleAdmission {
    let principals = match read_roles_file(&roles_path(store)) {
        Ok(principals) => principals,
        Err(fault) => return fault,
    };
    match principals.get(principal) {
        Some(roles) if roles.iter().any(|r| r == role) => RoleAdmission::Admitted,
        _ => RoleAdmission::RoleNotListed,
    }
}

/// Whether the roles file at exactly `roles_file` names `principal`
/// (`specs/ont/serve.md` R17): read by the rules of `specs/ont/action.md`
/// R113 with the reading of [`roles_file_admits`]; `Admitted` when the
/// principal is a member of `principals`, whatever its roles, else
/// `RoleNotListed`.
pub(crate) fn roles_file_names(roles_file: &Path, principal: &str) -> RoleAdmission {
    match read_roles_file(roles_file) {
        Ok(principals) if principals.contains_key(principal) => RoleAdmission::Admitted,
        Ok(_) => RoleAdmission::RoleNotListed,
        Err(fault) => fault,
    }
}

/// The principals of the roles file at `path` (`specs/ont/action.md`
/// R113), or the fault that makes it absent or unusable.
fn read_roles_file(path: &Path) -> Result<BTreeMap<String, Vec<String>>, RoleAdmission> {
    use rustix::fs::{FileType, Mode, OFlags};
    let unusable = RoleAdmission::RolesFileUnusable;
    let fd = match rustix::fs::open(
        path,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::NOCTTY | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(fd) => fd,
        Err(rustix::io::Errno::NOENT) => return Err(RoleAdmission::RolesFileAbsent),
        Err(_) => return Err(unusable),
    };
    let Ok(stat) = rustix::fs::fstat(&fd) else {
        return Err(unusable);
    };
    let real_uid = rustix::process::getuid().as_raw();
    if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile
        || (stat.st_uid != 0 && stat.st_uid != real_uid)
        || stat.st_mode & 0o022 != 0
    {
        return Err(unusable);
    }
    let mut bytes = Vec::new();
    if std::fs::File::from(fd)
        .take(ROLES_FILE_MAX_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .is_err()
        || bytes.len() > ROLES_FILE_MAX_BYTES
    {
        return Err(unusable);
    }
    let Ok(file) = serde_json::from_slice::<RolesFile>(&bytes) else {
        return Err(unusable);
    };
    let principals = file.principals.0;
    if principals.iter().any(|(p, roles)| {
        !principal_form(p) || roles.iter().any(|r| !crate::action::valid_actor_field(r))
    }) {
        return Err(unusable);
    }
    Ok(principals)
}

/// The refusal of a claimed role the roles file does not admit; the claimed
/// value is not in it.
pub(crate) fn role_not_admitted(detail: &'static str) -> Refusal {
    let hint = match detail {
        "roles_file_absent" => {
            "Create roles.json in the store directory mapping principals to allowed roles."
        }
        "roles_file_unusable" => {
            "Fix roles.json in the store directory (regular file, owned by root/caller, no group/other write bits, valid JSON)."
        }
        "not_server_role" => "Omit per-call role or match the MCP server's ONT_ROLE / X-Ont-Role.",
        _ => "Use a role admitted for your principal in roles.json via ONT_ROLE=<role>.",
    };
    Refusal::new("role_not_admitted")
        .with("field", json!("/role"))
        .with("detail", json!(detail))
        .with("hint", json!(hint))
}

/// The sorted distinct role names whose grant of [`PRINCIPAL`] in `schema`
/// satisfies `pred`.
pub(crate) fn holding_roles(schema: &Schema, pred: impl Fn(&SchemaGrant) -> bool) -> Vec<&str> {
    schema
        .grants
        .iter()
        .filter(|g| g.principal == PRINCIPAL && pred(g))
        .filter_map(|g| g.role.as_deref())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

/// The refusal of an action, function, or view read outside the grants that
/// apply in a role-checked domain, naming the roles that hold the item and
/// the `ONT_ROLE` form in `hint`.
pub(crate) fn not_granted(roles: &[&str]) -> Refusal {
    let hint = match roles {
        [] => "No role in this domain's schema holds this grant; check grants with ont describe or ont action list.".to_string(),
        [only] => format!("Granted to role: {only}. Retry with ONT_ROLE={only}."),
        many => format!(
            "Granted to roles: {}. Retry with ONT_ROLE=<role> (e.g. ONT_ROLE={}).",
            many.join(", "),
            many[0]
        ),
    };
    Refusal::new("not_granted").with("hint", json!(hint))
}

/// The role of one call (`specs/ont/action.md` R112): the claimed role,
/// checked against the roles file for the engine's principal when the
/// domain found is role-checked. The file is read at most once per call
/// (the first resolution in a role-checked domain); nothing is kept between
/// calls.
pub(crate) struct RoleResolver<'a> {
    store: &'a Path,
    principal: &'a str,
    claimed: Option<&'a str>,
    /// The MCP server's role when the call gave its own `role` on the
    /// second store core (`specs/ont/mcp.md` R22); `None` otherwise.
    server_role: Option<Option<&'a str>>,
    read: OnceCell<RoleAdmission>,
}
impl<'a> RoleResolver<'a> {
    /// `principal` is the one `engine_identity` read for this call;
    /// `claimed` the call's claimed role, already within its bound.
    pub(crate) fn new(store: &'a Path, principal: &'a str, claimed: Option<&'a str>) -> Self {
        Self {
            store,
            principal,
            claimed,
            server_role: None,
            read: OnceCell::new(),
        }
    }
    /// The server's role a per-call role must equal (`specs/ont/mcp.md`
    /// R22): `Context::server_role`, none outside MCP on the second core.
    pub(crate) fn with_server_role(mut self, server_role: Option<Option<&'a str>>) -> Self {
        self.server_role = server_role;
        self
    }
    /// The resolved role of a call found in the domain of `schema`: `None`
    /// when the domain is not role-checked or no role is claimed, the
    /// claimed role when the file admits it, else `role_not_admitted`.
    pub(crate) fn resolve(&self, schema: &Schema) -> Result<Option<&'a str>, Refusal> {
        if !role_checked(schema) {
            return Ok(None);
        }
        if let Some(server) = self.server_role
            && server != self.claimed
        {
            return Err(role_not_admitted("not_server_role"));
        }
        let Some(role) = self.claimed else {
            return Ok(None);
        };
        let admission = *self
            .read
            .get_or_init(|| roles_file_admits(self.store, self.principal, role));
        match admission.detail() {
            None => Ok(Some(role)),
            Some(detail) => Err(role_not_admitted(detail)),
        }
    }
}
