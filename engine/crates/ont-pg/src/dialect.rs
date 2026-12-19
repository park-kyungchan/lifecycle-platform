//! The rewrite of a function of kind sql from SQLite's dialect to
//! PostgreSQL's (`specs/ont/store-pg.md` R15 to R20): one SELECT over the
//! domain's views, read as tokens, its functions, joins and `:name`
//! bindings rewritten, its literals and identifiers kept.
use crate::ddl::{pg_ident, quoted};
use ont_core::schema::{MAX_SQL_BYTES, PropertyType, ScalarType, Schema, valid_name};
use ont_sql::{SQL_FUNCTIONS, SelectRefusal};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

/// The PostgreSQL text and the parameter names bound to `$1..$n`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranslatedSql {
    pub sql: String,
    pub params: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Tok {
    Space,
    Str(String),
    Ident(String),
    Word(String),
    Num(String),
    Param(String),
    Punct(String),
}

/// The deepest parenthesis nesting `translate_select` accepts before recursing.
const MAX_PAREN_DEPTH: usize = 64;

/// Words that may precede `(` without naming a function.
const KEYWORDS: &[&str] = &[
    "all",
    "and",
    "any",
    "as",
    "asc",
    "between",
    "by",
    "case",
    "cast",
    "desc",
    "distinct",
    "else",
    "end",
    "escape",
    "except",
    "exists",
    "filter",
    "from",
    "group",
    "having",
    "in",
    "intersect",
    "is",
    "join",
    "limit",
    "not",
    "null",
    "offset",
    "on",
    "or",
    "order",
    "over",
    "select",
    "some",
    "then",
    "union",
    "using",
    "values",
    "when",
    "where",
    "window",
];
/// Words after a table that are not its alias.
const AFTER_TABLE: &[&str] = &[
    "cross",
    "except",
    "for",
    "full",
    "group",
    "having",
    "inner",
    "intersect",
    "into",
    "join",
    "left",
    "limit",
    "natural",
    "on",
    "order",
    "outer",
    "right",
    "table",
    "union",
    "using",
    "where",
    "window",
    "with",
    "offset",
];
/// Clause or statement keywords forbidden inside a read-only SELECT (R15).
const FORBIDDEN_KEYWORDS: &[&str] = &["for", "into", "table", "with"];
/// Unquoted niladic SQL functions forbidden without parentheses (R15).
const NILADIC_FUNCTIONS: &[&str] = &[
    "current_catalog",
    "current_date",
    "current_role",
    "current_schema",
    "current_time",
    "current_timestamp",
    "current_user",
    "localtime",
    "localtimestamp",
    "session_user",
    "system_user",
    "user",
];
/// Words after a column that end it as a whole condition (R19): `THEN`,
/// `AND`, `OR`, `END`, and the words that end its clause.
const END_CONDITION: &[&str] = &[
    "then",
    "and",
    "or",
    "end",
    "where",
    "group",
    "having",
    "order",
    "limit",
    "offset",
    "union",
    "except",
    "intersect",
    "window",
    "join",
    "inner",
    "left",
    "right",
    "full",
    "cross",
    "natural",
];
/// Words that end a FROM clause at their depth.
const END_FROM: &[&str] = &[
    "where",
    "group",
    "having",
    "order",
    "limit",
    "offset",
    "union",
    "except",
    "intersect",
    "window",
];

fn prepare(message: impl Into<String>) -> SelectRefusal {
    SelectRefusal::Prepare(message.into())
}
fn denied(action: &'static str, name: &str) -> SelectRefusal {
    SelectRefusal::Denied {
        action,
        name: Some(name.to_string()),
    }
}
fn push_glob_class_char(out: &mut String, ch: char) {
    match ch {
        '\\' | ']' | '-' | '[' | '^' => {
            out.push('\\');
            out.push(ch);
        }
        _ => out.push(ch),
    }
}

/// Rewrite a SQLite `GLOB` literal pattern into a PostgreSQL ARE regex (R19).
/// SQLite `GLOB` is case-sensitive, matches the whole string (including
/// newlines), treats `\` as a literal character, and parses `[...]` with
/// `^` negation, literal initial `]`, non-chaining ranges (`[a-b-c]`), and
/// empty reversed ranges (`[z-a]`).
fn glob_to_pg_regex(pat: &str) -> Result<String, SelectRefusal> {
    let mut out = String::from("(?s)^(?:");
    let mut chars = pat.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '*' => out.push_str(".*"),
            '?' => out.push('.'),
            '[' => {
                out.push('[');
                if chars.peek() == Some(&'^') {
                    chars.next();
                    out.push('^');
                }
                let mut prior: Option<char> = None;
                if chars.peek() == Some(&']') {
                    chars.next();
                    out.push_str("\\]");
                }
                let mut closed = false;
                while let Some(ch) = chars.next() {
                    if ch == ']' {
                        out.push(']');
                        closed = true;
                        break;
                    }
                    if ch == '-'
                        && let Some(start) = prior
                        && let Some(&end) = chars.peek()
                        && end != ']'
                    {
                        chars.next();
                        prior = None;
                        if start < end {
                            out.push('-');
                            push_glob_class_char(&mut out, end);
                        }
                        continue;
                    }
                    push_glob_class_char(&mut out, ch);
                    prior = Some(ch);
                }
                if !closed {
                    return Err(prepare("glob has an unterminated character class"));
                }
            }
            '.' | '+' | '^' | '$' | '{' | '}' | '(' | ')' | '|' | '\\' | ']' => {
                out.push('\\');
                out.push(c);
            }
            _ => out.push(c),
        }
    }
    out.push_str(")$");
    Ok(out)
}

/// Whether `after` ends a `GLOB` literal pattern without continuing it into a
/// tighter or compound expression (such as `'a' || 'b'`).
fn glob_pattern_end(t: &[Tok], after: Option<usize>) -> bool {
    match after.and_then(|k| t.get(k)) {
        None => true,
        Some(Tok::Punct(p)) => matches!(p.as_str(), "," | ")" | ";"),
        Some(Tok::Word(w)) => {
            let lw = w.to_ascii_lowercase();
            END_CONDITION.contains(&lw.as_str())
                || matches!(
                    lw.as_str(),
                    "as" | "asc" | "desc" | "else" | "from" | "is" | "on" | "using" | "when"
                )
        }
        _ => false,
    }
}

fn rewrite_glob(
    t: &[Tok],
    pat_idx: Option<usize>,
    negated: bool,
) -> Result<(String, usize), SelectRefusal> {
    let bad = || prepare("glob requires a literal pattern in PostgreSQL");
    let idx = pat_idx.ok_or_else(bad)?;
    let Some(Tok::Str(pat)) = t.get(idx) else {
        return Err(bad());
    };
    if !glob_pattern_end(t, sig(t, idx + 1)) {
        return Err(bad());
    }
    let op = if negated { "!~" } else { "~" };
    Ok((
        format!("{op} {}", literal(&glob_to_pg_regex(pat)?)),
        idx + 1,
    ))
}

/// If `t` is exactly `CAST(expr AS BLOB)`, return the token offset and slice for `expr`.
fn cast_blob_expr(t: &[Tok]) -> Option<(usize, &[Tok])> {
    let first = sig(t, 0)?;
    let last = prev_sig(t, t.len())?;
    if word(t, Some(first)).as_deref() != Some("cast") {
        return None;
    }
    let open = sig(t, first + 1)?;
    if !is_punct(t, Some(open), "(") {
        return None;
    }
    let end = close(t, open).ok()?;
    if end != last {
        return None;
    }
    let inner = &t[open + 1..end];
    let mut depth = 0usize;
    let mut as_at = None;
    for (i, tok) in inner.iter().enumerate() {
        match tok {
            Tok::Punct(p) if p == "(" => depth += 1,
            Tok::Punct(p) if p == ")" => depth = depth.saturating_sub(1),
            Tok::Word(w) if depth == 0 && w.eq_ignore_ascii_case("as") => as_at = Some(i),
            _ => {}
        }
    }
    let at = as_at?;
    let mut ty = inner[at + 1..].iter().filter(|x| **x != Tok::Space);
    match (ty.next(), ty.next()) {
        (Some(Tok::Word(w)), None) if w.eq_ignore_ascii_case("blob") => {
            Some((open + 1, &inner[..at]))
        }
        _ => None,
    }
}

fn is_zero_int_literal(num: &str) -> bool {
    let digits = num
        .strip_prefix("0x")
        .or_else(|| num.strip_prefix("0X"))
        .unwrap_or(num);
    !digits.is_empty() && digits.bytes().all(|b| b == b'0')
}

fn is_single_zero_num(t: &[Tok]) -> bool {
    let mut s = t.iter().filter(|x| **x != Tok::Space);
    matches!((s.next(), s.next()), (Some(Tok::Num(n)), None) if is_zero_int_literal(n))
}

/// Whether `t` is the single-argument call `char(0)` (optional spaces / hex zero).
fn is_char_zero(t: &[Tok]) -> bool {
    let mut s = t.iter().filter(|x| **x != Tok::Space);
    matches!(
        (s.next(), s.next(), s.next(), s.next(), s.next()),
        (
            Some(Tok::Word(name)),
            Some(Tok::Punct(open)),
            Some(Tok::Num(num)),
            Some(Tok::Punct(close)),
            None
        ) if name.eq_ignore_ascii_case("char")
            && open == "("
            && close == ")"
            && is_zero_int_literal(num)
    )
}

fn literal(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

fn tokenize(sql: &str) -> Result<Vec<Tok>, SelectRefusal> {
    let b = sql.as_bytes();
    let at = |i: usize| b.get(i).copied();
    let text = |x: usize, y: usize| sql.get(x..y).unwrap_or_default().to_string();
    let mut out = Vec::new();
    let mut i = 0;
    while let Some(c) = at(i) {
        let start = i;
        if c.is_ascii_whitespace() || (c == b'-' && at(i + 1) == Some(b'-')) {
            let comment = !c.is_ascii_whitespace();
            while at(i).is_some_and(|x| {
                if comment {
                    x != b'\n'
                } else {
                    x.is_ascii_whitespace()
                }
            }) {
                i += 1;
            }
        } else if c == b'/' && at(i + 1) == Some(b'*') {
            let end = sql.get(i + 2..).and_then(|r| r.find("*/"));
            i += 4 + end.ok_or_else(|| prepare("unterminated comment"))?;
        } else if matches!(c, b'\'' | b'"' | b'`' | b'[') {
            let close = if c == b'[' { b']' } else { c };
            let mut inner = String::new();
            i += 1;
            loop {
                match at(i) {
                    None => return Err(prepare("unterminated quote")),
                    Some(x) if x == close && close != b']' && at(i + 1) == Some(close) => {
                        inner.push(char::from(x));
                        i += 2;
                    }
                    Some(x) if x == close => break,
                    Some(_) => {
                        let ch = sql.get(i..).and_then(|r| r.chars().next()).unwrap_or('?');
                        inner.push(ch);
                        i += ch.len_utf8();
                    }
                }
            }
            i += 1;
            out.push(if c == b'\'' {
                Tok::Str(inner)
            } else {
                Tok::Ident(inner)
            });
            continue;
        } else if c.is_ascii_alphabetic() || c == b'_' || c >= 0x80 {
            while at(i)
                .is_some_and(|x| x.is_ascii_alphanumeric() || x == b'_' || x == b'$' || x >= 0x80)
            {
                i += 1;
            }
            out.push(Tok::Word(text(start, i)));
            continue;
        } else if c.is_ascii_digit() || (c == b'.' && at(i + 1).is_some_and(|x| x.is_ascii_digit()))
        {
            while at(i).is_some_and(|x| x.is_ascii_alphanumeric() || x == b'.')
                || (matches!(at(i), Some(b'+' | b'-')) && matches!(at(i - 1), Some(b'e' | b'E')))
            {
                i += 1;
            }
            out.push(Tok::Num(text(start, i)));
            continue;
        } else if matches!(c, b':' | b'@' | b'$' | b'?') {
            i += 1;
            while at(i).is_some_and(|x| x.is_ascii_alphanumeric() || x == b'_') {
                i += 1;
            }
            let name = text(start + 1, i);
            if c != b':' || name.is_empty() {
                return Err(prepare(format!(
                    "parameter {} is not supported",
                    text(start, i)
                )));
            }
            out.push(Tok::Param(name));
            continue;
        } else {
            let two = sql.get(i..i + 2).unwrap_or_default();
            if two == "->" {
                return Err(prepare("the JSON operators -> and ->> are not supported"));
            }
            let n = if ["||", "==", "!=", "<>", "<=", ">=", "<<", ">>"].contains(&two) {
                2
            } else {
                1
            };
            i += n;
            out.push(Tok::Punct(text(start, i)));
            continue;
        }
        if out.last() != Some(&Tok::Space) {
            out.push(Tok::Space);
        }
    }
    Ok(out)
}

/// The index of the first token at or after `i` that is not a space.
fn sig(t: &[Tok], mut i: usize) -> Option<usize> {
    while let Some(x) = t.get(i) {
        if *x != Tok::Space {
            return Some(i);
        }
        i += 1;
    }
    None
}
/// The index of the last token before `i` that is not a space.
fn prev_sig(t: &[Tok], i: usize) -> Option<usize> {
    t.get(..i)?.iter().rposition(|x| *x != Tok::Space)
}
fn word(t: &[Tok], i: Option<usize>) -> Option<String> {
    match i.and_then(|i| t.get(i)) {
        Some(Tok::Word(w)) => Some(w.to_ascii_lowercase()),
        _ => None,
    }
}
fn is_punct(t: &[Tok], i: Option<usize>, p: &str) -> bool {
    matches!(i.and_then(|i| t.get(i)), Some(Tok::Punct(x)) if x == p)
}
/// Verify balanced parentheses and bound nesting depth before recursing.
fn check_parens(t: &[Tok]) -> Result<(), SelectRefusal> {
    let mut depth = 0usize;
    for tok in t {
        match tok {
            Tok::Punct(p) if p == "(" => {
                depth += 1;
                if depth > MAX_PAREN_DEPTH {
                    return Err(prepare(format!(
                        "parenthesis depth exceeds {MAX_PAREN_DEPTH}"
                    )));
                }
            }
            Tok::Punct(p) if p == ")" => {
                depth = depth
                    .checked_sub(1)
                    .ok_or_else(|| prepare("unbalanced parentheses"))?;
            }
            _ => {}
        }
    }
    if depth != 0 {
        return Err(prepare("unbalanced parentheses"));
    }
    Ok(())
}

/// The index of the `)` that closes the `(` at `open`.
fn close(t: &[Tok], open: usize) -> Result<usize, SelectRefusal> {
    let mut depth = 0usize;
    for (i, x) in t.iter().enumerate().skip(open) {
        match x {
            Tok::Punct(p) if p == "(" => depth += 1,
            Tok::Punct(p) if p == ")" => {
                depth -= 1;
                if depth == 0 {
                    return Ok(i);
                }
            }
            _ => {}
        }
    }
    Err(prepare("unbalanced parentheses"))
}
/// The arguments of a call: `(start_offset, slice)` between commas at depth 0.
fn split_args_off(t: &[Tok]) -> Vec<(usize, &[Tok])> {
    if sig(t, 0).is_none() {
        return Vec::new();
    }
    let (mut args, mut depth, mut from) = (Vec::new(), 0i32, 0);
    for (i, x) in t.iter().enumerate() {
        match x {
            Tok::Punct(p) if p == "(" => depth += 1,
            Tok::Punct(p) if p == ")" => depth -= 1,
            Tok::Punct(p) if p == "," && depth == 0 => {
                args.push((from, &t[from..i]));
                from = i + 1;
            }
            _ => {}
        }
    }
    args.push((from, &t[from..]));
    args
}
/// The arguments of a call: the tokens between commas at depth 0.
fn split_args(t: &[Tok]) -> Vec<&[Tok]> {
    split_args_off(t).into_iter().map(|(_, s)| s).collect()
}
/// The one string literal an argument is, or `None`.
fn only_literal(t: &[Tok]) -> Option<&str> {
    let mut found = t.iter().filter(|x| **x != Tok::Space);
    match (found.next(), found.next()) {
        (Some(Tok::Str(s)), None) => Some(s),
        _ => None,
    }
}

/// A SQLite JSON path (`$`, `.key`, `[n]`) as a PostgreSQL text array.
fn json_path(arg: &[Tok]) -> Result<String, SelectRefusal> {
    let bad = || prepare("a JSON path must be a literal of $, .key and [n] steps");
    let path = only_literal(arg).ok_or_else(bad)?;
    let mut rest = path.strip_prefix('$').ok_or_else(bad)?;
    let mut steps = Vec::new();
    while !rest.is_empty() {
        let (step, tail) = if let Some(r) = rest.strip_prefix('.') {
            let end = r.find(['.', '[']).unwrap_or(r.len());
            r.split_at(end)
        } else if let Some(r) = rest.strip_prefix('[') {
            let end = r.find(']').ok_or_else(bad)?;
            let (n, tail) = r.split_at(end);
            if n.is_empty() || !n.bytes().all(|c| c.is_ascii_digit()) {
                return Err(bad());
            }
            (n, &tail[1..])
        } else {
            return Err(bad());
        };
        if step.is_empty() || !step.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_') {
            return Err(bad());
        }
        steps.push(step);
        rest = tail;
    }
    Ok(format!("'{{{}}}'", steps.join(",")))
}

