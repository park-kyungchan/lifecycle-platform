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

/// If `t` is exactly `CAST(expr AS BLOB)`, return the token slice for `expr`.
fn cast_blob_expr(t: &[Tok]) -> Option<&[Tok]> {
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
        (Some(Tok::Word(w)), None) if w.eq_ignore_ascii_case("blob") => Some(&inner[..at]),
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
/// The arguments of a call: the tokens between commas at depth 0.
fn split_args(t: &[Tok]) -> Vec<&[Tok]> {
    if sig(t, 0).is_none() {
        return Vec::new();
    }
    let (mut args, mut depth, mut from) = (Vec::new(), 0i32, 0);
    for (i, x) in t.iter().enumerate() {
        match x {
            Tok::Punct(p) if p == "(" => depth += 1,
            Tok::Punct(p) if p == ")" => depth -= 1,
            Tok::Punct(p) if p == "," && depth == 0 => {
                args.push(&t[from..i]);
                from = i + 1;
            }
            _ => {}
        }
    }
    args.push(&t[from..]);
    args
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
    /// The names whose `.key` the text names (R17).
    keyed: BTreeSet<String>,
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

/// The names whose `.key` the text names (`<name>.key`), lowercased (R17).
fn keyed_names(t: &[Tok]) -> BTreeSet<String> {
    (0..t.len())
        .filter(|k| !is_punct(t, prev_sig(t, *k), "."))
        .filter(|k| is_punct(t, sig(t, k + 1), "."))
        .filter(|k| {
            let dot = sig(t, k + 1).unwrap_or(*k);
            name_at(t, sig(t, dot + 1)).as_deref() == Some("key")
        })
        .filter_map(|k| name_at(t, Some(k)))
        .collect()
}

/// The name and the argument tokens of a call that is the whole of `t`.
fn whole_call(t: &[Tok]) -> Option<(String, &[Tok])> {
    let first = sig(t, 0)?;
    let open = sig(t, first + 1).filter(|o| is_punct(t, Some(*o), "("))?;
    let end = close(t, open).ok()?;
    let name = word(t, Some(first))?;
    (sig(t, end + 1).is_none() && !KEYWORDS.contains(&name.as_str()))
        .then(|| (name, &t[open + 1..end]))
}

#[derive(Default)]
struct Clause {
    in_from: bool,
    expect_table: bool,
    cross: bool,
    join_on: bool,
}

impl Rewrite {
    /// The tokens of one depth; each parenthesis is a depth of its own.
    fn seq(&self, t: &[Tok]) -> Result<String, SelectRefusal> {
        self.seq_with(t, Clause::default())
    }

    fn seq_with(&self, t: &[Tok], mut st: Clause) -> Result<String, SelectRefusal> {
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
                i = self.table(t, i, &mut out)?;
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
                Tok::Num(n) => (operand, out) = (true, out + n),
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
                            out.push_str(&format!("({})", self.seq(&t[i + 1..end])?));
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
                        out.push_str(&self.call(&lw, &t[open + 1..end])?);
                        i = end + 1;
                        operand = true;
                        continue;
                    }
                    if lw == "cast" && is_punct(t, next, "(") {
                        let open = next.unwrap_or(i);
                        let end = close(t, open)?;
                        out.push_str(&self.cast(&t[open + 1..end])?);
                        (operand, i) = (true, end + 1);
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
    fn table(&self, t: &[Tok], i: usize, out: &mut String) -> Result<usize, SelectRefusal> {
        let mut func = None;
        let mut i = match &t[i] {
            Tok::Punct(p) if p == "(" => {
                let end = close(t, i)?;
                let inner = &t[i + 1..end];
                let first = sig(inner, 0).ok_or_else(|| prepare("a table is expected"))?;
                let body = if word(inner, Some(first)).as_deref() == Some("select") {
                    self.seq(inner)?
                } else {
                    self.seq_with(
                        inner,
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
                    func = Some(self.json_each(&t[open + 1..end])?);
                    end + 1
                } else {
                    if !self.views.contains(&name) {
                        return Err(denied("read", &name));
                    }
                    self.read.borrow_mut().insert(name.clone());
                    out.push_str(&format!("{}.{}", self.schema, quoted(&pg_ident(&name))));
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
        let keyed = j
            .and_then(|j| name_at(t, Some(j)))
            .filter(|_| alias.is_some())
            .is_some_and(|a| self.keyed.contains(&a));
        match (&func, &alias) {
            // SQLite's key of an array element is its 0-based index (R17).
            (Some(call), Some(a)) if keyed => out.push_str(&format!(
                "LATERAL (SELECT {a}.value, {a}.ordinality - 1 AS key FROM {call} WITH ORDINALITY AS {a}(value, ordinality))"
            )),
            (Some(call), _) => out.push_str(call),
            (None, _) => {}
        }
        if let (Some(a), Some(j)) = (&alias, j) {
            out.push_str(&format!(" AS {a}"));
            i = j + 1;
        }
        if func.is_some() && !keyed {
            out.push_str(if alias.is_some() {
                "(value)"
            } else {
                " AS json_each(value)"
            });
        }
        Ok(i)
    }

    /// `CAST(x AS type)` with SQLite's type names (R19).
    fn cast(&self, inner: &[Tok]) -> Result<String, SelectRefusal> {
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
        Ok(format!("CAST({} AS {ty})", self.seq(&inner[..at])?.trim()))
    }

    /// `json_each(x[, path])`: the elements of a JSON array as text.
    fn json_each(&self, inner: &[Tok]) -> Result<String, SelectRefusal> {
        let raw = split_args(inner);
        let x = match raw.as_slice() {
            [x] => format!("CAST({} AS jsonb)", self.seq(x)?.trim()),
            [x, p] => format!(
                "(CAST({} AS jsonb) #> {})",
                self.seq(x)?.trim(),
                json_path(p)?
            ),
            _ => return Err(prepare("json_each takes one or two arguments")),
        };
        Ok(format!(
            "jsonb_array_elements_text(CASE WHEN jsonb_typeof({x}) = 'array' THEN {x} ELSE CAST('[]' AS jsonb) END)"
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
        let before = prev_sig(t, i);
        let after_ok = match word(t, before).as_deref() {
            Some("where" | "having" | "on" | "or") => true,
            Some("when") => cases.last() == Some(&true),
            Some("and") => !and_between,
            Some("not") => word(t, before.and_then(|b| prev_sig(t, b))).as_deref() != Some("is"),
            _ => false,
        };
        let next = sig(t, col + 1);
        let end_ok =
            next.is_none() || word(t, next).is_some_and(|w| END_CONDITION.contains(&w.as_str()));
        (after_ok && end_ok).then(|| (written.clone(), col))
    }

    /// The argument of `sum`, `avg` or `total` when it is a `json_extract`,
    /// or a `coalesce` or `ifnull` with a `json_extract` among its
    /// arguments: each such `json_extract` as `numeric` (R18).
    fn numeric(&self, arg: &[Tok]) -> Result<Option<String>, SelectRefusal> {
        let extract = |a: &[Tok]| -> Result<Option<String>, SelectRefusal> {
            match whole_call(a) {
                Some((n, inner)) if n == "json_extract" => match split_args(inner).as_slice() {
                    [x, p] => Ok(Some(format!(
                        "CAST(CAST({} AS jsonb) #>> {} AS numeric)",
                        self.seq(x)?.trim(),
                        json_path(p)?
                    ))),
                    _ => Ok(None),
                },
                _ => Ok(None),
            }
        };
        if let Some(x) = extract(arg)? {
            return Ok(Some(x));
        }
        let Some((n, inner)) = whole_call(arg) else {
            return Ok(None);
        };
        let parts = split_args(inner);
        if !(n == "coalesce" || (n == "ifnull" && parts.len() == 2)) {
            return Ok(None);
        }
        let mut fired = false;
        let mut out = Vec::new();
        for p in parts {
            match extract(p)? {
                Some(x) => {
                    fired = true;
                    out.push(x);
                }
                None => out.push(self.seq(p)?.trim().to_string()),
            }
        }
        Ok(fired.then(|| format!("coalesce({})", out.join(", "))))
    }

    /// A call of a function of `SQL_FUNCTIONS` (R18).
    fn call(&self, name: &str, inner: &[Tok]) -> Result<String, SelectRefusal> {
        if !SQL_FUNCTIONS.contains(&name) {
            return Err(denied("function", name));
        }
        let raw = split_args(inner);
        if name == "instr"
            && let [haystack, needle] = raw.as_slice()
            && is_char_zero(needle)
        {
            // PostgreSQL text and jsonb cannot contain NUL bytes, so instr(x, char(0))
            // is NULL when x is NULL and 0 for every other representable value.
            let x = self.seq(haystack)?.trim().to_string();
            return Ok(format!("CASE WHEN ({x}) IS NULL THEN NULL ELSE 0 END"));
        }
        if name == "length"
            && let [arg] = raw.as_slice()
            && let Some(expr) = cast_blob_expr(arg)
        {
            // SQLite length(CAST(x AS BLOB)) measures UTF-8 byte length; PG bytea::text
            // emits hex escapes, so convert text to UTF-8 bytes with convert_to instead.
            let x = self.seq(expr)?.trim().to_string();
            return Ok(format!(
                "octet_length(convert_to(CAST({x} AS text), 'UTF8'))"
            ));
        }
        if let ("sum" | "avg" | "total", [arg]) = (name, raw.as_slice())
            && let Some(x) = self.numeric(arg)?
        {
            return Ok(match name {
                "total" => format!("CAST(coalesce(sum({x}), 0) AS double precision)"),
                _ => format!("{name}({x})"),
            });
        }
        let args = raw
            .iter()
            .map(|a| self.seq(a).map(|s| s.trim().to_string()))
            .collect::<Result<Vec<_>, _>>()?;
        let a = |k: usize| args.get(k).map(String::as_str).unwrap_or_default();
        let all = args.join(", ");
        Ok(match (name, args.len()) {
            ("json_extract", 2) => format!("(CAST({} AS jsonb) #>> {})", a(0), json_path(raw[1])?),
            ("iif", n) if n >= 2 => {
                let mut case = String::from("CASE");
                for pair in args.chunks(2) {
                    match pair {
                        [c, v] => case.push_str(&format!(" WHEN {c} THEN {v}")),
                        [e] => case.push_str(&format!(" ELSE {e}")),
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
    let rewrite = Rewrite {
        schema: quoted(pg_schema),
        views,
        slots: params
            .iter()
            .enumerate()
            .map(|(i, p)| (p.clone(), i + 1))
            .collect(),
        read: RefCell::new(BTreeSet::new()),
        boolean: boolean_columns(schema, &t),
        keyed: keyed_names(&t),
    };
    let sql = rewrite.seq(&t)?.trim().to_string();
    Ok((TranslatedSql { sql, params }, rewrite.read.into_inner()))
}