/// `printf(format, ...)` with `%s`, `%d`, `%i`, `%f`, `%.<n>f` and `%%`.
fn printf(format: &[Tok], args: &[String]) -> Result<String, SelectRefusal> {
    let fmt = only_literal(format).ok_or_else(|| prepare("printf needs a literal format"))?;
    let (mut parts, mut text, mut args) = (Vec::new(), String::new(), args.iter());
    let mut chars = fmt.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '%' {
            text.push(c);
            continue;
        }
        let mut spec = String::new();
        while let Some(&x) = chars.peek() {
            chars.next();
            spec.push(x);
            if x.is_ascii_alphabetic() || x == '%' {
                break;
            }
        }
        if spec == "%" {
            text.push('%');
            continue;
        }
        if !text.is_empty() {
            parts.push(literal(&std::mem::take(&mut text)));
        }
        let arg = args
            .next()
            .ok_or_else(|| prepare("printf has fewer arguments than conversions"))?;
        let digits = spec.strip_prefix('.').and_then(|s| s.strip_suffix('f'));
        parts.push(match (spec.as_str(), digits) {
            ("s", _) => format!("CAST({arg} AS text)"),
            ("d" | "i", _) => format!("CAST(trunc(CAST(coalesce({arg}, 0) AS numeric)) AS bigint)"),
            ("f", _) => format!("round(CAST(coalesce({arg}, 0) AS numeric), 6)"),
            (_, Some(n))
                if !n.is_empty() && n.len() <= 2 && n.bytes().all(|c| c.is_ascii_digit()) =>
            {
                format!("round(CAST(coalesce({arg}, 0) AS numeric), {n})")
            }
            _ => {
                return Err(prepare(format!(
                    "printf conversion %{spec} is not supported"
                )));
            }
        });
    }
    if !text.is_empty() || parts.is_empty() {
        parts.push(literal(&text));
    }
    Ok(format!("concat({})", parts.join(", ")))
}

struct Rewrite {
    schema: String,
    views: BTreeSet<String>,
    slots: BTreeMap<String, usize>,
    /// The views the text reads, as the FROM clauses name them.
    read: RefCell<BTreeSet<String>>,
    /// Per table alias (or view name), its properties of base `boolean` (R19).
    boolean: BTreeMap<String, BTreeSet<String>>,
    /// Per table alias (or view name), its properties stored as `jsonb` (`array`, `struct`, `ref`).
    jsonb: BTreeMap<String, BTreeSet<String>>,
    /// Unambiguous property names that are always `jsonb` across the schema (for derived subqueries).
    jsonb_props: BTreeSet<String>,
    /// The names whose `.key` the text names (R17).
    keyed: BTreeSet<String>,
    /// The names whose `.type` the text names (`json_each.type`, R17).
    typed: BTreeSet<String>,
    /// `json_each` aliases whose `.value` is only ever used as arg 0 of `json_extract` (R17).
    jsonb_elem: BTreeSet<String>,
    /// Global token index of a hoisted view ref -> its materialized CTE name.
    hoisted: BTreeMap<usize, String>,
    /// Global token index of `NOT EXISTS (...)` -> safe InitPlan anti-join rewrite plan.
    anti_joins: BTreeMap<usize, AntiJoin>,
    /// Global token index of `EXISTS (...)` inside `OR` -> inline PK lookup rewrite (`SELECT 1 ... LIMIT 1`).
    pk_exists: BTreeSet<usize>,
}

/// Safe rewrite of `NOT EXISTS (SELECT 1 FROM <view> AS <a> WHERE <a>._key = <lhs> AND <rest>)`
/// where `<rest>` references only `<a>` (no outer aliases), avoiding TOAST-heavy nested-loop anti-joins.
#[derive(Clone)]
struct AntiJoin {
    /// Index of the closing `)` of `EXISTS (...)`.
    end_paren: usize,
    /// Token offset and slice of `<lhs>` (the outer expression compared to `<a>._key`).
    lhs_off: usize,
    lhs_end: usize,
    /// View name (`object_<type>`).
    view: String,
    /// Optional alias as written.
    alias: Option<String>,
    /// Inner-only WHERE predicate slices (excluding `<a>._key = <lhs>`).
    rest: Vec<(usize, usize)>,
}

/// One planned `WITH "<name>" AS MATERIALIZED (SELECT <cols> FROM "<pg>"."<view>" [WHERE ...])`.
struct CteDef {
    name: String,
    view: String,
    cols: BTreeSet<String>,
    filter: Option<(String, Vec<String>)>,
}

/// Planned `WITH "<cte>" AS MATERIALIZED (SELECT <cols> FROM "<pg>"."<view>" [WHERE ...])`
/// clauses for correlated and repeated non-PK expression-subquery view refs.
struct CtePlan {
    ctes: Vec<CteDef>,
    sites: BTreeMap<usize, String>,
}

struct ScopeInfo {
    parent: Option<(usize, usize)>,
    is_derived_from: bool,
    correlated: bool,
    has_natural: bool,
    aliases: BTreeMap<(usize, String), Option<usize>>,
    wheres: BTreeMap<usize, Vec<(usize, usize)>>,
    select_stars: BTreeSet<usize>,
    qual_stars: Vec<(usize, String)>,
    qual_refs: Vec<(usize, String, String)>,
    unqual_idents: Vec<(usize, String)>,
}

impl ScopeInfo {
    fn new(parent: Option<(usize, usize)>, is_derived_from: bool) -> Self {
        Self {
            parent,
            is_derived_from,
            correlated: false,
            has_natural: false,
            aliases: BTreeMap::new(),
            wheres: BTreeMap::new(),
            select_stars: BTreeSet::new(),
            qual_stars: Vec::new(),
            qual_refs: Vec::new(),
            unqual_idents: Vec::new(),
        }
    }
}

struct TableOcc {
    tok_idx: usize,
    view: String,
    scope: usize,
    branch: usize,
    eff: String,
    is_pk_pinned: bool,
    select_all: bool,
    cols: BTreeSet<String>,
}

/// All columns exposed by every view (`object_<T>` and `link_<L>`) of `schema`.
fn view_columns(schema: &Schema) -> BTreeMap<String, BTreeSet<String>> {
    let mut out = BTreeMap::new();
    for (ty, obj) in &schema.object_types {
        let mut cols: BTreeSet<String> = ["_key", "_revision", "_sequence", "_scope"]
            .into_iter()
            .map(str::to_string)
            .collect();
        cols.extend(obj.properties.keys().cloned());
        out.insert(format!("object_{ty}"), cols);
    }
    for link in schema.link_types.keys() {
        let cols: BTreeSet<String> = ["_from_key", "_to_type", "_to_key"]
            .into_iter()
            .map(str::to_string)
            .collect();
        out.insert(format!("link_{link}"), cols);
    }
    out
}

fn sig_before(t: &[Tok], mut i: usize, end: usize) -> Option<usize> {
    while i < end {
        if t.get(i) != Some(&Tok::Space) {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn prev_sig_from(t: &[Tok], i: usize, start: usize) -> Option<usize> {
    if i <= start {
        return None;
    }
    t.get(start..i)?
        .iter()
        .rposition(|x| *x != Tok::Space)
        .map(|k| start + k)
}

fn parse_optional_alias(t: &[Tok], from: usize, end: usize) -> (Option<String>, usize) {
    let mut j = sig_before(t, from, end);
    let has_as = word(t, j).as_deref() == Some("as");
    if has_as {
        j = j.and_then(|k| sig_before(t, k + 1, end));
    }
    match j.and_then(|idx| t.get(idx).map(|tok| (idx, tok))) {
        Some((idx, Tok::Word(w)))
            if has_as || !AFTER_TABLE.contains(&w.to_ascii_lowercase().as_str()) =>
        {
            (Some(w.to_ascii_lowercase()), idx + 1)
        }
        Some((idx, Tok::Ident(s))) => (Some(s.to_ascii_lowercase()), idx + 1),
        _ => (None, from),
    }
}

fn is_non_col_word(lw: &str) -> bool {
    KEYWORDS.contains(&lw)
        || AFTER_TABLE.contains(&lw)
        || matches!(
            lw,
            "true" | "false" | "distinctrow" | "nulls" | "first" | "last"
        )
}

#[allow(clippy::too_many_arguments)]
fn scan_scope_tokens(
    t: &[Tok],
    start: usize,
    end: usize,
    scope: usize,
    branch: &mut usize,
    next_branch: &mut usize,
    rel_depth: usize,
    mut st: Clause,
    view_cols: &BTreeMap<String, BTreeSet<String>>,
    scopes: &mut Vec<ScopeInfo>,
    occs: &mut Vec<TableOcc>,
) {
    let mut i = start;
    let mut operand = false;
    let mut prev_was_as = false;
    let mut open_where: Option<(usize, usize)> = None;
    let close_where = |ow: &mut Option<(usize, usize)>, at: usize, scopes: &mut [ScopeInfo]| {
        if let Some((b, ws)) = ow.take() {
            scopes[scope].wheres.entry(b).or_default().push((ws, at));
        }
    };
    while i < end {
        let Some(tok) = t.get(i) else { break };
        if *tok == Tok::Space {
            i += 1;
            continue;
        }
        let prev_is_dot = is_punct(t, prev_sig_from(t, i, start), ".");
        if st.expect_table {
            match tok {
                Tok::Punct(p) if p == "(" => {
                    let Ok(end_p) = close(t, i) else { break };
                    let first = sig_before(t, i + 1, end_p);
                    if word(t, first).as_deref() == Some("select") {
                        let child = scopes.len();
                        scopes.push(ScopeInfo::new(Some((scope, *branch)), true));
                        let mut cb = 0usize;
                        let mut cnb = 0usize;
                        scan_scope_tokens(
                            t,
                            i + 1,
                            end_p,
                            child,
                            &mut cb,
                            &mut cnb,
                            0,
                            Clause::default(),
                            view_cols,
                            scopes,
                            occs,
                        );
                        let (alias, next_i) = parse_optional_alias(t, end_p + 1, end);
                        if let Some(a) = alias {
                            scopes[scope].aliases.insert((*branch, a), None);
                        }
                        i = next_i;
                    } else {
                        let mut b_local = *branch;
                        scan_scope_tokens(
                            t,
                            i + 1,
                            end_p,
                            scope,
                            &mut b_local,
                            next_branch,
                            rel_depth + 1,
                            Clause {
                                in_from: true,
                                expect_table: true,
                                cross: false,
                                join_on: false,
                            },
                            view_cols,
                            scopes,
                            occs,
                        );
                        let (alias, next_i) = parse_optional_alias(t, end_p + 1, end);
                        if let Some(a) = alias {
                            scopes[scope].aliases.insert((*branch, a), None);
                        }
                        i = next_i;
                    }
                    st.expect_table = false;
                    operand = true;
                    prev_was_as = false;
                    continue;
                }
                Tok::Word(_) | Tok::Ident(_) => {
                    let name = match tok {
                        Tok::Ident(s) => s.clone(),
                        Tok::Word(w) => w.to_ascii_lowercase(),
                        _ => unreachable!(),
                    };
                    let next = sig_before(t, i + 1, end);
                    if is_punct(t, next, "(") {
                        let open = next.unwrap_or(i);
                        let Ok(end_p) = close(t, open) else { break };
                        let mut b_local = *branch;
                        scan_scope_tokens(
                            t,
                            open + 1,
                            end_p,
                            scope,
                            &mut b_local,
                            next_branch,
                            rel_depth + 1,
                            Clause::default(),
                            view_cols,
                            scopes,
                            occs,
                        );
                        let (alias, next_i) = parse_optional_alias(t, end_p + 1, end);
                        let eff = alias.unwrap_or_else(|| name.to_ascii_lowercase());
                        scopes[scope].aliases.insert((*branch, eff), None);
                        i = next_i;
                    } else if is_punct(t, next, ".") {
                        i += 1;
                    } else {
                        let (alias, next_i) = parse_optional_alias(t, i + 1, end);
                        if view_cols.contains_key(&name) {
                            let eff = alias.unwrap_or_else(|| name.clone());
                            let occ_idx = occs.len();
                            occs.push(TableOcc {
                                tok_idx: i,
                                view: name,
                                scope,
                                branch: *branch,
                                eff: eff.clone(),
                                is_pk_pinned: false,
                                select_all: false,
                                cols: BTreeSet::new(),
                            });
                            scopes[scope].aliases.insert((*branch, eff), Some(occ_idx));
                        }
                        i = next_i;
                    }
                    st.expect_table = false;
                    operand = true;
                    prev_was_as = false;
                    continue;
                }
                _ => {
                    st.expect_table = false;
                }
            }
        }
        match tok {
            Tok::Str(_) | Tok::Num(_) | Tok::Param(_) => {
                operand = true;
                prev_was_as = false;
            }
            Tok::Punct(p) => {
                operand = p == "(";
                match p.as_str() {
                    "(" => {
                        let Ok(end_p) = close(t, i) else { break };
                        let first = sig_before(t, i + 1, end_p);
                        if word(t, first).as_deref() == Some("select") {
                            let child = scopes.len();
                            scopes.push(ScopeInfo::new(Some((scope, *branch)), false));
                            let mut cb = 0usize;
                            let mut cnb = 0usize;
                            scan_scope_tokens(
                                t,
                                i + 1,
                                end_p,
                                child,
                                &mut cb,
                                &mut cnb,
                                0,
                                Clause::default(),
                                view_cols,
                                scopes,
                                occs,
                            );
                        } else {
                            let mut b_local = *branch;
                            scan_scope_tokens(
                                t,
                                i + 1,
                                end_p,
                                scope,
                                &mut b_local,
                                next_branch,
                                rel_depth + 1,
                                Clause::default(),
                                view_cols,
                                scopes,
                                occs,
                            );
                        }
                        i = end_p + 1;
                        operand = true;
                        prev_was_as = false;
                        continue;
                    }
                    "," => {
                        if st.in_from {
                            st.expect_table = true;
                        }
                    }
                    "*" if rel_depth == 0 && !st.in_from && open_where.is_none() => {
                        let prev = prev_sig_from(t, i, start);
                        let is_select_star = is_punct(t, prev, ",")
                            || matches!(
                                word(t, prev).as_deref(),
                                Some("select" | "distinct" | "all")
                            );
                        if is_select_star {
                            scopes[scope].select_stars.insert(*branch);
                        }
                    }
                    _ => {}
                }
                prev_was_as = false;
            }
            Tok::Word(w) => {
                let lw = w.to_ascii_lowercase();
                let next = sig_before(t, i + 1, end);
                if operand && !prev_is_dot && lw == "is" {
                    let not = next.filter(|_| word(t, next).as_deref() == Some("not"));
                    let after = not.map_or(next, |n| sig_before(t, n + 1, end));
                    if word(t, after).as_deref() == Some("distinct") {
                        let from = after.and_then(|d| sig_before(t, d + 1, end));
                        if word(t, from).as_deref() == Some("from") {
                            operand = false;
                            prev_was_as = false;
                            i = from.unwrap_or(i) + 1;
                            continue;
                        }
                    }
                }
                if !prev_is_dot && is_punct(t, next, ".") {
                    let dot = next.unwrap_or(i);
                    let after_dot = sig_before(t, dot + 1, end);
                    if is_punct(t, after_dot, "*") {
                        scopes[scope].qual_stars.push((*branch, lw));
                        i = after_dot.unwrap_or(dot) + 1;
                        operand = true;
                        prev_was_as = false;
                        continue;
                    }
                    if let Some(col_idx) = after_dot
                        && !is_punct(t, sig_before(t, col_idx + 1, end), "(")
                        && let Some(col) = name_at(t, Some(col_idx))
                    {
                        scopes[scope].qual_refs.push((*branch, lw, col));
                        i = col_idx + 1;
                        operand = true;
                        prev_was_as = false;
                        continue;
                    }
                }
                if !prev_was_as && !prev_is_dot && !is_punct(t, next, "(") && !is_non_col_word(&lw)
                {
                    scopes[scope].unqual_idents.push((*branch, lw.clone()));
                }
                if !prev_was_as && !prev_is_dot && st.in_from && lw == "natural" {
                    scopes[scope].has_natural = true;
                }
                if rel_depth == 0 {
                    match lw.as_str() {
                        "select" => {
                            close_where(&mut open_where, i, scopes);
                            if i != sig_before(t, start, end).unwrap_or(start) {
                                *next_branch += 1;
                                *branch = *next_branch;
                            }
                            st = Clause::default();
                        }
                        "from" => (st.in_from, st.expect_table) = (true, true),
                        "join" if st.in_from => st.expect_table = true,
                        "where" => {
                            close_where(&mut open_where, i, scopes);
                            (st.in_from, st.expect_table) = (false, false);
                            open_where = Some((*branch, i + 1));
                        }
                        _ if END_FROM.contains(&lw.as_str()) => {
                            close_where(&mut open_where, i, scopes);
                            (st.in_from, st.expect_table) = (false, false);
                        }
                        _ => {}
                    }
                } else if lw == "from" {
                    (st.in_from, st.expect_table) = (true, true);
                } else if lw == "join" && st.in_from {
                    st.expect_table = true;
                } else if END_FROM.contains(&lw.as_str()) {
                    (st.in_from, st.expect_table) = (false, false);
                }
                prev_was_as = lw == "as";
                operand = !KEYWORDS.contains(&lw.as_str())
                    || matches!(lw.as_str(), "end" | "null")
                    || prev_is_dot;
            }
            Tok::Ident(s) => {
                let ls = s.to_ascii_lowercase();
                let next = sig_before(t, i + 1, end);
                if !prev_is_dot && is_punct(t, next, ".") {
                    let dot = next.unwrap_or(i);
                    let after_dot = sig_before(t, dot + 1, end);
                    if is_punct(t, after_dot, "*") {
                        scopes[scope].qual_stars.push((*branch, ls));
                        i = after_dot.unwrap_or(dot) + 1;
                        operand = true;
                        prev_was_as = false;
                        continue;
                    }
                    if let Some(col_idx) = after_dot
                        && !is_punct(t, sig_before(t, col_idx + 1, end), "(")
                        && let Some(col) = name_at(t, Some(col_idx))
                    {
                        scopes[scope].qual_refs.push((*branch, ls, col));
                        i = col_idx + 1;
                        operand = true;
                        prev_was_as = false;
                        continue;
                    }
                }
                if !prev_was_as && !prev_is_dot && !is_punct(t, next, "(") {
                    scopes[scope].unqual_idents.push((*branch, ls));
                }
                operand = true;
                prev_was_as = false;
            }
            Tok::Space => unreachable!(),
        }
        i += 1;
    }
    if rel_depth == 0 {
        close_where(&mut open_where, end, scopes);
    }
}

/// Whether `t[ws..we]` contains a standalone top-level conjunctive predicate
/// `<eff>._key = <param|str|num>` and no top-level `OR` (outside parens/`CASE`).
fn where_pins_pk(t: &[Tok], ws: usize, we: usize, eff: &str) -> bool {
    let mut i = ws;
    let mut depth = 0usize;
    let mut case_depth = 0usize;
    let mut pinned = false;
    while i < we {
        let Some(tok) = t.get(i) else { break };
        match tok {
            Tok::Punct(p) if p == "(" => {
                depth += 1;
                i += 1;
                continue;
            }
            Tok::Punct(p) if p == ")" => {
                depth = depth.saturating_sub(1);
                i += 1;
                continue;
            }
            Tok::Word(w) if depth == 0 => {
                let lw = w.to_ascii_lowercase();
                if lw == "case" {
                    case_depth += 1;
                    i += 1;
                    continue;
                }
                if lw == "end" {
                    case_depth = case_depth.saturating_sub(1);
                    i += 1;
                    continue;
                }
                if case_depth == 0 && lw == "or" {
                    return false;
                }
            }
            _ => {}
        }
        if depth == 0
            && case_depth == 0
            && let Some(alias) = name_at(t, Some(i))
            && alias == eff
        {
            let before = prev_sig_from(t, i, ws);
            let before_ok = before.is_none() || word(t, before).as_deref() == Some("and");
            if before_ok
                && let Some(dot) = sig_before(t, i + 1, we)
                && is_punct(t, Some(dot), ".")
                && let Some(col) = sig_before(t, dot + 1, we)
                && name_at(t, Some(col)).as_deref() == Some("_key")
                && let Some(op) = sig_before(t, col + 1, we)
                && (is_punct(t, Some(op), "=") || is_punct(t, Some(op), "=="))
                && let Some(rhs) = sig_before(t, op + 1, we)
                && matches!(t.get(rhs), Some(Tok::Param(_) | Tok::Str(_) | Tok::Num(_)))
            {
                let after = sig_before(t, rhs + 1, we);
                if after.is_none() || word(t, after).as_deref() == Some("and") {
                    pinned = true;
                }
            }
        }
        i += 1;
    }
    pinned
}

/// Property names of `object_<T>` declared as `PropertyType::Ref(_)` (each
/// receives an `idx_ont_<T>_<prop>_nk` partial expression index per R11).
fn indexed_ref_cols(schema: &Schema, view: &str) -> BTreeSet<String> {
    let Some(ty_name) = view.strip_prefix("object_") else {
        return BTreeSet::new();
    };
    let Some(obj) = schema.object_types.get(ty_name) else {
        return BTreeSet::new();
    };
    obj.properties
        .iter()
        .filter(|(_, def)| matches!(def.ty, PropertyType::Ref(_)))
        .map(|(prop, _)| prop.clone())
        .collect()
}

/// Whether a WHERE span has a standalone top-level conjunctive
/// `json_extract(<eff>.<ref_prop>, '$.native_key') = <param|literal>` predicate
/// (with no top-level `OR` outside parentheses/`CASE`), matching an
/// `idx_ont_<T>_<ref_prop>_nk` index.
fn where_pins_ref_nk(
    t: &[Tok],
    ws: usize,
    we: usize,
    eff: &str,
    ref_props: &BTreeSet<String>,
) -> bool {
    let mut i = ws;
    let mut depth = 0usize;
    let mut case_depth = 0usize;
    let mut pinned = false;
    while i < we {
        let Some(tok) = t.get(i) else { break };
        match tok {
            Tok::Punct(p) if p == "(" => {
                depth += 1;
                i += 1;
                continue;
            }
            Tok::Punct(p) if p == ")" => {
                depth = depth.saturating_sub(1);
                i += 1;
                continue;
            }
            Tok::Word(w) if depth == 0 => {
                let lw = w.to_ascii_lowercase();
                if lw == "case" {
                    case_depth += 1;
                    i += 1;
                    continue;
                }
                if lw == "end" {
                    case_depth = case_depth.saturating_sub(1);
                    i += 1;
                    continue;
                }
                if case_depth == 0 && lw == "or" {
                    return false;
                }
            }
            _ => {}
        }
        if depth == 0 && case_depth == 0 && word(t, Some(i)).as_deref() == Some("json_extract") {
            let before = prev_sig_from(t, i, ws);
            let before_ok = before.is_none() || word(t, before).as_deref() == Some("and");
            if before_ok
                && let Some(open) = sig_before(t, i + 1, we)
                && is_punct(t, Some(open), "(")
                && let Some(alias_i) = sig_before(t, open + 1, we)
                && name_at(t, Some(alias_i)).as_deref() == Some(eff)
                && let Some(dot) = sig_before(t, alias_i + 1, we)
                && is_punct(t, Some(dot), ".")
                && let Some(col_i) = sig_before(t, dot + 1, we)
                && name_at(t, Some(col_i)).is_some_and(|c| ref_props.contains(&c))
                && let Some(comma) = sig_before(t, col_i + 1, we)
                && is_punct(t, Some(comma), ",")
                && let Some(path_i) = sig_before(t, comma + 1, we)
                && matches!(t.get(path_i), Some(Tok::Str(p)) if p == "$.native_key")
                && let Some(close_i) = sig_before(t, path_i + 1, we)
                && is_punct(t, Some(close_i), ")")
                && let Some(op) = sig_before(t, close_i + 1, we)
                && (is_punct(t, Some(op), "=") || is_punct(t, Some(op), "=="))
                && let Some(rhs) = sig_before(t, op + 1, we)
                && matches!(t.get(rhs), Some(Tok::Param(_) | Tok::Str(_) | Tok::Num(_)))
            {
                let after = sig_before(t, rhs + 1, we);
                if after.is_none() || word(t, after).as_deref() == Some("and") {
                    pinned = true;
                }
            }
        }
        i += 1;
    }
    pinned
}

fn resolve_alias(
    scopes: &[ScopeInfo],
    mut scope: usize,
    mut branch: usize,
    alias: &str,
) -> Option<(usize, Option<usize>)> {
    loop {
        if let Some(&target) = scopes[scope].aliases.get(&(branch, alias.to_string())) {
            return Some((scope, target));
        }
        let (p_scope, p_branch) = scopes[scope].parent?;
        scope = p_scope;
        branch = p_branch;
    }
}

/// Analyze the token stream of a `SELECT` and plan `MATERIALIZED` CTEs for
/// schema views referenced inside correlated or repeated non-PK expression
/// subqueries. Never fails; invalid SQL is still refused by `Rewrite`.
/// Extract top-level conjunctive `<eff>.<col> = '<lit>'` or `<eff>.<col> IN ('<lit>', ...)`
/// predicates (only when no top-level `OR` is present in `t[ws..we]`).
fn where_indexed_eq_in(
    t: &[Tok],
    ws: usize,
    we: usize,
    eff: &str,
    indexed_cols: &BTreeSet<String>,
) -> BTreeMap<String, BTreeSet<String>> {
    let mut out: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let Some(parts) = split_top_and(t, ws, we) else {
        return out;
    };
    for (ps, pe) in parts {
        let Some(a_idx) = sig_before(t, ps, pe) else {
            continue;
        };
        if name_at(t, Some(a_idx)).as_deref() != Some(eff) {
            continue;
        }
        let Some(dot) = sig_before(t, a_idx + 1, pe).filter(|d| is_punct(t, Some(*d), ".")) else {
            continue;
        };
        let Some(col_idx) = sig_before(t, dot + 1, pe) else {
            continue;
        };
        let Some(col) = name_at(t, Some(col_idx)) else {
            continue;
        };
        if !indexed_cols.contains(&col) {
            continue;
        }
        let Some(op_idx) = sig_before(t, col_idx + 1, pe) else {
            continue;
        };
        let mut vals = BTreeSet::new();
        if is_punct(t, Some(op_idx), "=") || is_punct(t, Some(op_idx), "==") {
            if let Some(v_idx) = sig_before(t, op_idx + 1, pe)
                && let Some(Tok::Str(s)) = t.get(v_idx)
                && sig_before(t, v_idx + 1, pe).is_none()
            {
                vals.insert(s.clone());
            }
        } else if word(t, Some(op_idx)).as_deref() == Some("in")
            && let Some(open) = sig_before(t, op_idx + 1, pe).filter(|o| is_punct(t, Some(*o), "("))
            && let Ok(end_p) = close(t, open)
            && sig_before(t, end_p + 1, pe).is_none()
        {
            let inner = &t[open + 1..end_p];
            let items = split_args(inner);
            if !items.is_empty() && items.iter().all(|it| only_literal(it).is_some()) {
                for it in items {
                    if let Some(s) = only_literal(it) {
                        vals.insert(s.to_string());
                    }
                }
            }
        }
        if !vals.is_empty() {
            out.entry(col)
                .and_modify(|cur| cur.retain(|v| vals.contains(v)))
                .or_insert(vals);
        }
    }
    out
}

/// Text-indexed property names of `view` that `ddl.rs` creates a partial expression index on.
fn indexed_text_cols(schema: &Schema, view: &str) -> BTreeSet<String> {
    const INDEXED_NAMES: &[&str] = &[
        "status", "state", "detector", "role", "kind", "provider", "suite",
    ];
    let Some(ty) = view.strip_prefix("object_") else {
        return BTreeSet::new();
    };
    let Some(obj) = schema.object_types.get(ty) else {
        return BTreeSet::new();
    };
    obj.properties
        .iter()
        .filter(|(name, prop)| {
            let is_str = base(schema, &prop.ty) == Some(ScalarType::String);
            if !is_str {
                return false;
            }
            if INDEXED_NAMES.contains(&name.as_str()) {
                return true;
            }
            matches!(
                &prop.ty,
                PropertyType::ValueType(v)
                    if schema
                        .value_types
                        .get(&v.value_type)
                        .is_some_and(|d| d.enum_values.is_some())
            )
        })
        .map(|(name, _)| name.to_ascii_lowercase())
        .collect()
}

fn plan_view_ctes(schema: &Schema, t: &[Tok], skip_hoist: &BTreeSet<usize>) -> CtePlan {
    let view_cols = view_columns(schema);
    let mut scopes = vec![ScopeInfo::new(None, false)];
    let mut occs = Vec::new();
    let mut b = 0usize;
    let mut nb = 0usize;
    scan_scope_tokens(
        t,
        0,
        t.len(),
        0,
        &mut b,
        &mut nb,
        0,
        Clause::default(),
        &view_cols,
        &mut scopes,
        &mut occs,
    );

    // Resolve qualified references: mark correlated ancestor chain and collect columns.
    for s in 0..scopes.len() {
        let qual_refs = std::mem::take(&mut scopes[s].qual_refs);
        for (br, ident, col) in qual_refs {
            if let Some((decl_scope, target)) = resolve_alias(&scopes, s, br, &ident) {
                let mut cur = s;
                while cur != decl_scope {
                    scopes[cur].correlated = true;
                    let Some((p, _)) = scopes[cur].parent else {
                        break;
                    };
                    cur = p;
                }
                if let Some(occ_idx) = target {
                    let view = &occs[occ_idx].view;
                    if view_cols.get(view).is_some_and(|cols| cols.contains(&col)) {
                        occs[occ_idx].cols.insert(col);
                    }
                }
            }
        }
        let qual_stars = std::mem::take(&mut scopes[s].qual_stars);
        for (br, ident) in qual_stars {
            if let Some((_, Some(occ_idx))) = resolve_alias(&scopes, s, br, &ident) {
                occs[occ_idx].select_all = true;
            }
        }
    }

    // Mark SELECT * tables and match unqualified column identifiers per branch.
    let mut by_scope_branch: BTreeMap<(usize, usize), Vec<usize>> = BTreeMap::new();
    for (idx, occ) in occs.iter().enumerate() {
        by_scope_branch
            .entry((occ.scope, occ.branch))
            .or_default()
            .push(idx);
    }
    for s in 0..scopes.len() {
        for &br in &scopes[s].select_stars {
            if let Some(idxs) = by_scope_branch.get(&(s, br)) {
                for &idx in idxs {
                    occs[idx].select_all = true;
                }
            }
        }
        let unqual = std::mem::take(&mut scopes[s].unqual_idents);
        for (br, ident) in unqual {
            let mut matched_here = false;
            if let Some(idxs) = by_scope_branch.get(&(s, br)) {
                for &idx in idxs {
                    let view = &occs[idx].view;
                    if view_cols
                        .get(view)
                        .is_some_and(|cols| cols.contains(&ident))
                    {
                        occs[idx].cols.insert(ident.clone());
                        matched_here = true;
                    }
                }
            }
            if !matched_here {
                let mut cur = scopes[s].parent;
                while let Some((ps, pb)) = cur {
                    let mut matched = false;
                    if let Some(idxs) = by_scope_branch.get(&(ps, pb)) {
                        for &idx in idxs {
                            let view = &occs[idx].view;
                            if view_cols
                                .get(view)
                                .is_some_and(|cols| cols.contains(&ident))
                            {
                                occs[idx].cols.insert(ident.clone());
                                matched = true;
                            }
                        }
                    }
                    if matched {
                        break;
                    }
                    cur = scopes[ps].parent;
                }
            }
        }
    }

    let is_expr_subquery = |s: usize| {
        scopes[s].parent.is_some() && !scopes[s].is_derived_from && !scopes[s].has_natural
    };
    for occ in &mut occs {
        if is_expr_subquery(occ.scope)
            && let Some(spans) = scopes[occ.scope].wheres.get(&occ.branch)
        {
            let ref_props = indexed_ref_cols(schema, &occ.view);
            occ.is_pk_pinned = spans.iter().any(|&(ws, we)| {
                where_pins_pk(t, ws, we, &occ.eff)
                    || (!scopes[occ.scope].correlated
                        && !ref_props.is_empty()
                        && where_pins_ref_nk(t, ws, we, &occ.eff, &ref_props))
            });
        }
    }

    let mut non_pk_scopes: BTreeMap<String, BTreeSet<usize>> = BTreeMap::new();
    for occ in &occs {
        if is_expr_subquery(occ.scope) && !occ.is_pk_pinned && !skip_hoist.contains(&occ.tok_idx) {
            non_pk_scopes
                .entry(occ.view.clone())
                .or_default()
                .insert(occ.scope);
        }
    }
    let mut by_view: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (idx, occ) in occs.iter().enumerate() {
        if is_expr_subquery(occ.scope)
            && !occ.is_pk_pinned
            && !skip_hoist.contains(&occ.tok_idx)
            && (scopes[occ.scope].correlated
                || non_pk_scopes
                    .get(&occ.view)
                    .is_some_and(|set| set.len() >= 2))
        {
            by_view.entry(occ.view.clone()).or_default().push(idx);
        }
    }
    if by_view.is_empty() {
        return CtePlan {
            ctes: Vec::new(),
            sites: BTreeMap::new(),
        };
    }

    let mut used_names: BTreeSet<String> = t
        .iter()
        .filter_map(|tok| match tok {
            Tok::Word(w) | Tok::Ident(w) => Some(w.to_ascii_lowercase()),
            _ => None,
        })
        .collect();
    let mut next_id = 0usize;
    let mut ctes = Vec::new();
    let mut sites = BTreeMap::new();
    for (view, idxs) in by_view {
        let mut cols = BTreeSet::new();
        for &idx in &idxs {
            if occs[idx].select_all {
                if let Some(all) = view_cols.get(&view) {
                    cols.extend(all.iter().cloned());
                }
                break;
            }
            cols.extend(occs[idx].cols.iter().cloned());
        }
        if cols.is_empty() {
            cols.insert(
                if view.starts_with("object_") {
                    "_key"
                } else {
                    "_from_key"
                }
                .to_string(),
            );
        }
        let idx_cols = indexed_text_cols(schema, &view);
        let mut common_filter: Option<BTreeMap<String, BTreeSet<String>>> = None;
        for &idx in &idxs {
            let occ = &occs[idx];
            // Only push down when the subquery scope/branch references a single view (no JOIN).
            let single_table = by_scope_branch
                .get(&(occ.scope, occ.branch))
                .is_some_and(|v| v.len() == 1);
            let Some(spans) = scopes[occ.scope].wheres.get(&occ.branch) else {
                common_filter = Some(BTreeMap::new());
                break;
            };
            if !single_table || spans.is_empty() || idx_cols.is_empty() {
                common_filter = Some(BTreeMap::new());
                break;
            }
            let mut occ_map: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
            for &(ws, we) in spans {
                for (c, vs) in where_indexed_eq_in(t, ws, we, &occ.eff, &idx_cols) {
                    occ_map
                        .entry(c)
                        .and_modify(|cur| cur.retain(|v| vs.contains(v)))
                        .or_insert(vs);
                }
            }
            common_filter = Some(match common_filter {
                None => occ_map,
                Some(mut acc) => {
                    acc.retain(|c, vs| {
                        if let Some(other) = occ_map.get(c) {
                            vs.extend(other.iter().cloned());
                            true
                        } else {
                            false
                        }
                    });
                    acc
                }
            });
        }
        let cte_filter = common_filter
            .and_then(|m| {
                m.into_iter()
                    .filter(|(_, vs)| !vs.is_empty())
                    .min_by_key(|(c, vs)| (vs.len(), c.clone()))
            })
            .map(|(c, vs)| (c, vs.into_iter().collect::<Vec<_>>()));
        let cte_name = loop {
            let cand = format!("_ont_cte_{next_id}");
            next_id += 1;
            if !used_names.contains(&cand) {
                break cand;
            }
        };
        used_names.insert(cte_name.clone());
        for idx in idxs {
            sites.insert(occs[idx].tok_idx, cte_name.clone());
        }
        if let Some((ref col, _)) = cte_filter {
            cols.insert(col.clone());
        }
        ctes.push(CteDef {
            name: cte_name,
            view,
            cols,
            filter: cte_filter,
        });
    }
    CtePlan { ctes, sites }
}

/// The base scalar of a property type, through a value type.
fn base(schema: &Schema, ty: &PropertyType) -> Option<ScalarType> {
    match ty {
        PropertyType::Scalar(s) => Some(*s),
        PropertyType::ValueType(v) => schema.value_types.get(&v.value_type).map(|d| d.base),
        _ => None,
    }
}

/// A word or quoted identifier, lowercased.
fn name_at(t: &[Tok], i: Option<usize>) -> Option<String> {
    match i.and_then(|i| t.get(i)) {
        Some(Tok::Word(w) | Tok::Ident(w)) => Some(w.to_ascii_lowercase()),
        _ => None,
    }
}

/// Per alias or view name of an object view, the properties of base
/// `boolean` in every object type the name stands for in the text; a name
/// that is also the alias of anything else stands for no view (R19).
fn boolean_columns(schema: &Schema, t: &[Tok]) -> BTreeMap<String, BTreeSet<String>> {
    let mut types: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut other: BTreeSet<String> = BTreeSet::new();
    for k in (0..t.len()).filter(|k| t.get(*k) != Some(&Tok::Space)) {
        let (next, before) = (sig(t, k + 1), prev_sig(t, k));
        let table = !is_punct(t, next, ".") && !is_punct(t, next, "(") && !is_punct(t, before, ".");
        let view = name_at(t, Some(k))
            .filter(|_| table)
            .and_then(|n| Some((n.strip_prefix("object_")?.to_string(), n)))
            .filter(|(ty, _)| schema.object_types.contains_key(ty));
        let after_as = word(t, next).as_deref() == Some("as");
        let alias_at = if after_as {
            next.and_then(|j| sig(t, j + 1))
        } else {
            next
        };
        let alias = match alias_at.and_then(|j| t.get(j)) {
            Some(Tok::Word(w))
                if after_as || !AFTER_TABLE.contains(&w.to_ascii_lowercase().as_str()) =>
            {
                Some(w.to_ascii_lowercase())
            }
            Some(Tok::Ident(s)) => Some(s.to_ascii_lowercase()),
            _ => None,
        };
        if let Some((ty, n)) = view {
            types.entry(n).or_default().insert(ty.clone());
            if let Some(a) = alias {
                types.entry(a).or_default().insert(ty);
            }
        } else if let Some(a) = alias.filter(|_| after_as || is_punct(t, Some(k), ")")) {
            // The alias of a subquery, a json_each, a column or a cast type.
            other.insert(a);
        }
    }
    let boolean_of = |ty: &String| -> BTreeSet<String> {
        schema.object_types.get(ty).map_or_else(BTreeSet::new, |o| {
            o.properties
                .iter()
                .filter(|(_, p)| base(schema, &p.ty) == Some(ScalarType::Boolean))
                .map(|(name, _)| name.to_ascii_lowercase())
                .collect()
        })
    };
    types
        .into_iter()
        .filter(|(n, _)| !other.contains(n))
        .filter_map(|(n, tys)| {
            let mut each = tys.iter().map(boolean_of);
            let first = each.next()?;
            let cols: BTreeSet<String> =
                each.fold(first, |c, own| c.intersection(&own).cloned().collect());
            (!cols.is_empty()).then_some((n, cols))
        })
        .collect()
}

/// Per alias or view name of an object view, the properties stored as `jsonb`
/// (reference, array, or struct) in every object type the name stands for.
fn jsonb_columns(schema: &Schema, t: &[Tok]) -> BTreeMap<String, BTreeSet<String>> {
    let mut types: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut other: BTreeSet<String> = BTreeSet::new();
    for k in (0..t.len()).filter(|k| t.get(*k) != Some(&Tok::Space)) {
        let (next, before) = (sig(t, k + 1), prev_sig(t, k));
        let table = !is_punct(t, next, ".") && !is_punct(t, next, "(") && !is_punct(t, before, ".");
        let view = name_at(t, Some(k))
            .filter(|_| table)
            .and_then(|n| Some((n.strip_prefix("object_")?.to_string(), n)))
            .filter(|(ty, _)| schema.object_types.contains_key(ty));
        let after_as = word(t, next).as_deref() == Some("as");
        let alias_at = if after_as {
            next.and_then(|j| sig(t, j + 1))
        } else {
            next
        };
        let alias = match alias_at.and_then(|j| t.get(j)) {
            Some(Tok::Word(w))
                if after_as || !AFTER_TABLE.contains(&w.to_ascii_lowercase().as_str()) =>
            {
                Some(w.to_ascii_lowercase())
            }
            Some(Tok::Ident(s)) => Some(s.to_ascii_lowercase()),
            _ => None,
        };
        if let Some((ty, n)) = view {
            types.entry(n).or_default().insert(ty.clone());
            if let Some(a) = alias {
                types.entry(a).or_default().insert(ty);
            }
        } else if let Some(a) = alias.filter(|_| after_as || is_punct(t, Some(k), ")")) {
            other.insert(a);
        }
    }
    let jsonb_of = |ty: &String| -> BTreeSet<String> {
        schema.object_types.get(ty).map_or_else(BTreeSet::new, |o| {
            o.properties
                .iter()
                .filter(|(_, p)| base(schema, &p.ty).is_none())
                .map(|(name, _)| name.to_ascii_lowercase())
                .collect()
        })
    };
    types
        .into_iter()
        .filter(|(n, _)| !other.contains(n))
        .filter_map(|(n, tys)| {
            let mut each = tys.iter().map(jsonb_of);
            let first = each.next()?;
            let cols: BTreeSet<String> =
                each.fold(first, |c, own| c.intersection(&own).cloned().collect());
            (!cols.is_empty()).then_some((n, cols))
        })
        .collect()
}

/// Property names that are unambiguously `jsonb` (`array`/`struct`/`ref`) in every
/// object type where they appear (never a scalar/value-type property in another type).
fn unambiguous_jsonb_props(schema: &Schema) -> BTreeSet<String> {
    let mut is_jsonb: BTreeSet<String> = BTreeSet::new();
    let mut is_scalar: BTreeSet<String> = BTreeSet::new();
    for obj in schema.object_types.values() {
        for (name, p) in &obj.properties {
            let ln = name.to_ascii_lowercase();
            if base(schema, &p.ty).is_none() {
                is_jsonb.insert(ln);
            } else {
                is_scalar.insert(ln);
            }
        }
    }
    is_jsonb.difference(&is_scalar).cloned().collect()
}

/// The names whose `.key` the text names (`<name>.key`), lowercased (R17).
fn keyed_names(t: &[Tok]) -> BTreeSet<String> {
    dot_prop_names(t, "key")
}

/// The names whose `.type` the text names (`<name>.type`), lowercased (R17).
fn typed_names(t: &[Tok]) -> BTreeSet<String> {
    dot_prop_names(t, "type")
}

fn dot_prop_names(t: &[Tok], prop: &str) -> BTreeSet<String> {
    (0..t.len())
        .filter(|k| !is_punct(t, prev_sig(t, *k), "."))
        .filter(|k| is_punct(t, sig(t, k + 1), "."))
        .filter(|k| {
            let dot = sig(t, k + 1).unwrap_or(*k);
            name_at(t, sig(t, dot + 1)).as_deref() == Some(prop)
        })
        .filter_map(|k| name_at(t, Some(k)))
        .collect()
}

/// Aliases of `json_each(...)` whose `.value` is referenced exclusively as the
/// first argument of `json_extract(<alias>.value, <path>)`, with no `.type`,
/// no `<alias>.*`, and no unqualified `value` reference in the query.
fn jsonb_only_aliases(t: &[Tok], typed: &BTreeSet<String>) -> BTreeSet<String> {
    let mut je_aliases = BTreeSet::new();
    let mut other_aliases = BTreeSet::new();
    let mut has_unqual_value = false;
    for i in 0..t.len() {
        if let Some(w) = word(t, Some(i)) {
            if w == "value" && !is_punct(t, prev_sig(t, i), ".") && !is_punct(t, sig(t, i + 1), "(")
            {
                has_unqual_value = true;
            }
            if w == "json_each" && is_punct(t, sig(t, i + 1), "(") {
                let open = sig(t, i + 1).unwrap_or(i);
                if let Ok(end) = close(t, open) {
                    let mut j = sig(t, end + 1);
                    if word(t, j).as_deref() == Some("as") {
                        j = j.and_then(|k| sig(t, k + 1));
                    }
                    if let Some(a) = name_at(t, j)
                        && !AFTER_TABLE.contains(&a.as_str())
                    {
                        je_aliases.insert(a);
                    }
                }
            }
        }
    }
    if has_unqual_value || je_aliases.is_empty() {
        return BTreeSet::new();
    }
    // Exclude any alias also used on a non-json_each table or subquery.
    for i in 0..t.len() {
        let next = sig(t, i + 1);
        let after_as = word(t, next).as_deref() == Some("as");
        let is_je_close =
            matches!(t.get(i), Some(Tok::Punct(p)) if p == ")") && prev_open_is_json_each(t, i);
        if is_je_close {
            continue;
        }
        let alias_at = if after_as {
            next.and_then(|k| sig(t, k + 1))
        } else {
            next
        };
        let is_table_tok = match t.get(i) {
            Some(Tok::Punct(p)) if p == ")" => true,
            Some(Tok::Word(_) | Tok::Ident(_)) => {
                !is_punct(t, next, ".") && !is_punct(t, next, "(")
            }
            _ => false,
        };
        if is_table_tok
            && (after_as || matches!(t.get(i), Some(Tok::Punct(p)) if p == ")"))
            && let Some(a) = name_at(t, alias_at)
            && (after_as || !AFTER_TABLE.contains(&a.as_str()))
        {
            // Only exclude if it looks like a table/subquery alias (not a column AS alias)?
            // Actually excluding column AS aliases too is strictly conservative & safe.
            other_aliases.insert(a);
        }
    }
    // Actually check non-json_each FROM/JOIN aliases cleanly using AFTER_TABLE.
    let mut seen_je: BTreeSet<String> = BTreeSet::new();
    let mut bad: BTreeSet<String> = BTreeSet::new();
    for a in &je_aliases {
        if typed.contains(a) || other_aliases.contains(a) {
            bad.insert(a.clone());
        }
    }
    for i in 0..t.len() {
        if is_punct(t, prev_sig(t, i), ".") {
            continue;
        }
        let Some(alias) = name_at(t, Some(i)) else {
            continue;
        };
        if !je_aliases.contains(&alias) || bad.contains(&alias) {
            continue;
        }
        let Some(dot) = sig(t, i + 1).filter(|d| is_punct(t, Some(*d), ".")) else {
            continue;
        };
        let after = sig(t, dot + 1);
        if is_punct(t, after, "*") {
            bad.insert(alias);
            continue;
        }
        if name_at(t, after).as_deref() != Some("value") {
            continue;
        }
        let val_idx = after.unwrap_or(dot);
        // Must be directly inside `json_extract(<alias>.value, <path>)`.
        let before = prev_sig(t, i);
        let after_val = sig(t, val_idx + 1);
        let is_je_arg0 = is_punct(t, before, "(")
            && is_punct(t, after_val, ",")
            && before
                .and_then(|o| prev_sig(t, o))
                .and_then(|f| word(t, Some(f)))
                .as_deref()
                == Some("json_extract");
        if is_je_arg0 {
            seen_je.insert(alias);
        } else {
            bad.insert(alias);
        }
    }
    seen_je.difference(&bad).cloned().collect()
}

fn prev_open_is_json_each(t: &[Tok], close_idx: usize) -> bool {
    let mut depth = 0usize;
    for i in (0..=close_idx).rev() {
        match t.get(i) {
            Some(Tok::Punct(p)) if p == ")" => depth += 1,
            Some(Tok::Punct(p)) if p == "(" => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return prev_sig(t, i).and_then(|f| word(t, Some(f))).as_deref()
                        == Some("json_each");
                }
            }
            _ => {}
        }
    }
    false
}

/// Whether `t` is exactly `<alias>.value` for an alias in `jsonb_elem`.
fn is_jsonb_elem_value(t: &[Tok], jsonb_elem: &BTreeSet<String>) -> Option<String> {
    let mut s = t.iter().enumerate().filter(|(_, x)| **x != Tok::Space);
    let ((_, a), (_, d), (_, v), None) = (s.next()?, s.next()?, s.next()?, s.next()) else {
        return None;
    };
    let alias = match a {
        Tok::Word(w) | Tok::Ident(w) => w,
        _ => return None,
    };
    let la = alias.to_ascii_lowercase();
    if !jsonb_elem.contains(&la) {
        return None;
    }
    if !matches!(d, Tok::Punct(p) if p == ".") {
        return None;
    }
    let prop = match v {
        Tok::Word(w) | Tok::Ident(w) => w,
        _ => return None,
    };
    if !prop.eq_ignore_ascii_case("value") {
        return None;
    }
    Some(format!("{alias}.{prop}"))
}

/// Split a WHERE slice `t[start..end]` on top-level `AND` (outside parens and `CASE..END`).
/// Returns `None` if a top-level `OR` appears.
fn split_top_and(t: &[Tok], start: usize, end: usize) -> Option<Vec<(usize, usize)>> {
    let mut parts = Vec::new();
    let mut depth = 0usize;
    let mut case_depth = 0usize;
    let mut between = 0usize;
    let mut from = start;
    for i in start..end {
        match t.get(i) {
            Some(Tok::Punct(p)) if p == "(" => depth += 1,
            Some(Tok::Punct(p)) if p == ")" => depth = depth.saturating_sub(1),
            Some(Tok::Word(w)) if depth == 0 => {
                let lw = w.to_ascii_lowercase();
                match lw.as_str() {
                    "case" => case_depth += 1,
                    "end" => case_depth = case_depth.saturating_sub(1),
                    "or" if case_depth == 0 => return None,
                    "between" if case_depth == 0 => between += 1,
                    "and" if case_depth == 0 => {
                        if between > 0 {
                            between -= 1;
                        } else {
                            parts.push((from, i));
                            from = i + 1;
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
    parts.push((from, end));
    Some(parts)
}

/// Collect all table alias identifiers referenced as `<ident>.<col>` inside `t[start..end]`.
fn qual_aliases_in(t: &[Tok], start: usize, end: usize) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for i in start..end {
        if is_punct(t, prev_sig_from(t, i, start), ".") {
            continue;
        }
        if let Some(a) = name_at(t, Some(i))
            && let Some(dot) = sig_before(t, i + 1, end).filter(|d| is_punct(t, Some(*d), "."))
            && sig_before(t, dot + 1, end).is_some()
        {
            out.insert(a);
        }
    }
    out
}

/// Whether `t[start..end]` contains any unqualified column identifier
/// (allowing keywords, type names after `AS`, function calls followed by `(`,
/// literals, params, and explicitly qualified `<alias>.<col>` references).
fn has_unqual_col(t: &[Tok], start: usize, end: usize) -> bool {
    let mut prev_was_as = false;
    for i in start..end {
        match t.get(i) {
            Some(Tok::Space) => continue,
            Some(Tok::Word(w)) => {
                let lw = w.to_ascii_lowercase();
                let prev_is_dot = is_punct(t, prev_sig_from(t, i, start), ".");
                let next = sig_before(t, i + 1, end);
                let next_is_dot = is_punct(t, next, ".");
                let next_is_open = is_punct(t, next, "(");
                if !prev_was_as
                    && !prev_is_dot
                    && !next_is_dot
                    && !next_is_open
                    && !is_non_col_word(&lw)
                {
                    return true;
                }
                prev_was_as = lw == "as";
            }
            Some(Tok::Ident(_)) => {
                let prev_is_dot = is_punct(t, prev_sig_from(t, i, start), ".");
                let next = sig_before(t, i + 1, end);
                let next_is_dot = is_punct(t, next, ".");
                if !prev_was_as && !prev_is_dot && !next_is_dot {
                    return true;
                }
                prev_was_as = false;
            }
            _ => {
                prev_was_as = false;
            }
        }
    }
    false
}

/// Detect simple `EXISTS (SELECT 1 FROM <object_view> [AS] <a> WHERE <cond>)` subqueries
/// that probe by PK (`<a>._key = <lhs>`):
/// - `NOT EXISTS` where `<rest>` only references `<a>` -> InitPlan `= ANY(ARRAY(...))`
/// - `EXISTS` inside `OR` -> inline `(SELECT 1 ... LIMIT 1) IS NOT NULL`
fn plan_pk_subqueries(
    schema: &Schema,
    t: &[Tok],
) -> (BTreeMap<usize, AntiJoin>, BTreeSet<usize>, BTreeSet<usize>) {
    let mut anti_joins = BTreeMap::new();
    let mut pk_exists = BTreeSet::new();
    let mut skip_hoist = BTreeSet::new();
    let views: BTreeSet<String> = schema
        .object_types
        .keys()
        .map(|ty| format!("object_{ty}"))
        .collect();
    for i in 0..t.len() {
        if word(t, Some(i)).as_deref() != Some("exists") {
            continue;
        }
        let Some(open) = sig(t, i + 1).filter(|o| is_punct(t, Some(*o), "(")) else {
            continue;
        };
        let Ok(end_p) = close(t, open) else { continue };
        let Some(sel) = sig_before(t, open + 1, end_p) else {
            continue;
        };
        if word(t, Some(sel)).as_deref() != Some("select") {
            continue;
        }
        // Only handle `SELECT 1 FROM <object_view> [AS] <a> WHERE <cond>`.
        let Some(one) = sig_before(t, sel + 1, end_p) else {
            continue;
        };
        if !matches!(t.get(one), Some(Tok::Num(n)) if n == "1") {
            continue;
        }
        let Some(from_kw) = sig_before(t, one + 1, end_p) else {
            continue;
        };
        if word(t, Some(from_kw)).as_deref() != Some("from") {
            continue;
        }
        let Some(tbl_idx) = sig_before(t, from_kw + 1, end_p) else {
            continue;
        };
        let Some(view) = name_at(t, Some(tbl_idx)) else {
            continue;
        };
        if !views.contains(&view) {
            continue;
        }
        // Ensure no dot (schema-qual) or `(` (tvf).
        let after_tbl = sig_before(t, tbl_idx + 1, end_p);
        if is_punct(t, after_tbl, ".") || is_punct(t, after_tbl, "(") {
            continue;
        }
        let (alias, after_alias) = parse_optional_alias(t, tbl_idx + 1, end_p);
        let eff = alias.clone().unwrap_or_else(|| view.clone());
        let Some(where_kw) = sig_before(t, after_alias, end_p) else {
            continue;
        };
        if word(t, Some(where_kw)).as_deref() != Some("where") {
            continue;
        }
        // Reject GROUP BY, HAVING, UNION, INTERSECT, EXCEPT, ORDER, LIMIT, OFFSET at depth 0 inside subquery.
        let mut bad_clause = false;
        let mut depth = 0usize;
        for k in where_kw + 1..end_p {
            match t.get(k) {
                Some(Tok::Punct(p)) if p == "(" => depth += 1,
                Some(Tok::Punct(p)) if p == ")" => depth = depth.saturating_sub(1),
                Some(Tok::Word(w)) if depth == 0 => {
                    let lw = w.to_ascii_lowercase();
                    if matches!(
                        lw.as_str(),
                        "group"
                            | "having"
                            | "union"
                            | "intersect"
                            | "except"
                            | "order"
                            | "limit"
                            | "offset"
                    ) {
                        bad_clause = true;
                        break;
                    }
                }
                _ => {}
            }
        }
        if bad_clause {
            continue;
        }
        let Some(parts) = split_top_and(t, where_kw + 1, end_p) else {
            continue;
        };
        // Find a conjunctive `<a>._key = <lhs>` where `<lhs>` does not reference `<a>`.
        let mut pk_match: Option<(usize, usize, usize)> = None;
        for (pi, &(ps, pe)) in parts.iter().enumerate() {
            if let Some(a_idx) = sig_before(t, ps, pe)
                && name_at(t, Some(a_idx)).as_deref() == Some(eff.as_str())
                && let Some(dot) =
                    sig_before(t, a_idx + 1, pe).filter(|d| is_punct(t, Some(*d), "."))
                && let Some(col) = sig_before(t, dot + 1, pe)
                && name_at(t, Some(col)).as_deref() == Some("_key")
                && let Some(eq) = sig_before(t, col + 1, pe)
                && (is_punct(t, Some(eq), "=") || is_punct(t, Some(eq), "=="))
                && let Some(lhs_start) = sig_before(t, eq + 1, pe)
                && !qual_aliases_in(t, lhs_start, pe).contains(&eff)
            {
                // Avoid matching PK-pinned literals/params (already kept inline by plan_view_ctes).
                let is_simple_lit = matches!(
                    t.get(lhs_start),
                    Some(Tok::Param(_) | Tok::Str(_) | Tok::Num(_))
                ) && sig_before(t, lhs_start + 1, pe).is_none();
                if !is_simple_lit {
                    pk_match = Some((pi, lhs_start, pe));
                    break;
                }
            }
        }
        let Some((pk_pi, lhs_off, lhs_end)) = pk_match else {
            continue;
        };
        let prev = prev_sig(t, i);
        let is_not = word(t, prev).as_deref() == Some("not");
        let after_exists = sig(t, end_p + 1);
        if is_not {
            // Check every other predicate references NO outer alias (only `eff` if qualified).
            let rest: Vec<(usize, usize)> = parts
                .iter()
                .enumerate()
                .filter(|(pi, _)| *pi != pk_pi)
                .map(|(_, &span)| span)
                .collect();
            let rest_ok = rest.iter().all(|&(rs, re)| {
                let quals = qual_aliases_in(t, rs, re);
                quals.iter().all(|q| q == &eff)
            });
            // Also check no nested subquery inside rest.
            let no_nested = rest
                .iter()
                .all(|&(rs, re)| !(rs..re).any(|k| word(t, Some(k)).as_deref() == Some("select")));
            if rest_ok && no_nested && !has_unqual_col(t, lhs_off, lhs_end) {
                anti_joins.insert(
                    prev.unwrap_or(i),
                    AntiJoin {
                        end_paren: end_p,
                        lhs_off,
                        lhs_end,
                        view: view.clone(),
                        alias: alias.clone(),
                        rest,
                    },
                );
                skip_hoist.insert(tbl_idx);
            }
        } else if word(t, prev).as_deref() == Some("or")
            || word(t, after_exists).as_deref() == Some("or")
        {
            pk_exists.insert(i);
            skip_hoist.insert(tbl_idx);
        }
    }
    (anti_joins, pk_exists, skip_hoist)
}

/// The name, inner token offset, and argument tokens of a call that is the whole of `t`.
fn whole_call_off(t: &[Tok]) -> Option<(String, usize, &[Tok])> {
    let first = sig(t, 0)?;
    let open = sig(t, first + 1).filter(|o| is_punct(t, Some(*o), "("))?;
    let end = close(t, open).ok()?;
    let name = word(t, Some(first))?;
    (sig(t, end + 1).is_none() && !KEYWORDS.contains(&name.as_str()))
        .then(|| (name, open + 1, &t[open + 1..end]))
}

#[derive(Default)]
struct Clause {
    in_from: bool,
    expect_table: bool,
    cross: bool,
    join_on: bool,
}

/// Whether a token span `i..=end_idx` stands as a whole boolean condition.
fn is_boolean_pos(t: &[Tok], i: usize, end_idx: usize, cases: &[bool], and_between: bool) -> bool {
    let before = prev_sig(t, i);
    let after_ok = match word(t, before).as_deref() {
        Some("where" | "having" | "on" | "or") => true,
        Some("when") => cases.last() == Some(&true),
        Some("and") => !and_between,
        Some("not") => word(t, before.and_then(|b| prev_sig(t, b))).as_deref() != Some("is"),
        _ => false,
    };
    let next = sig(t, end_idx + 1);
    let end_ok =
        next.is_none() || word(t, next).is_some_and(|w| END_CONDITION.contains(&w.as_str()));
    after_ok && end_ok
}

impl Rewrite {
    /// The tokens of one depth; each parenthesis is a depth of its own.
    fn seq(&self, t: &[Tok], offset: usize) -> Result<String, SelectRefusal> {
        self.seq_with(t, offset, Clause::default())
    }

    fn seq_with(&self, t: &[Tok], offset: usize, mut st: Clause) -> Result<String, SelectRefusal> {
        let (mut out, mut operand, mut i) = (String::new(), false, 0);
        let mut prev = String::new();
        // Open CASEs of this depth (true when searched), BETWEENs awaiting
        // their AND, and whether the last AND was a BETWEEN's (R19).
        let (mut cases, mut between, mut and_between) = (Vec::<bool>::new(), 0usize, false);
        while let Some(tok) = t.get(i) {
            if !matches!(tok, Tok::Space | Tok::Word(_)) {
                prev.clear();
            }
            if st.expect_table && *tok != Tok::Space {
                i = self.table(t, i, offset, &mut out)?;
                st.expect_table = false;
                if std::mem::take(&mut st.join_on)
                    && !matches!(word(t, sig(t, i)).as_deref(), Some("on" | "using"))
                {
                    out.push_str(" ON TRUE");
                }
                operand = true;
                continue;
            }
            match tok {
                Tok::Space => out.push(' '),
                Tok::Str(s) => (operand, out) = (true, out + &literal(s)),
                Tok::Ident(s) => {
                    if is_punct(t, sig(t, i + 1), "(") {
                        return Err(denied("function", s));
                    }
                    (operand, out) = (true, out + &quoted(s));
                }
                Tok::Num(n) => {
                    let is_int = (!n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
                        || (n.starts_with("0x") || n.starts_with("0X"))
                            && n.len() > 2
                            && n[2..].bytes().all(|b| b.is_ascii_hexdigit());
                    if is_int && is_boolean_pos(t, i, i, &cases, and_between) {
                        let b = if is_zero_int_literal(n) {
                            "FALSE"
                        } else {
                            "TRUE"
                        };
                        (operand, out) = (true, out + b);
                    } else {
                        (operand, out) = (true, out + n);
                    }
                }
                Tok::Param(p) => {
                    let n = self
                        .slots
                        .get(p)
                        .ok_or_else(|| prepare("parameter is not bound"))?;
                    (operand, out) = (true, format!("{out}${n}"));
                }
                Tok::Punct(p) => {
                    operand = p == "(";
                    match p.as_str() {
                        "(" => {
                            let end = close(t, i)?;
                            out.push_str(&format!(
                                "({})",
                                self.seq(&t[i + 1..end], offset + i + 1)?
                            ));
                            i = end;
                        }
                        ")" => return Err(prepare("unbalanced parentheses")),
                        ";" => return Err(prepare("more than one statement")),
                        "," => {
                            st.expect_table = st.in_from;
                            out.push(',');
                        }
                        "==" => out.push('='),
                        _ => out.push_str(p),
                    }
                }
                Tok::Word(w) => {
                    let lw = w.to_ascii_lowercase();
                    let next = sig(t, i + 1);
                    if matches!(t.get(i + 1), Some(Tok::Str(_))) {
                        return Err(prepare(format!("the literal prefix {w} is not supported")));
                    }
                    if is_punct(t, next, "(") && is_punct(t, prev_sig(t, i), ".") {
                        return Err(denied("function", &lw));
                    }
                    if FORBIDDEN_KEYWORDS.contains(&lw.as_str()) {
                        return Err(denied("statement", &lw));
                    }
                    if !is_punct(t, prev_sig(t, i), ".") && NILADIC_FUNCTIONS.contains(&lw.as_str())
                    {
                        return Err(denied("function", &lw));
                    }
                    let not_like_expr = prev == "not"
                        && matches!(lw.as_str(), "like" | "glob")
                        && is_punct(t, next, "(")
                        && close(t, next.unwrap_or(i))
                            .is_ok_and(|end| split_args(&t[next.unwrap_or(i) + 1..end]).len() == 1);
                    let as_operator =
                        (operand && matches!(lw.as_str(), "like" | "glob")) || not_like_expr;
                    if is_punct(t, next, "(") && !KEYWORDS.contains(&lw.as_str()) && !as_operator {
                        let open = next.unwrap_or(i);
                        let end = close(t, open)?;
                        out.push_str(&self.call(&lw, &t[open + 1..end], offset + open + 1)?);
                        i = end + 1;
                        operand = true;
                        continue;
                    }
                    if lw == "cast" && is_punct(t, next, "(") {
                        let open = next.unwrap_or(i);
                        let end = close(t, open)?;
                        out.push_str(&self.cast(&t[open + 1..end], offset + open + 1)?);
                        (operand, i) = (true, end + 1);
                        continue;
                    }
                    if lw == "not"
                        && let Some(aj) = self.anti_joins.get(&(offset + i))
                    {
                        let lhs = self
                            .seq(&t[aj.lhs_off - offset..aj.lhs_end - offset], aj.lhs_off)?
                            .trim()
                            .to_string();
                        self.read.borrow_mut().insert(aj.view.clone());
                        let eff_alias = aj.alias.as_deref().unwrap_or(aj.view.as_str());
                        let from_clause = format!(
                            "{}.{} AS {eff_alias}",
                            self.schema,
                            quoted(&pg_ident(&aj.view))
                        );
                        let where_sql = if aj.rest.is_empty() {
                            String::new()
                        } else {
                            let preds = aj
                                .rest
                                .iter()
                                .map(|&(rs, re)| {
                                    self.seq(&t[rs - offset..re - offset], rs)
                                        .map(|s| s.trim().to_string())
                                })
                                .collect::<Result<Vec<_>, _>>()?;
                            format!(" WHERE {}", preds.join(" AND "))
                        };
                        out.push_str(&format!(
                            "NOT coalesce(({lhs}) = ANY(ARRAY(SELECT {eff_alias}._key FROM {from_clause}{where_sql})), FALSE)"
                        ));
                        (operand, i) = (true, aj.end_paren - offset + 1);
                        prev.clear();
                        continue;
                    }
                    if lw == "exists"
                        && self.pk_exists.contains(&(offset + i))
                        && let Some(open) = next.filter(|o| is_punct(t, Some(*o), "("))
                    {
                        let end = close(t, open)?;
                        let sub = self.seq(&t[open + 1..end], offset + open + 1)?;
                        out.push_str(&format!("(({} LIMIT 1) IS NOT NULL)", sub.trim()));
                        (operand, i) = (true, end + 1);
                        prev.clear();
                        continue;
                    }
                    if let Some((col, end)) = self.boolean_condition(t, i, &cases, and_between) {
                        out.push_str(&format!("({w}.{col} <> 0)"));
                        (operand, i) = (true, end + 1);
                        prev.clear();
                        continue;
                    }
                    match lw.as_str() {
                        "case" => cases.push(word(t, next).as_deref() == Some("when")),
                        "end" => {
                            cases.pop();
                        }
                        "between" => between += 1,
                        "and" => {
                            and_between = between > 0;
                            between = between.saturating_sub(1);
                        }
                        _ => {}
                    }
                    match lw.as_str() {
                        "select" => st = Clause::default(),
                        "from" => (st.in_from, st.expect_table) = (true, true),
                        "cross" | "natural" => st.cross = true,
                        "join" if st.in_from => {
                            st.expect_table = true;
                            st.join_on = !std::mem::take(&mut st.cross);
                        }
                        "like" => {
                            out.push_str("ILIKE");
                            (operand, i) = (false, i + 1);
                            prev.clear();
                            continue;
                        }
                        "not" if operand && word(t, next).as_deref() == Some("glob") => {
                            let glob_idx = next.unwrap_or(i);
                            let (rewritten, next_i) = rewrite_glob(t, sig(t, glob_idx + 1), true)?;
                            out.push_str(&rewritten);
                            (operand, i) = (true, next_i);
                            prev.clear();
                            continue;
                        }
                        "glob" if operand => {
                            let (rewritten, next_i) = rewrite_glob(t, next, false)?;
                            out.push_str(&rewritten);
                            (operand, i) = (true, next_i);
                            prev.clear();
                            continue;
                        }
                        "glob" | "regexp" | "match" => {
                            return Err(prepare(format!("{lw} has no PostgreSQL form")));
                        }
                        "is" if operand && !is_punct(t, prev_sig(t, i), ".") => {
                            let not = next.filter(|_| word(t, next).as_deref() == Some("not"));
                            let after = not.map_or(next, |n| sig(t, n + 1));
                            let after_word = word(t, after);
                            if after_word.as_deref() == Some("distinct") {
                                let from = after.and_then(|d| sig(t, d + 1));
                                if word(t, from).as_deref() == Some("from") {
                                    out.push_str(match not {
                                        Some(_) => "IS NOT DISTINCT FROM",
                                        None => "IS DISTINCT FROM",
                                    });
                                    (operand, i) = (false, from.unwrap_or(i) + 1);
                                    prev.clear();
                                    continue;
                                }
                            }
                            let plain = ["null", "true", "false", "distinct", "not"];
                            if !plain.contains(&after_word.as_deref().unwrap_or_default()) {
                                out.push_str(match not {
                                    Some(_) => "IS DISTINCT FROM",
                                    None => "IS NOT DISTINCT FROM",
                                });
                                (operand, i) = (false, not.unwrap_or(i) + 1);
                                prev.clear();
                                continue;
                            }
                        }
                        _ if END_FROM.contains(&lw.as_str()) => st.in_from = false,
                        _ => {}
                    }
                    out.push_str(w);
                    operand = !KEYWORDS.contains(&lw.as_str())
                        || matches!(lw.as_str(), "end" | "null")
                        || is_punct(t, prev_sig(t, i), ".");
                    prev = lw;
                    i += 1;
                    continue;
                }
            }
            i += 1;
        }
        Ok(out)
    }

    /// One table of a FROM clause, its alias, and what follows (R17).
    fn table(
        &self,
        t: &[Tok],
        i: usize,
        offset: usize,
        out: &mut String,
    ) -> Result<usize, SelectRefusal> {
        let mut func = None;
        let mut hoisted_view: Option<String> = None;
        let mut i = match &t[i] {
            Tok::Punct(p) if p == "(" => {
                let end = close(t, i)?;
                let inner = &t[i + 1..end];
                let first = sig(inner, 0).ok_or_else(|| prepare("a table is expected"))?;
                let body = if word(inner, Some(first)).as_deref() == Some("select") {
                    self.seq(inner, offset + i + 1)?
                } else {
                    self.seq_with(
                        inner,
                        offset + i + 1,
                        Clause {
                            in_from: true,
                            expect_table: true,
                            cross: false,
                            join_on: false,
                        },
                    )?
                };
                out.push_str(&format!("({body})"));
                end + 1
            }
            Tok::Word(_) | Tok::Ident(_) => {
                let (is_word, name) = match &t[i] {
                    Tok::Ident(s) => (false, s.clone()),
                    _ => (true, word(t, Some(i)).unwrap_or_default()),
                };
                if is_word && FORBIDDEN_KEYWORDS.contains(&name.as_str()) {
                    return Err(denied("statement", &name));
                }
                let next = sig(t, i + 1);
                if is_punct(t, next, ".") {
                    return Err(denied("read", &name));
                }
                if is_punct(t, next, "(") {
                    if !is_word || name != "json_each" {
                        return Err(denied("function", &name));
                    }
                    let open = next.unwrap_or(i);
                    let end = close(t, open)?;
                    func = Some((open + 1, end));
                    end + 1
                } else {
                    if !self.views.contains(&name) {
                        return Err(denied("read", &name));
                    }
                    self.read.borrow_mut().insert(name.clone());
                    if let Some(cte_name) = self.hoisted.get(&(offset + i)) {
                        out.push_str(&quoted(cte_name));
                        hoisted_view = Some(name);
                    } else {
                        out.push_str(&format!("{}.{}", self.schema, quoted(&pg_ident(&name))));
                    }
                    i + 1
                }
            }
            _ => return Err(prepare("a table is expected")),
        };
        let mut j = sig(t, i);
        let has_as = word(t, j).as_deref() == Some("as");
        if has_as {
            j = sig(t, j.unwrap_or(i) + 1);
        }
        let alias = match j.and_then(|j| t.get(j)) {
            Some(Tok::Word(w))
                if has_as || !AFTER_TABLE.contains(&w.to_ascii_lowercase().as_str()) =>
            {
                Some(w.clone())
            }
            Some(Tok::Ident(s)) => Some(quoted(s)),
            _ if has_as => return Err(prepare("an alias is expected after AS")),
            _ => None,
        };
        let eff_name = j
            .and_then(|j| name_at(t, Some(j)))
            .filter(|_| alias.is_some());
        let keyed = eff_name.as_deref().is_some_and(|a| self.keyed.contains(a));
        let typed = eff_name.as_deref().is_some_and(|a| self.typed.contains(a));
        let jsonb_only = !typed
            && eff_name
                .as_deref()
                .is_some_and(|a| self.jsonb_elem.contains(a));
        if let Some((open_inner, end)) = func {
            let inner = &t[open_inner..end];
            let call_offset = offset + open_inner;
            let as_jsonb = typed || jsonb_only;
            let call = self.json_each_call(inner, call_offset, as_jsonb)?;
            let a = alias.as_deref().unwrap_or("json_each");
            if typed {
                let type_expr = format!(
                    "CASE jsonb_typeof({a}.elem) WHEN 'string' THEN 'text' WHEN 'boolean' THEN CASE WHEN {a}.elem = CAST('true' AS jsonb) THEN 'true' ELSE 'false' END WHEN 'number' THEN CASE WHEN ({a}.elem #>> '{{}}') ~ '^-?[0-9]+$' THEN 'integer' ELSE 'real' END ELSE jsonb_typeof({a}.elem) END"
                );
                if keyed {
                    out.push_str(&format!(
                        "LATERAL (SELECT ({a}.elem #>> '{{}}') COLLATE \"C\" AS value, {a}.ordinality - 1 AS key, {type_expr} AS type FROM {call} WITH ORDINALITY AS {a}(elem, ordinality)) AS {a}"
                    ));
                } else {
                    out.push_str(&format!(
                        "LATERAL (SELECT ({a}.elem #>> '{{}}') COLLATE \"C\" AS value, {type_expr} AS type FROM {call} AS {a}(elem)) AS {a}"
                    ));
                }
            } else if jsonb_only {
                if keyed {
                    out.push_str(&format!(
                        "LATERAL (SELECT {a}.value, {a}.ordinality - 1 AS key FROM {call} WITH ORDINALITY AS {a}(value, ordinality)) AS {a}"
                    ));
                } else {
                    out.push_str(&format!("{call} AS {a}(value)"));
                }
            } else if keyed {
                out.push_str(&format!(
                    "LATERAL (SELECT {a}.value COLLATE \"C\" AS value, {a}.ordinality - 1 AS key FROM {call} WITH ORDINALITY AS {a}(value, ordinality)) AS {a}"
                ));
            } else {
                out.push_str(&format!(
                    "LATERAL (SELECT {a}.value COLLATE \"C\" AS value FROM {call} AS {a}(value)) AS {a}"
                ));
            }
            if alias.is_some()
                && let Some(j) = j
            {
                i = j + 1;
            }
        } else {
            if let (Some(a), Some(j)) = (&alias, j) {
                out.push_str(&format!(" AS {a}"));
                i = j + 1;
            } else if let Some(view_name) = hoisted_view {
                out.push_str(&format!(" AS {}", quoted(&pg_ident(&view_name))));
            }
        }
        Ok(i)
    }

    /// `CAST(x AS type)` with SQLite's type names (R19).
    fn cast(&self, inner: &[Tok], offset: usize) -> Result<String, SelectRefusal> {
        let at = (0..inner.len())
            .rev()
            .find(|k| word(inner, Some(*k)).as_deref() == Some("as"))
            .ok_or_else(|| prepare("CAST needs AS"))?;
        let ty: Vec<String> = inner[at + 1..]
            .iter()
            .filter_map(|x| match x {
                Tok::Word(w) => Some(w.to_ascii_lowercase()),
                _ => None,
            })
            .collect();
        let ty = match ty.join(" ").as_str() {
            "integer" | "int" | "bigint" => "bigint",
            "real" | "float" | "double" | "double precision" => "double precision",
            "text" | "varchar" => "text",
            "numeric" | "decimal" => "numeric",
            "blob" => "bytea",
            other => return Err(prepare(format!("CAST to {other} is not supported"))),
        };
        Ok(format!(
            "CAST({} AS {ty})",
            self.seq(&inner[..at], offset)?.trim()
        ))
    }

    /// Whether `t` is `<alias>.<prop>` where `<alias>.<prop>` is a `jsonb` view column.
    fn is_jsonb_col_expr(&self, t: &[Tok]) -> bool {
        let mut s = t.iter().filter(|x| **x != Tok::Space);
        match (s.next(), s.next(), s.next(), s.next()) {
            (
                Some(Tok::Word(a) | Tok::Ident(a)),
                Some(Tok::Punct(d)),
                Some(Tok::Word(c) | Tok::Ident(c)),
                None,
            ) if d == "." => self
                .jsonb
                .get(&a.to_ascii_lowercase())
                .is_some_and(|cols| cols.contains(&c.to_ascii_lowercase())),
            _ => false,
        }
    }

    /// Whether `t` (possibly wrapped in parens, `coalesce`, `ifnull`, `iif`, or a `SELECT`)
    /// is likely to produce PostgreSQL `jsonb` (from an `array`, `struct`, or `ref` column).
    fn expr_is_jsonb(&self, t: &[Tok]) -> bool {
        let first = match sig(t, 0) {
            Some(f) => f,
            None => return false,
        };
        let last = match prev_sig(t, t.len()) {
            Some(l) => l,
            None => return false,
        };
        let trimmed = &t[first..=last];
        if is_punct(trimmed, Some(0), "(") && close(trimmed, 0).ok() == Some(trimmed.len() - 1) {
            return self.expr_is_jsonb(&trimmed[1..trimmed.len() - 1]);
        }
        if self.is_jsonb_col_expr(trimmed) {
            return true;
        }
        // Check unambiguous `<alias>.<jsonb_prop>` (handles derived subqueries like `t.write_paths`).
        let mut s = trimmed.iter().filter(|x| **x != Tok::Space);
        if let (
            Some(Tok::Word(_) | Tok::Ident(_)),
            Some(Tok::Punct(d)),
            Some(Tok::Word(c) | Tok::Ident(c)),
            None,
        ) = (s.next(), s.next(), s.next(), s.next())
            && d == "."
            && self.jsonb_props.contains(&c.to_ascii_lowercase())
        {
            return true;
        }
        if let Some((name, _, inner)) = whole_call_off(trimmed) {
            let parts = split_args(inner);
            if name == "iif" && parts.len() >= 3 {
                return parts.chunks(2).any(|pair| match pair {
                    [_, v] => self.expr_is_jsonb(v),
                    [e] => self.expr_is_jsonb(e),
                    _ => false,
                });
            }
            if matches!(name.as_str(), "coalesce" | "ifnull") {
                return parts.iter().any(|p| self.expr_is_jsonb(p));
            }
        }
        if word(trimmed, Some(0)).as_deref() == Some("select") {
            // Find the single projected expression before FROM.
            let mut depth = 0usize;
            let mut from_idx = trimmed.len();
            for (k, tok) in trimmed.iter().enumerate().skip(1) {
                match tok {
                    Tok::Punct(p) if p == "(" => depth += 1,
                    Tok::Punct(p) if p == ")" => depth = depth.saturating_sub(1),
                    Tok::Word(w) if depth == 0 && w.eq_ignore_ascii_case("from") => {
                        from_idx = k;
                        break;
                    }
                    _ => {}
                }
            }
            let proj = &trimmed[1..from_idx];
            if split_args(proj).len() == 1 {
                return self.expr_is_jsonb(proj);
            }
        }
        false
    }

    fn is_null_literal(t: &[Tok]) -> bool {
        let mut s = t.iter().filter(|x| **x != Tok::Space);
        matches!((s.next(), s.next()), (Some(Tok::Word(w)), None) if w.eq_ignore_ascii_case("null"))
    }

    /// `json_each(x[, path])`: the elements of a JSON array as `jsonb` or `text`.
    fn json_each_call(
        &self,
        inner: &[Tok],
        offset: usize,
        as_jsonb: bool,
    ) -> Result<String, SelectRefusal> {
        let raw = split_args_off(inner);
        let x = match raw.as_slice() {
            [(xo, arg)] => {
                // Fast path: unwrap `coalesce(<jsonb_col>, '[]')` / `ifnull(<jsonb_col>, '[]')`
                // and skip redundant `CAST(... AS jsonb)` when `<jsonb_col>` is already `jsonb`.
                if let Some((n, inner_off, call_inner)) = whole_call_off(arg)
                    && matches!(n.as_str(), "coalesce" | "ifnull")
                    && let [(c0o, c0), (_, c1)] = split_args_off(call_inner).as_slice()
                    && only_literal(c1) == Some("[]")
                    && self.is_jsonb_col_expr(c0)
                {
                    self.seq(c0, offset + xo + inner_off + c0o)?
                        .trim()
                        .to_string()
                } else if self.is_jsonb_col_expr(arg) {
                    self.seq(arg, offset + xo)?.trim().to_string()
                } else {
                    format!("CAST({} AS jsonb)", self.seq(arg, offset + xo)?.trim())
                }
            }
            [(xo, arg), (_, p)] => {
                let src = if self.is_jsonb_col_expr(arg) {
                    self.seq(arg, offset + xo)?.trim().to_string()
                } else {
                    format!("CAST({} AS jsonb)", self.seq(arg, offset + xo)?.trim())
                };
                format!("({src} #> {})", json_path(p)?)
            }
            _ => return Err(prepare("json_each takes one or two arguments")),
        };
        let fn_name = if as_jsonb {
            "jsonb_array_elements"
        } else {
            "jsonb_array_elements_text"
        };
        // Omitting ELSE '[]'::jsonb returns NULL when not an array; jsonb_array_elements*(NULL)
        // yields 0 rows identically in FROM, INNER JOIN, LEFT JOIN, and scalar aggregates.
        Ok(format!(
            "{fn_name}(CASE WHEN jsonb_typeof({x}) = 'array' THEN {x} END)"
        ))
    }

    /// `<alias>.<column>` at `i` standing as a whole condition (after
    /// `WHERE`, `ON`, `HAVING`, a searched `CASE`'s `WHEN`, an `AND` not of
    /// `BETWEEN`, `OR`, a `NOT` not of `IS NOT`; before `THEN`, `AND`, `OR`,
    /// `END` or the end of its clause) whose column is a property of base
    /// `boolean`: the column as written and the index of its token (R19).
    fn boolean_condition(
        &self,
        t: &[Tok],
        i: usize,
        cases: &[bool],
        and_between: bool,
    ) -> Option<(String, usize)> {
        let alias = word(t, Some(i))?;
        let dot = sig(t, i + 1).filter(|d| is_punct(t, Some(*d), "."))?;
        let col = sig(t, dot + 1)?;
        let Some(Tok::Word(written)) = t.get(col) else {
            return None;
        };
        let name = written.to_ascii_lowercase();
        if is_punct(t, sig(t, col + 1), ".") || is_punct(t, sig(t, col + 1), "(") {
            return None;
        }
        if !self.boolean.get(&alias).is_some_and(|c| c.contains(&name)) {
            return None;
        }
        is_boolean_pos(t, i, col, cases, and_between).then(|| (written.clone(), col))
    }

    /// The argument of `sum`, `avg` or `total` when it is a `json_extract`,
    /// or a `coalesce` or `ifnull` with a `json_extract` among its
    /// arguments: each such `json_extract` as `numeric` (R18).
    fn numeric(&self, arg: &[Tok], offset: usize) -> Result<Option<String>, SelectRefusal> {
        let extract = |a: &[Tok], a_off: usize| -> Result<Option<String>, SelectRefusal> {
            match whole_call_off(a) {
                Some((n, inner_off, inner)) if n == "json_extract" => {
                    match split_args_off(inner).as_slice() {
                        [(xo, x), (_, p)] => {
                            let target = if let Some(av) = is_jsonb_elem_value(x, &self.jsonb_elem)
                            {
                                av
                            } else {
                                format!(
                                    "CAST({} AS jsonb)",
                                    self.seq(x, a_off + inner_off + xo)?.trim()
                                )
                            };
                            Ok(Some(format!(
                                "CAST({target} #>> {} AS numeric)",
                                json_path(p)?
                            )))
                        }
                        _ => Ok(None),
                    }
                }
                _ => Ok(None),
            }
        };
        if let Some(x) = extract(arg, offset)? {
            return Ok(Some(x));
        }
        let Some((n, inner_off, inner)) = whole_call_off(arg) else {
            return Ok(None);
        };
        let parts = split_args_off(inner);
        if !(n == "coalesce" || (n == "ifnull" && parts.len() == 2)) {
            return Ok(None);
        }
        let mut fired = false;
        let mut out = Vec::new();
        for (po, p) in parts {
            let p_off = offset + inner_off + po;
            match extract(p, p_off)? {
                Some(x) => {
                    fired = true;
                    out.push(x);
                }
                None => out.push(self.seq(p, p_off)?.trim().to_string()),
            }
        }
        Ok(fired.then(|| format!("coalesce({})", out.join(", "))))
    }

    /// A call of a function of `SQL_FUNCTIONS` (R18).
    fn call(&self, name: &str, inner: &[Tok], offset: usize) -> Result<String, SelectRefusal> {
        if !SQL_FUNCTIONS.contains(&name) {
            return Err(denied("function", name));
        }
        let raw_off = split_args_off(inner);
        let raw: Vec<&[Tok]> = raw_off.iter().map(|(_, s)| *s).collect();
        if name == "instr"
            && let [(ho, haystack), (_, needle)] = raw_off.as_slice()
            && is_char_zero(needle)
        {
            // PostgreSQL text and jsonb cannot contain NUL bytes, so instr(x, char(0))
            // is NULL when x is NULL and 0 for every other representable value.
            let x = self.seq(haystack, offset + ho)?.trim().to_string();
            return Ok(format!("CASE WHEN ({x}) IS NULL THEN NULL ELSE 0 END"));
        }
        if name == "length"
            && let [(ao, arg)] = raw_off.as_slice()
            && let Some((eo, expr)) = cast_blob_expr(arg)
        {
            // SQLite length(CAST(x AS BLOB)) measures UTF-8 byte length; PG bytea::text
            // emits hex escapes, so convert text to UTF-8 bytes with convert_to instead.
            let x = self.seq(expr, offset + ao + eo)?.trim().to_string();
            return Ok(format!(
                "octet_length(convert_to(CAST({x} AS text), 'UTF8'))"
            ));
        }
        if let ("sum" | "avg" | "total", [(ao, arg)]) = (name, raw_off.as_slice())
            && let Some(x) = self.numeric(arg, offset + ao)?
        {
            return Ok(match name {
                "total" => format!("CAST(coalesce(sum({x}), 0) AS double precision)"),
                _ => format!("{name}({x})"),
            });
        }
        let args = raw_off
            .iter()
            .map(|(ao, a)| self.seq(a, offset + ao).map(|s| s.trim().to_string()))
            .collect::<Result<Vec<_>, _>>()?;
        let a = |k: usize| args.get(k).map(String::as_str).unwrap_or_default();
        let all = args.join(", ");
        Ok(match (name, args.len()) {
            ("json_extract", 2) => {
                if let Some(av) = is_jsonb_elem_value(raw[0], &self.jsonb_elem) {
                    format!("({av} #>> {})", json_path(raw[1])?)
                } else {
                    format!("(CAST({} AS jsonb) #>> {})", a(0), json_path(raw[1])?)
                }
            }
            ("iif", n) if n >= 2 => {
                let mut has_jsonb = false;
                let mut has_non_jsonb = false;
                for pair in raw.chunks(2) {
                    let val = match pair {
                        [_, v] => v,
                        [e] => e,
                        _ => continue,
                    };
                    if Self::is_null_literal(val) {
                        continue;
                    }
                    if self.expr_is_jsonb(val) {
                        has_jsonb = true;
                    } else {
                        has_non_jsonb = true;
                    }
                }
                let coerce_to_text = has_jsonb && has_non_jsonb;
                let mut case = String::from("CASE");
                for (raw_pair, pair) in raw.chunks(2).zip(args.chunks(2)) {
                    match (raw_pair, pair) {
                        ([_, rv], [c, v]) => {
                            if coerce_to_text && self.expr_is_jsonb(rv) {
                                case.push_str(&format!(" WHEN {c} THEN CAST({v} AS text)"));
                            } else {
                                case.push_str(&format!(" WHEN {c} THEN {v}"));
                            }
                        }
                        ([re], [e]) => {
                            if coerce_to_text && self.expr_is_jsonb(re) {
                                case.push_str(&format!(" ELSE CAST({e} AS text)"));
                            } else {
                                case.push_str(&format!(" ELSE {e}"));
                            }
                        }
                        _ => {}
                    }
                }
                format!("{case} END")
            }
            ("ifnull", 2) => format!("coalesce({all})"),
            ("printf" | "format", n) if n >= 1 => printf(raw[0], &args[1..])?,
            ("substr" | "substring", 2 | 3) => {
                format!("substr(CAST({} AS text), {})", a(0), args[1..].join(", "))
            }
            ("length", 1) => format!("length(CAST({} AS text))", a(0)),
            ("instr", 2) => format!("strpos(CAST({} AS text), CAST({} AS text))", a(0), a(1)),
            ("char", n) if n >= 1 => {
                if raw.iter().any(|arg| is_single_zero_num(arg)) {
                    return Err(prepare("char(0) has no PostgreSQL form"));
                }
                let chars: Vec<String> = args.iter().map(|x| format!("chr({x})")).collect();
                format!("concat({})", chars.join(", "))
            }
            ("unicode", 1) => format!("ascii({})", a(0)),
            ("like", 2) => format!("({} ILIKE {})", a(1), a(0)),
            ("like", 3) => format!("({} ILIKE {} ESCAPE {})", a(1), a(0), a(2)),
            ("max", n) if n >= 2 => format!("greatest({all})"),
            ("min", n) if n >= 2 => format!("least({all})"),
            ("total", 1) => format!("CAST(coalesce(sum({}), 0) AS double precision)", a(0)),
            ("group_concat", 1 | 2) => {
                let (distinct, x) = match a(0).get(..9) {
                    Some(d) if d.eq_ignore_ascii_case("distinct ") => ("DISTINCT ", &a(0)[9..]),
                    _ => ("", a(0)),
                };
                let sep = if args.len() == 2 { a(1) } else { "','" };
                format!("string_agg({distinct}CAST({x} AS text), {sep})")
            }
            ("round", 2) => format!("round(CAST({} AS numeric), {})", a(0), a(1)),
            ("ont_day" | "ont_minutes", _) => format!("{}.{name}({all})", self.schema),
            ("json_extract" | "glob" | "typeof", _) => {
                return Err(prepare(format!(
                    "{name} with {} arguments has no PostgreSQL form",
                    args.len()
                )));
            }
            _ => format!("{name}({all})"),
        })
    }
}

/// Rewrite one SELECT of SQLite's dialect over the views of `schema` into
/// PostgreSQL's over the schema `pg_schema` (R15, R16): `:name` becomes `$n` in
/// the order of `param_order` (`now` last when it is not listed), counting
/// only the names the text uses.
pub fn translate_select(
    schema: &Schema,
    pg_schema: &str,
    sql: &str,
    param_order: &[String],
) -> Result<TranslatedSql, SelectRefusal> {
    translate_select_views(schema, pg_schema, sql, param_order).map(|(t, _)| t)
}

/// [`translate_select`] with the names of the views (`object_<type>`,
/// `link_<link>`) its FROM clauses read (`specs/ont/store-pg.md` R26).
pub fn translate_select_views(
    schema: &Schema,
    pg_schema: &str,
    sql: &str,
    param_order: &[String],
) -> Result<(TranslatedSql, BTreeSet<String>), SelectRefusal> {
    if !valid_name(pg_schema) {
        return Err(prepare("invalid PostgreSQL schema name"));
    }
    if sql.len() > MAX_SQL_BYTES {
        return Err(prepare(format!("SQL text exceeds {MAX_SQL_BYTES} bytes")));
    }
    let mut t = tokenize(sql)?;
    if let Some(p) = t.iter().position(|x| *x == Tok::Punct(";".into())) {
        if sig(&t, p + 1).is_some() {
            return Err(prepare("more than one statement"));
        }
        t.truncate(p);
    }
    match sig(&t, 0) {
        Some(j) if word(&t, Some(j)).as_deref() == Some("select") => {}
        Some(j) => {
            let first = word(&t, Some(j)).unwrap_or_else(|| "?".to_string());
            return Err(denied("statement", &first));
        }
        None => return Err(prepare("empty text")),
    }
    check_parens(&t)?;
    let used: BTreeSet<&str> = t
        .iter()
        .filter_map(|x| match x {
            Tok::Param(p) => Some(p.as_str()),
            _ => None,
        })
        .collect();
    if let Some(u) = used
        .iter()
        .find(|u| **u != "now" && !param_order.iter().any(|p| p == *u))
    {
        return Err(prepare(format!("parameter :{u} is not declared")));
    }
    let mut params: Vec<String> = Vec::new();
    for p in param_order.iter().map(String::as_str).chain(["now"]) {
        if used.contains(p) && !params.iter().any(|x| x == p) {
            params.push(p.to_string());
        }
    }
    let views = schema
        .object_types
        .keys()
        .map(|t| format!("object_{t}"))
        .chain(schema.link_types.keys().map(|l| format!("link_{l}")))
        .collect();
    let (anti_joins, pk_exists, skip_hoist) = plan_pk_subqueries(schema, &t);
    let cte_plan = plan_view_ctes(schema, &t, &skip_hoist);
    let typed = typed_names(&t);
    let jsonb_elem = jsonb_only_aliases(&t, &typed);
    let schema_q = quoted(pg_schema);
    let rewrite = Rewrite {
        schema: schema_q.clone(),
        views,
        slots: params
            .iter()
            .enumerate()
            .map(|(i, p)| (p.clone(), i + 1))
            .collect(),
        read: RefCell::new(BTreeSet::new()),
        boolean: boolean_columns(schema, &t),
        jsonb: jsonb_columns(schema, &t),
        jsonb_props: unambiguous_jsonb_props(schema),
        keyed: keyed_names(&t),
        typed,
        jsonb_elem,
        hoisted: cte_plan.sites,
        anti_joins,
        pk_exists,
    };
    let body = rewrite.seq(&t, 0)?.trim().to_string();
    let sql = if cte_plan.ctes.is_empty() {
        body
    } else {
        let defs: Vec<String> = cte_plan
            .ctes
            .iter()
            .map(|cte| {
                let col_list = cte
                    .cols
                    .iter()
                    .map(|c| quoted(c))
                    .collect::<Vec<_>>()
                    .join(", ");
                let where_sql = match &cte.filter {
                    None => String::new(),
                    Some((col, vals)) if vals.len() == 1 => {
                        format!(" WHERE {} = {}", quoted(col), literal(&vals[0]))
                    }
                    Some((col, vals)) => {
                        let list = vals
                            .iter()
                            .map(|v| literal(v))
                            .collect::<Vec<_>>()
                            .join(", ");
                        format!(" WHERE {} IN ({list})", quoted(col))
                    }
                };
                format!(
                    "{} AS MATERIALIZED (SELECT {col_list} FROM {schema_q}.{}{where_sql})",
                    quoted(&cte.name),
                    quoted(&pg_ident(&cte.view))
                )
            })
            .collect();
        format!("WITH {} {body}", defs.join(", "))
    };
    Ok((TranslatedSql { sql, params }, rewrite.read.into_inner()))
}
