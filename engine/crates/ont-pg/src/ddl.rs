//! The PostgreSQL 17 DDL of one domain (`specs/ont/store-pg.md` R9 to
//! R14): the tables of `schema.sql` in a schema of the domain, partial
//! expression indexes, extended statistics, owner-rights views, the two
//! time functions and the grants that leave a reader role the views only,
//! plus the Wave 10 Track A `hot_fields` `STORAGE PLAIN` projection DDL.
use ont_core::schema::{Cardinality, PropertyType, ScalarType, Schema, valid_name};
use ont_sql::{PushdownForm, Refusal};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

/// The tables, the call index and the functions; `@S@` is the schema.
pub const TABLES: &str = include_str!("../schema.sql");
/// The base tables a reader may not read.
pub const BASE_TABLES: [&str; 6] = [
    "schema_installs",
    "history",
    "heads",
    "action_log",
    "action_edits",
    "fn_calls",
];
/// The five other varlena columns of `heads` whose `attstorage` must remain
/// `x` (`EXTENDED`) or `m` (`MAIN`) — never `p` (`PLAIN`) — for the PG17
/// `MaxHeapTupleSize` TOAST reducibility proof (`N4-2`).
pub const EXTENDED_HEADS_COLUMNS: [&str; 5] = ["type", "key", "fields", "revision", "scope"];
/// PostgreSQL's longest identifier, in bytes.
pub const MAX_IDENT_BYTES: usize = 63;
/// The most property expressions one `stat_ont_<type>` carries (with
/// `retracted`, PostgreSQL's limit of 8).
pub const MAX_STAT_EXPRESSIONS: usize = 6;
/// Current `hot_fields` packer format version.
pub const HOT_PACK_VERSION: u32 = 2;
/// Maximum on-disk JSONB size (`pg_column_size`) of a `hot_fields` envelope.
pub const HOT_ENVELOPE_MAX_BYTES: usize = 2400;
/// Fast per-value reject threshold for `hot_fields` packing.
pub const HOT_SINGLE_VAL_MAX_BYTES: usize = 512;
/// Maximum UTF-8 byte length for a Tier-0 string scalar in packer v2.
pub const HOT_TIER0_STR_MAX_BYTES: usize = 64;
/// Maximum `pg_column_size` for a Tier-0 `ont-core::Id` reference object in packer v2.
pub const HOT_TIER0_REF_MAX_BYTES: usize = 256;
/// Conservative byte margin for bulk prefix jump (varlena header + alignment).
pub const HOT_PREFIX_MARGIN_BYTES: usize = 16;
/// Format tag of the persisted schema DDL state JSON document.
pub const DDL_STATE_FORMAT: &str = "ont_ddl_state_v1";
/// Comment prefix on `ont_pack_hot_fields(jsonb)`.
pub const PACK_TAG_PREFIX: &str = "ont-pack:v2:";
/// Comment prefix on `hot_fields`-based leaf expression indexes.
pub const IDX_TAG_PREFIX: &str = "ont-idx:v2:";
/// Comment prefix on legacy `fields`-based staged rollback indexes.
pub const LEGACY_IDX_TAG_PREFIX: &str = "ont-idx:v0:";
/// Comment prefix on extended statistics objects.
pub const STAT_TAG_PREFIX: &str = "ont-stat:";
/// Name of the `NOT NULL` validation constraint used in Phase 3a/3b.
pub const NOT_NULL_CHECK_NAME: &str = "chk_ont_hot_fields_not_null";
/// Name of the unconditional projection trigger on `heads`.
pub const HOT_TRIGGER_NAME: &str = "ont_heads_hot_fields_trg";
/// Name of the trigger function.
pub const HOT_TRIGGER_FN_NAME: &str = "ont_heads_hot_fields_fn";
/// Name of the packer function.
pub const HOT_PACK_FN_NAME: &str = "ont_pack_hot_fields";
/// Property names that receive a partial expression index (as `ont-sql`).
const INDEXED_PROPERTY_NAMES: &[&str] = &[
    "status", "state", "detector", "role", "kind", "provider", "suite",
];

/// Which projection expression format DDL generates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DdlMode {
    /// Legacy canonical `fields` views/indexes/statistics (`legacy_v0` / `rolled_back`).
    Legacy,
    /// Derived inline `hot_fields` projection views/indexes/statistics.
    HotFields {
        /// When `true` (`install_schema`/`install_planned` while `active`),
        /// never emit `CREATE OR REPLACE` on `ont_pack_hot_fields` or
        /// `ont_heads_hot_fields_fn` (`F4-1`).
        preserve_packer: bool,
    },
}

/// Persisted DDL lifecycle state stored in `COMMENT ON SCHEMA @S@`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DdlState {
    pub format: String,
    pub ddl_digest: Option<String>,
    pub hot_pack_version: u32,
    pub schema_version: u64,
    pub schema_sha256: String,
    pub reader_role: Option<String>,
    pub phase: String,
    pub backfill_mode: Option<String>,
    pub backfill_cursor: Option<(String, String)>,
    pub needs_full_recompute: bool,
    pub hold_auto_reactivate: bool,
    /// Rollback reason (`None | Some("operator") | Some("pack_upgrade")`), backward-compatible with v1 comments.
    pub rollback_reason: Option<String>,
    /// Target pack version persisted during `pack_upgrade` rollback so `rolled_back` keeps downgrade checks intact (`W10C-F6`).
    pub target_pack_version: Option<u32>,
    pub updated_at: i64,
}

impl DdlState {
    /// Forward intermediate migration states that must match `HOT_PACK_VERSION` (`W10C-F6`).
    pub fn is_forward_intermediate(&self) -> bool {
        matches!(
            self.phase.as_str(),
            "backfilling" | "validating_not_null" | "swapping"
        )
    }

    /// Intermediate migration states that block `install_schema` /
    /// `install_planned` with `store_busy` even after controller disconnect (`MF3-2`).
    pub fn is_intermediate(&self) -> bool {
        self.is_forward_intermediate() || self.phase == "rolling_back"
    }

    pub fn parse_comment(comment: &str) -> Option<Self> {
        let v: Value = serde_json::from_str(comment).ok()?;
        let obj = v.as_object()?;
        let format = obj.get("format")?.as_str()?;
        if format != DDL_STATE_FORMAT {
            return None;
        }
        let cursor = match obj.get("backfill_cursor") {
            Some(Value::Array(arr)) if arr.len() == 2 => {
                Some((arr[0].as_str()?.to_string(), arr[1].as_str()?.to_string()))
            }
            Some(Value::Null) | None => None,
            _ => return None,
        };
        Some(Self {
            format: format.to_string(),
            ddl_digest: obj
                .get("ddl_digest")
                .and_then(Value::as_str)
                .map(str::to_string),
            hot_pack_version: u32::try_from(obj.get("hot_pack_version")?.as_u64()?).ok()?,
            schema_version: obj.get("schema_version")?.as_u64()?,
            schema_sha256: obj.get("schema_sha256")?.as_str()?.to_string(),
            reader_role: obj
                .get("reader_role")
                .and_then(Value::as_str)
                .map(str::to_string),
            phase: obj.get("phase")?.as_str()?.to_string(),
            backfill_mode: obj
                .get("backfill_mode")
                .and_then(Value::as_str)
                .map(str::to_string),
            backfill_cursor: cursor,
            needs_full_recompute: obj
                .get("needs_full_recompute")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            hold_auto_reactivate: obj
                .get("hold_auto_reactivate")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            rollback_reason: match obj.get("rollback_reason") {
                Some(Value::String(s)) => Some(s.clone()),
                Some(Value::Null) | None => None,
                _ => return None,
            },
            target_pack_version: match obj.get("target_pack_version") {
                Some(Value::Number(n)) => Some(u32::try_from(n.as_u64()?).ok()?),
                Some(Value::Null) | None => None,
                _ => return None,
            },
            updated_at: obj.get("updated_at")?.as_i64()?,
        })
    }

    pub fn to_json(&self) -> Value {
        json!({
            "format": self.format,
            "ddl_digest": self.ddl_digest,
            "hot_pack_version": self.hot_pack_version,
            "schema_version": self.schema_version,
            "schema_sha256": self.schema_sha256,
            "reader_role": self.reader_role,
            "phase": self.phase,
            "backfill_mode": self.backfill_mode,
            "backfill_cursor": self.backfill_cursor.as_ref().map(|(t, k)| json!([t, k])),
            "needs_full_recompute": self.needs_full_recompute,
            "hold_auto_reactivate": self.hold_auto_reactivate,
            "rollback_reason": self.rollback_reason,
            "target_pack_version": self.target_pack_version,
            "updated_at": self.updated_at,
        })
    }

    pub fn to_comment_sql(&self, pg_schema: &str) -> Result<String, Refusal> {
        let s = quoted(checked(pg_schema)?);
        let json = serde_json::to_string(&self.to_json()).map_err(|_| refusal())?;
        Ok(format!(
            "COMMENT ON SCHEMA {s} IS '{}'",
            json.replace('\'', "''")
        ))
    }
}

/// One planned leaf index specification (shared by `refresh-ddl`,
/// `rollback-ddl`, and `check-ddl`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LeafIndexSpec {
    pub type_name: String,
    pub leaf_part: String,
    pub canonical_name: String,
    pub staged_hot_name: String,
    pub staged_legacy_name: String,
    pub expr: String,
    /// The PostgreSQL type of `expr`, the index's one column.
    pub column_type: &'static str,
    pub tag: String,
    pub is_hot: bool,
}

/// One planned extended statistics specification.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatSpec {
    pub type_name: String,
    pub leaf_part: String,
    pub name: String,
    pub exprs: Vec<String>,
    pub tag: String,
}

fn refusal() -> Refusal {
    Refusal {
        code: "store_failure",
        violations: Vec::new(),
    }
}

pub(crate) fn checked(name: &str) -> Result<&str, Refusal> {
    if valid_name(name) {
        Ok(name)
    } else {
        Err(refusal())
    }
}

/// An identifier PostgreSQL keeps whole: `name` itself when at most 63
/// bytes, else its first 46 bytes, `_` and 16 hex digits of its sha256.
pub fn pg_ident(name: &str) -> String {
    if name.len() <= MAX_IDENT_BYTES {
        return name.to_string();
    }
    let digest = Sha256::digest(name.as_bytes());
    let hex: String = digest.iter().take(8).map(|b| format!("{b:02x}")).collect();
    format!("{}_{hex}", name.get(..46).unwrap_or(name))
}

/// `"name"` with `"` doubled.
pub fn quoted(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn base(schema: &Schema, ty: &PropertyType) -> Option<ScalarType> {
    match ty {
        PropertyType::Scalar(s) => Some(*s),
        PropertyType::ValueType(v) => schema.value_types.get(&v.value_type).map(|d| d.base),
        _ => None,
    }
}

/// Whether the DDL gives `property` a partial expression index over the live
/// heads of its type (`specs/ont/store-pg.md` R11), and so whether a pushed
/// condition may compare it. A head of an earlier schema version can hold a
/// value the expression cannot cast, so a query casts only inside a `CASE` on
/// the value's `jsonb_typeof` (`specs/ont/read-sql.md` R46).
pub fn indexed(schema: &Schema, property: &str, ty: &PropertyType) -> bool {
    use ScalarType::{Boolean, Date, Timestamp};
    match ty {
        PropertyType::Scalar(Boolean | Timestamp | Date) | PropertyType::Ref(_) => true,
        PropertyType::ValueType(v) => {
            v.value_type == "utc_time"
                || INDEXED_PROPERTY_NAMES.contains(&property)
                || schema.value_types.get(&v.value_type).is_some_and(|d| {
                    d.enum_values.is_some() || matches!(d.base, Boolean | Timestamp | Date)
                })
        }
        PropertyType::Scalar(_) => INDEXED_PROPERTY_NAMES.contains(&property),
        PropertyType::Array(_) | PropertyType::Struct(_) => false,
    }
}

/// The PostgreSQL type of [`typed_expr`] for a base.
fn column_type(base: Option<ScalarType>) -> &'static str {
    match base {
        Some(ScalarType::Integer | ScalarType::Timestamp) => "bigint",
        Some(ScalarType::Boolean) => "integer",
        Some(_) => "text",
        None => "jsonb",
    }
}

/// The view column of a property over `heads.fields` (R12): text in the
/// collation `"C"` (SQLite's BINARY order) for a string, decimal or date
/// base, `bigint` for integer and timestamp, 0 or 1 for boolean, `jsonb`
/// for a reference, an array or a struct.
pub fn column_expr(schema: &Schema, property: &str, ty: &PropertyType) -> String {
    typed_expr(base(schema, ty), "", property, false)
}

/// The expression of a property's value cast by `base` (R12), `jsonb` when it
/// has none, its columns qualified with `prefix` (`""` in DDL, `"hd."` in
/// runtime queries): the one text the views, the indexes and the pushed
/// conditions share.
fn typed_expr(base: Option<ScalarType>, prefix: &str, property: &str, is_hot: bool) -> String {
    let text = if is_hot {
        format!("({})", hot_text_base(prefix, property))
    } else {
        format!("({prefix}fields #>> '{{{property},value}}')")
    };
    match base {
        Some(ScalarType::Integer | ScalarType::Timestamp) => format!("CAST({text} AS bigint)"),
        Some(ScalarType::Boolean) => format!("CAST(CAST({text} AS boolean) AS integer)"),
        Some(_) => format!("({text} COLLATE \"C\")"),
        None if is_hot => format!("({})", hot_jsonb_base(prefix, property)),
        None => format!("({prefix}fields #> '{{{property},value}}')"),
    }
}

fn hot_text_base(prefix: &str, property: &str) -> String {
    let hf = format!("{prefix}hot_fields");
    let f = format!("{prefix}fields");
    format!(
        "CASE WHEN ({hf} IS NULL OR pg_catalog.jsonb_exists({hf}, 'a') OR pg_catalog.jsonb_exists({hf} OPERATOR(pg_catalog.->) 'x', '{property}')) THEN ({f} OPERATOR(pg_catalog.#>>) ARRAY['{property}', 'value']) ELSE ({hf} OPERATOR(pg_catalog.#>>) ARRAY['v', '{property}']) END"
    )
}

fn hot_jsonb_base(prefix: &str, property: &str) -> String {
    let hf = format!("{prefix}hot_fields");
    let f = format!("{prefix}fields");
    format!(
        "CASE WHEN ({hf} IS NULL OR pg_catalog.jsonb_exists({hf}, 'a') OR pg_catalog.jsonb_exists({hf} OPERATOR(pg_catalog.->) 'x', '{property}')) THEN ({f} OPERATOR(pg_catalog.#>) ARRAY['{property}', 'value']) ELSE ({hf} OPERATOR(pg_catalog.#>) ARRAY['v', '{property}']) END"
    )
}

/// Shared static SQL expression for a `PropertyType::Ref(_)` property's
/// `native_key` (`idx_ont_<type>_<prop>_nk`), qualifying `fields` / `hot_fields`
/// with `prefix` (`""` in DDL indexes, `"hd."` in runtime queries). Uses static
/// validated property literals (never parameterized `ARRAY[$P, 'value']`) so
/// PostgreSQL 17 matches the `_nk` expression index byte-for-byte.
pub(crate) fn ref_nk_expr(prefix: &str, property: &str, is_hot: bool) -> Result<String, Refusal> {
    let property = checked(property)?;
    if is_hot {
        let inner = hot_jsonb_base(prefix, property);
        Ok(format!(
            "((({inner})) OPERATOR(pg_catalog.#>>) '{{native_key}}') COLLATE \"C\""
        ))
    } else {
        Ok(format!(
            "({prefix}fields #> '{{{property},value}}') #>> '{{native_key}}'"
        ))
    }
}

/// The indexed expression a pushed condition of `form` compares
/// (`specs/ont/read-sql.md` R46), byte for byte the DDL's but for `prefix`.
pub(crate) fn pushdown_expr(
    prefix: &str,
    property: &str,
    form: PushdownForm,
    is_hot: bool,
) -> Result<String, Refusal> {
    let base = match form {
        PushdownForm::Ref => return ref_nk_expr(prefix, property, is_hot),
        PushdownForm::Text => ScalarType::String,
        PushdownForm::Integer => ScalarType::Integer,
        PushdownForm::Boolean => ScalarType::Boolean,
    };
    Ok(typed_expr(Some(base), prefix, checked(property)?, is_hot))
}

/// The JSON type of a property's value (`jsonb_typeof`), null when the head
/// holds no value of it.
pub(crate) fn value_type_expr(
    prefix: &str,
    property: &str,
    is_hot: bool,
) -> Result<String, Refusal> {
    Ok(format!(
        "pg_catalog.jsonb_typeof({})",
        typed_expr(None, prefix, checked(property)?, is_hot)
    ))
}

/// The unified view/index expression over `hot_fields` with canonical
/// fallback to `fields` (Wave 10 Track A §1.2.C). Uses exact R12 typed
/// wrappers (including `CAST(CAST(... AS boolean) AS integer)` so invalid
/// boolean text raises identical SQLSTATE `22P02` as legacy `column_expr`).
pub fn hot_column_expr(schema: &Schema, property: &str, ty: &PropertyType) -> String {
    typed_expr(base(schema, ty), "", property, true)
}

/// Short hex SHA-256 tag helper.
fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Deterministic comment tag for `ont_pack_hot_fields(jsonb)`.
pub fn pack_function_tag(pg_schema: &str) -> Result<String, Refusal> {
    let src = pack_function_body(pg_schema)?;
    Ok(format!("{PACK_TAG_PREFIX}{}", sha256_hex(src.as_bytes())))
}

/// Public accessor for `check_ddl` `pg_proc.prosrc` body parity check.
pub fn pack_function_body_pub(pg_schema: &str) -> Result<String, Refusal> {
    pack_function_body(pg_schema)
}

/// SQL predicate matching a real `ont_core::Id` JSON shape (`W10C-F2`):
/// `{"object_type": "<nonempty>", "namespace": {"instance": "<nonempty>", "account": "<nonempty>"}, "native_key": "<nonempty>"}`
/// with exact key counts matching `#[serde(deny_unknown_fields)]` (`engine/crates/ont-core/src/lib.rs:69-81`).
/// Guarded by `CASE WHEN` so `jsonb_object_keys` is never called on non-objects.
const TIER0_REF_PREDICATE: &str = "CASE WHEN typ = 'object' AND sz <= c_tier0_ref THEN \
CASE WHEN pg_catalog.jsonb_exists(val, 'object_type') \
AND pg_catalog.jsonb_exists(val, 'namespace') \
AND pg_catalog.jsonb_exists(val, 'native_key') \
AND (SELECT pg_catalog.count(*) FROM pg_catalog.jsonb_object_keys(val)) = 3 \
AND pg_catalog.jsonb_typeof(val OPERATOR(pg_catalog.->) 'object_type') = 'string' \
AND pg_catalog.jsonb_typeof(val OPERATOR(pg_catalog.->) 'native_key') = 'string' \
AND pg_catalog.jsonb_typeof(val OPERATOR(pg_catalog.->) 'namespace') = 'object' \
THEN CASE WHEN pg_catalog.jsonb_exists(val OPERATOR(pg_catalog.->) 'namespace', 'instance') \
AND pg_catalog.jsonb_exists(val OPERATOR(pg_catalog.->) 'namespace', 'account') \
AND (SELECT pg_catalog.count(*) FROM pg_catalog.jsonb_object_keys(val OPERATOR(pg_catalog.->) 'namespace')) = 2 \
AND pg_catalog.jsonb_typeof((val OPERATOR(pg_catalog.->) 'namespace') OPERATOR(pg_catalog.->) 'instance') = 'string' \
AND pg_catalog.jsonb_typeof((val OPERATOR(pg_catalog.->) 'namespace') OPERATOR(pg_catalog.->) 'account') = 'string' \
AND pg_catalog.octet_length(val OPERATOR(pg_catalog.#>>) ARRAY['object_type']) > 0 \
AND pg_catalog.octet_length(val OPERATOR(pg_catalog.#>>) ARRAY['native_key']) > 0 \
AND pg_catalog.octet_length((val OPERATOR(pg_catalog.->) 'namespace') OPERATOR(pg_catalog.#>>) ARRAY['instance']) > 0 \
AND pg_catalog.octet_length((val OPERATOR(pg_catalog.->) 'namespace') OPERATOR(pg_catalog.#>>) ARRAY['account']) > 0 \
THEN true ELSE false END ELSE false END ELSE false END";

/// Canonical PL/pgSQL body of `ont_pack_hot_fields(jsonb)` v2 (`W10C-F1..F3`, `W10C-N1`):
/// monotonic `x`-first reserve-and-promote packer with `COLLATE "C"`,
/// explicit `OPERATOR(pg_catalog.<op>)` qualification, `SET search_path = ''`,
/// single-SQL fast-path, safe bulk prefix jump using temporary `v_pref_x_rem`,
/// exact greedy tail promotion (no unsound failure-pruning), and hard cap
/// `pg_column_size <= HOT_ENVELOPE_MAX_BYTES` (2400).
/// Never referenced by any index expression (`N4-7`).
fn pack_function_body(_pg_schema: &str) -> Result<String, Refusal> {
    Ok(format!(
        "DECLARE
  v_map          jsonb := '{{}}'::jsonb;
  x_map          jsonb := '{{}}'::jsonb;
  v_cur_env      jsonb;
  v_cand         jsonb;
  v_next_v       jsonb;
  v_next_x       jsonb;
  v_base_sz      integer;
  v_pref_ord     integer := 0;
  v_x_rem        integer := 0;
  v_pref_x_rem   integer := 0;
  rec            record;
  c_max_env      CONSTANT integer := {HOT_ENVELOPE_MAX_BYTES};
  c_max_val      CONSTANT integer := {HOT_SINGLE_VAL_MAX_BYTES};
  c_tier0_str    CONSTANT integer := {HOT_TIER0_STR_MAX_BYTES};
  c_tier0_ref    CONSTANT integer := {HOT_TIER0_REF_MAX_BYTES};
  c_pref_margin  CONSTANT integer := {HOT_PREFIX_MARGIN_BYTES};
BEGIN
  IF pg_catalog.jsonb_typeof(p_fields) <> 'object' THEN
    RETURN '{{\"a\":1}}'::jsonb;
  END IF;

  SELECT
    COALESCE(pg_catalog.jsonb_object_agg(e.key, 1), '{{}}'::jsonb),
    pg_catalog.count(*)::integer
  INTO x_map, v_x_rem
  FROM pg_catalog.jsonb_each(p_fields) AS e(key, obj)
  WHERE pg_catalog.jsonb_typeof(e.obj) = 'object'
    AND pg_catalog.jsonb_exists(e.obj, 'value');

  IF v_x_rem = 0 THEN
    RETURN '{{\"v\":{{}}}}'::jsonb;
  END IF;

  v_cur_env := pg_catalog.jsonb_build_object('v', v_map, 'x', x_map);
  v_base_sz := pg_catalog.pg_column_size(v_cur_env);
  IF v_base_sz > c_max_env THEN
    RETURN '{{\"a\":1}}'::jsonb;
  END IF;

  SELECT
    CASE
      WHEN COALESCE(x_cold, '{{}}'::jsonb) = '{{}}'::jsonb
        THEN pg_catalog.jsonb_build_object('v', COALESCE(v_hot, '{{}}'::jsonb))
      ELSE pg_catalog.jsonb_build_object('v', COALESCE(v_hot, '{{}}'::jsonb), 'x', x_cold)
    END
  INTO v_cand
  FROM (
    SELECT
      pg_catalog.jsonb_object_agg(e.key, e.obj OPERATOR(pg_catalog.->) 'value')
        FILTER (WHERE pg_catalog.pg_column_size(e.obj OPERATOR(pg_catalog.->) 'value') <= c_max_val) AS v_hot,
      pg_catalog.jsonb_object_agg(e.key, 1)
        FILTER (WHERE pg_catalog.pg_column_size(e.obj OPERATOR(pg_catalog.->) 'value') > c_max_val)  AS x_cold
    FROM pg_catalog.jsonb_each(p_fields) AS e(key, obj)
    WHERE pg_catalog.jsonb_typeof(e.obj) = 'object'
      AND pg_catalog.jsonb_exists(e.obj, 'value')
  ) s;

  -- W10C-F3: accept fast-path only when EVERY intermediate sequential-greedy
  -- state strictly fits within c_max_env (handles trailing `x` drop & 0-byte scalars).
  IF (pg_catalog.pg_column_size(v_cand) + pg_catalog.pg_column_size(x_map) + c_pref_margin) <= c_max_env THEN
    RETURN v_cand;
  END IF;

  WITH raw AS (
    SELECT
      e.key,
      e.obj OPERATOR(pg_catalog.->) 'value' AS val,
      pg_catalog.pg_column_size(e.obj OPERATOR(pg_catalog.->) 'value') AS sz,
      pg_catalog.jsonb_typeof(e.obj OPERATOR(pg_catalog.->) 'value') AS typ
    FROM pg_catalog.jsonb_each(p_fields) AS e(key, obj)
    WHERE pg_catalog.jsonb_typeof(e.obj) = 'object'
      AND pg_catalog.jsonb_exists(e.obj, 'value')
  ),
  ranked AS (
    SELECT
      key,
      val,
      sz,
      CASE
        WHEN sz > c_max_val THEN 2::smallint
        WHEN typ IN ('boolean', 'number', 'null') THEN 0::smallint
        WHEN typ = 'string' AND pg_catalog.octet_length(val OPERATOR(pg_catalog.#>>) '{{}}'::text[]) <= c_tier0_str THEN 0::smallint
        WHEN {TIER0_REF_PREDICATE} THEN 0::smallint
        ELSE 1::smallint
      END AS tier
    FROM raw
  ),
  ordered AS (
    SELECT
      key, val, sz, tier,
      pg_catalog.row_number() OVER (ORDER BY tier ASC, sz ASC, key COLLATE \"C\" ASC) AS ord,
      pg_catalog.sum(CASE WHEN tier < 2 THEN sz ELSE 0 END)
        OVER (ORDER BY tier ASC, sz ASC, key COLLATE \"C\" ASC) AS cum_sz
    FROM ranked
  ),
  cutoff AS (
    SELECT COALESCE(pg_catalog.max(ord), 0)::integer AS k_pref
    FROM ordered
    WHERE tier < 2 AND (v_base_sz + cum_sz) <= (c_max_env - c_pref_margin)
  )
  SELECT
    c.k_pref,
    COALESCE(pg_catalog.jsonb_object_agg(o.key, o.val) FILTER (WHERE o.ord <= c.k_pref AND o.tier < 2), '{{}}'::jsonb),
    COALESCE(pg_catalog.jsonb_object_agg(o.key, 1) FILTER (WHERE o.ord > c.k_pref OR o.tier = 2), '{{}}'::jsonb),
    pg_catalog.count(*) FILTER (WHERE o.ord > c.k_pref OR o.tier = 2)::integer
  INTO v_pref_ord, v_next_v, v_next_x, v_pref_x_rem
  FROM ordered o CROSS JOIN cutoff c
  GROUP BY c.k_pref;

  IF v_pref_ord > 0 THEN
    v_cand := CASE
      WHEN v_next_x = '{{}}'::jsonb THEN pg_catalog.jsonb_build_object('v', v_next_v)
      ELSE pg_catalog.jsonb_build_object('v', v_next_v, 'x', v_next_x)
    END;
    IF pg_catalog.pg_column_size(v_cand) <= c_max_env THEN
      v_map := v_next_v;
      x_map := v_next_x;
      v_cur_env := v_cand;
      v_x_rem := v_pref_x_rem;
    ELSE
      v_pref_ord := 0;
    END IF;
  END IF;

  FOR rec IN
    WITH raw AS (
      SELECT
        e.key,
        e.obj OPERATOR(pg_catalog.->) 'value' AS val,
        pg_catalog.pg_column_size(e.obj OPERATOR(pg_catalog.->) 'value') AS sz,
        pg_catalog.jsonb_typeof(e.obj OPERATOR(pg_catalog.->) 'value') AS typ
      FROM pg_catalog.jsonb_each(p_fields) AS e(key, obj)
      WHERE pg_catalog.jsonb_typeof(e.obj) = 'object'
        AND pg_catalog.jsonb_exists(e.obj, 'value')
        AND pg_catalog.pg_column_size(e.obj OPERATOR(pg_catalog.->) 'value') <= c_max_val
    ),
    ranked AS (
      SELECT
        key, val, sz,
        CASE
          WHEN typ IN ('boolean', 'number', 'null') THEN 0::smallint
          WHEN typ = 'string' AND pg_catalog.octet_length(val OPERATOR(pg_catalog.#>>) '{{}}'::text[]) <= c_tier0_str THEN 0::smallint
          WHEN {TIER0_REF_PREDICATE} THEN 0::smallint
          ELSE 1::smallint
        END AS tier
      FROM raw
    ),
    ordered AS (
      SELECT key, val, sz, tier,
             pg_catalog.row_number() OVER (ORDER BY tier ASC, sz ASC, key COLLATE \"C\" ASC) AS ord
      FROM ranked
    )
    SELECT key, val, sz, tier
    FROM ordered
    WHERE ord > v_pref_ord
    ORDER BY ord ASC
  LOOP
    v_next_v := v_map OPERATOR(pg_catalog.||) pg_catalog.jsonb_build_object(rec.key, rec.val);
    v_next_x := x_map OPERATOR(pg_catalog.-) rec.key;
    v_cand := CASE
      WHEN v_next_x = '{{}}'::jsonb THEN pg_catalog.jsonb_build_object('v', v_next_v)
      ELSE pg_catalog.jsonb_build_object('v', v_next_v, 'x', v_next_x)
    END;

    IF pg_catalog.pg_column_size(v_cand) <= c_max_env THEN
      v_map := v_next_v;
      x_map := v_next_x;
      v_cur_env := v_cand;
      v_x_rem := v_x_rem - 1;
    END IF;
  END LOOP;

  RETURN v_cur_env;
END;"
    ))
}

/// Standalone `CREATE OR REPLACE FUNCTION` + `COMMENT ON FUNCTION` for
/// `ont_pack_hot_fields(jsonb)` (never placed in `schema.sql`).
pub fn pack_function_sql(pg_schema: &str) -> Result<Vec<String>, Refusal> {
    let s = quoted(checked(pg_schema)?);
    let body = pack_function_body(pg_schema)?;
    let tag = pack_function_tag(pg_schema)?;
    Ok(vec![
        format!(
            "CREATE OR REPLACE FUNCTION {s}.{HOT_PACK_FN_NAME}(p_fields jsonb) \
RETURNS jsonb LANGUAGE plpgsql IMMUTABLE STRICT PARALLEL SAFE SET search_path = '' \
AS $ont_pack$\n{body}\n$ont_pack$"
        ),
        format!("COMMENT ON FUNCTION {s}.{HOT_PACK_FN_NAME}(jsonb) IS '{tag}'"),
    ])
}

/// Standalone `CREATE OR REPLACE FUNCTION` for `ont_heads_hot_fields_fn()`.
pub fn trigger_function_sql(pg_schema: &str) -> Result<String, Refusal> {
    let s = quoted(checked(pg_schema)?);
    Ok(format!(
        "CREATE OR REPLACE FUNCTION {s}.{HOT_TRIGGER_FN_NAME}() \
RETURNS trigger LANGUAGE plpgsql SET search_path = '' \
AS $ont_trg$\nBEGIN\n  NEW.hot_fields := {s}.{HOT_PACK_FN_NAME}(NEW.fields);\n  RETURN NEW;\nEND;\n$ont_trg$"
    ))
}

/// Immediate same-transaction `REVOKE ALL ON FUNCTION` statements for packer
/// and trigger functions (`MF3-5`).
pub fn revoke_packer_sql(
    pg_schema: &str,
    reader_role: Option<&str>,
) -> Result<Vec<String>, Refusal> {
    let s = quoted(checked(pg_schema)?);
    let mut out = vec![format!(
        "REVOKE ALL ON FUNCTION {s}.{HOT_PACK_FN_NAME}(jsonb), {s}.{HOT_TRIGGER_FN_NAME}() FROM PUBLIC"
    )];
    if let Some(reader) = reader_role {
        let r = quoted(checked(reader)?);
        out.push(format!(
            "REVOKE ALL ON FUNCTION {s}.{HOT_PACK_FN_NAME}(jsonb), {s}.{HOT_TRIGGER_FN_NAME}() FROM {r}"
        ));
    }
    Ok(out)
}

/// Standalone unconditional trigger creation statements.
pub fn create_trigger_sql(pg_schema: &str) -> Result<Vec<String>, Refusal> {
    let s = quoted(checked(pg_schema)?);
    Ok(vec![
        format!("DROP TRIGGER IF EXISTS {HOT_TRIGGER_NAME} ON {s}.heads"),
        format!(
            "CREATE TRIGGER {HOT_TRIGGER_NAME} BEFORE INSERT OR UPDATE OF fields, hot_fields ON {s}.heads FOR EACH ROW EXECUTE FUNCTION {s}.{HOT_TRIGGER_FN_NAME}()"
        ),
    ])
}

/// Guarded `SET STORAGE PLAIN` statement for `hot_fields` on `heads` or a leaf partition.
pub fn plain_hot_fields_stmt(pg_schema: &str, relname: &str) -> Result<String, Refusal> {
    let pg_s = checked(pg_schema)?;
    let s = quoted(pg_s);
    let rel_q = quoted(relname);
    let rel_esc = relname.replace('\'', "''");
    Ok(format!(
        "DO $ont$ BEGIN \
IF EXISTS (SELECT 1 FROM pg_catalog.pg_attribute a \
JOIN pg_catalog.pg_class c ON c.oid = a.attrelid \
JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
WHERE n.nspname = '{pg_s}' AND c.relname = '{rel_esc}' \
AND a.attname = 'hot_fields' AND a.attstorage <> 'p' AND NOT a.attisdropped) THEN \
ALTER TABLE {s}.{rel_q} ALTER COLUMN hot_fields SET STORAGE PLAIN; \
END IF; END $ont$"
    ))
}

/// Deterministic comment tag for a leaf expression index.
pub fn idx_tag(
    pg_schema: &str,
    leaf_part: &str,
    canonical_name: &str,
    expr: &str,
    is_hot: bool,
) -> String {
    let (prefix, pack_v) = if is_hot {
        (IDX_TAG_PREFIX, HOT_PACK_VERSION)
    } else {
        (LEGACY_IDX_TAG_PREFIX, 0)
    };
    let payload = format!(
        "{pg_schema}\n{leaf_part}\n{canonical_name}\nbtree\n{expr}\nNOT retracted\n{pack_v}"
    );
    format!("{prefix}{}", sha256_hex(payload.as_bytes()))
}

/// Enumerate all planned leaf expression indexes of `schema` for `mode`.
pub fn leaf_index_specs(
    schema: &Schema,
    pg_schema: &str,
    is_hot: bool,
) -> Result<Vec<LeafIndexSpec>, Refusal> {
    let pg_s = checked(pg_schema)?;
    let mut specs = Vec::new();
    for (name, ty) in &schema.object_types {
        let name = checked(name)?;
        let leaf_part = pg_ident(&format!("heads_t_{name}"));
        for (property, def) in &ty.properties {
            let property = checked(property)?;
            if !indexed(schema, property, &def.ty) {
                continue;
            }
            let expr = if is_hot {
                hot_column_expr(schema, property, &def.ty)
            } else {
                column_expr(schema, property, &def.ty)
            };
            let canonical_name = pg_ident(&format!("idx_ont_{name}_{property}"));
            let staged_hot_name = pg_ident(&format!("idx_ont_s1_{name}_{property}"));
            let staged_legacy_name = pg_ident(&format!("idx_ont_r0_{name}_{property}"));
            let tag = idx_tag(pg_s, &leaf_part, &canonical_name, &expr, is_hot);
            specs.push(LeafIndexSpec {
                type_name: name.to_string(),
                leaf_part: leaf_part.clone(),
                canonical_name,
                staged_hot_name,
                staged_legacy_name,
                expr: expr.clone(),
                column_type: column_type(base(schema, &def.ty)),
                tag,
                is_hot,
            });
            if matches!(def.ty, PropertyType::Ref(_)) {
                let nk_expr = ref_nk_expr("", property, is_hot)?;
                let canonical_name = pg_ident(&format!("idx_ont_{name}_{property}_nk"));
                let staged_hot_name = pg_ident(&format!("idx_ont_s1_{name}_{property}_nk"));
                let staged_legacy_name = pg_ident(&format!("idx_ont_r0_{name}_{property}_nk"));
                let tag = idx_tag(pg_s, &leaf_part, &canonical_name, &nk_expr, is_hot);
                specs.push(LeafIndexSpec {
                    type_name: name.to_string(),
                    leaf_part: leaf_part.clone(),
                    canonical_name,
                    staged_hot_name,
                    staged_legacy_name,
                    expr: nk_expr,
                    column_type: "text",
                    tag,
                    is_hot,
                });
            }
        }
    }
    Ok(specs)
}

/// Enumerate all planned extended statistics specs of `schema` for `mode`.
pub fn stat_specs(schema: &Schema, is_hot: bool) -> Result<Vec<StatSpec>, Refusal> {
    let mut specs = Vec::new();
    for (name, ty) in &schema.object_types {
        let name = checked(name)?;
        let leaf_part = pg_ident(&format!("heads_t_{name}"));
        let mut stat_exprs: Vec<(u8, &str, String)> = Vec::new();
        for (property, def) in &ty.properties {
            let property = checked(property)?;
            if indexed(schema, property, &def.ty) {
                let expr = if is_hot {
                    hot_column_expr(schema, property, &def.ty)
                } else {
                    column_expr(schema, property, &def.ty)
                };
                stat_exprs.push((
                    stat_priority(schema, property, &def.ty),
                    property,
                    format!("({expr})"),
                ));
            }
        }
        if !stat_exprs.is_empty() {
            stat_exprs.sort_by(|a, b| (a.0, a.1).cmp(&(b.0, b.1)));
            stat_exprs.truncate(MAX_STAT_EXPRESSIONS);
            let exprs: Vec<String> = ["retracted".to_string()]
                .into_iter()
                .chain(stat_exprs.into_iter().map(|(_, _, e)| e))
                .collect();
            let tag = stat_tag(&exprs);
            specs.push(StatSpec {
                type_name: name.to_string(),
                leaf_part,
                name: pg_ident(&format!("stat_ont_{name}")),
                exprs,
                tag,
            });
        }
    }
    Ok(specs)
}

/// Canonical view SQL (`CREATE VIEW ... WITH (security_invoker = false) AS ...`)
/// for all object and link views in `schema`.
pub fn view_sqls(
    schema: &Schema,
    pg_schema: &str,
    is_hot: bool,
) -> Result<(Vec<String>, Vec<String>), Refusal> {
    let s = quoted(checked(pg_schema)?);
    let mut sqls = Vec::new();
    let mut views = Vec::new();
    for (name, ty) in &schema.object_types {
        let name = checked(name)?;
        let part_q = quoted(&pg_ident(&format!("heads_t_{name}")));
        let mut columns = vec![
            "key AS _key".to_string(),
            "revision AS _revision".to_string(),
            "sequence AS _sequence".to_string(),
            "scope AS _scope".to_string(),
        ];
        for (property, def) in &ty.properties {
            let property = checked(property)?;
            let expr = if is_hot {
                hot_column_expr(schema, property, &def.ty)
            } else {
                column_expr(schema, property, &def.ty)
            };
            columns.push(format!("{expr} AS {}", quoted(property)));
        }
        let view = pg_ident(&format!("object_{name}"));
        sqls.push(format!(
            "CREATE VIEW {s}.{} WITH (security_invoker = false) AS SELECT {} FROM {s}.{part_q} WHERE type = '{name}' AND NOT retracted",
            quoted(&view),
            columns.join(", ")
        ));
        views.push(view);
    }
    for (name, link) in &schema.link_types {
        let view = pg_ident(&format!("link_{}", checked(name)?));
        let (from, via) = (checked(&link.from)?, checked(&link.via)?);
        let from_part = quoted(&pg_ident(&format!("heads_t_{from}")));
        let body = if is_hot {
            match link.cardinality {
                Cardinality::ManyToOne => {
                    let j = hot_jsonb_base("", via);
                    format!(
                        "SELECT key AS _from_key, ({j}) OPERATOR(pg_catalog.#>>) '{{object_type}}' AS _to_type, ({j}) OPERATOR(pg_catalog.#>>) '{{native_key}}' AS _to_key FROM {s}.{from_part} WHERE type = '{from}' AND NOT retracted AND pg_catalog.jsonb_typeof({j}) = 'object'"
                    )
                }
                Cardinality::ManyToMany => {
                    let j = hot_jsonb_base("h.", via);
                    format!(
                        "SELECT h.key AS _from_key, j.value OPERATOR(pg_catalog.#>>) '{{object_type}}' AS _to_type, j.value OPERATOR(pg_catalog.#>>) '{{native_key}}' AS _to_key FROM {s}.{from_part} AS h CROSS JOIN LATERAL pg_catalog.jsonb_array_elements(CASE WHEN pg_catalog.jsonb_typeof({j}) = 'array' THEN ({j}) ELSE '[]'::jsonb END) AS j(value) WHERE h.type = '{from}' AND NOT h.retracted"
                    )
                }
            }
        } else {
            match link.cardinality {
                Cardinality::ManyToOne => format!(
                    "SELECT key AS _from_key, fields #>> '{{{via},value,object_type}}' AS _to_type, fields #>> '{{{via},value,native_key}}' AS _to_key FROM {s}.{from_part} WHERE type = '{from}' AND NOT retracted AND jsonb_typeof(fields #> '{{{via},value}}') = 'object'"
                ),
                Cardinality::ManyToMany => format!(
                    "SELECT h.key AS _from_key, j.value #>> '{{object_type}}' AS _to_type, j.value #>> '{{native_key}}' AS _to_key FROM {s}.{from_part} AS h CROSS JOIN LATERAL jsonb_array_elements(CASE WHEN jsonb_typeof(h.fields #> '{{{via},value}}') = 'array' THEN h.fields #> '{{{via},value}}' ELSE '[]'::jsonb END) AS j(value) WHERE h.type = '{from}' AND NOT h.retracted"
                ),
            }
        };
        sqls.push(format!(
            "CREATE VIEW {s}.{} WITH (security_invoker = false) AS {body}",
            quoted(&view)
        ));
        views.push(view);
    }
    Ok((sqls, views))
}

/// Deterministic `ddl_digest` over schema, packer version, reader role, and
/// canonical DDL fingerprint.
pub fn ddl_digest(
    schema: &Schema,
    schema_sha256: &str,
    pg_schema: &str,
    reader_role: Option<&str>,
    hot_pack_version: u32,
) -> Result<String, Refusal> {
    let is_hot = hot_pack_version > 0;
    let idxs = leaf_index_specs(schema, pg_schema, is_hot)?;
    let stats = stat_specs(schema, is_hot)?;
    let (views, _) = view_sqls(schema, pg_schema, is_hot)?;
    let mut fp = String::new();
    for v in &views {
        fp.push_str(v);
        fp.push('\n');
    }
    for i in &idxs {
        fp.push_str(&format!("{}:{}\n", i.canonical_name, i.tag));
    }
    for st in &stats {
        fp.push_str(&format!("{}:{}\n", st.name, st.tag));
    }
    if is_hot {
        fp.push_str(&pack_function_tag(pg_schema)?);
        fp.push('\n');
    }
    let payload = format!(
        "ont_ddl_v4\n{hot_pack_version}\n{}\n{}\n{fp}",
        schema_sha256.to_ascii_lowercase(),
        reader_role.unwrap_or("")
    );
    Ok(sha256_hex(payload.as_bytes()))
}

/// The names of the partial expression indexes (`idx_ont_<type>_<prop>`
/// and `idx_ont_<type>_<prop>_nk` for reference properties) and of the
/// statistics objects (`stat_ont_<type>`) the DDL of `schema` creates (R11),
/// in the order of [`install_ddl`].
pub fn derived_names(schema: &Schema) -> Result<(Vec<String>, Vec<String>), Refusal> {
    let (mut indexes, mut stats) = (Vec::new(), Vec::new());
    for (name, ty) in &schema.object_types {
        let name = checked(name)?;
        let mut has_indexed = false;
        for (property, def) in &ty.properties {
            let property = checked(property)?;
            if indexed(schema, property, &def.ty) {
                indexes.push(pg_ident(&format!("idx_ont_{name}_{property}")));
                if matches!(def.ty, PropertyType::Ref(_)) {
                    indexes.push(pg_ident(&format!("idx_ont_{name}_{property}_nk")));
                }
                has_indexed = true;
            }
        }
        // PG17 requires >= 2 expressions for multivariate statistics (retracted
        // plus at least one indexed property).
        if has_indexed {
            stats.push(pg_ident(&format!("stat_ont_{name}")));
        }
    }
    Ok((indexes, stats))
}

fn stat_priority(schema: &Schema, property: &str, ty: &PropertyType) -> u8 {
    if INDEXED_PROPERTY_NAMES.contains(&property) {
        0
    } else if matches!(
        ty,
        PropertyType::ValueType(v)
            if schema
                .value_types
                .get(&v.value_type)
                .is_some_and(|d| d.enum_values.is_some())
    ) {
        1
    } else {
        2
    }
}

/// Prefer `lz4` compression for `fields` (`jsonb`) when PG17 is built with
/// `--with-lz4`: ~2x faster decompression than `pglz` at ~3-5% size cost, a
/// lock-free no-op when `attcompression` is already `'l'`, and a silent no-op
/// if a build lacks `lz4`.
fn lz4_fields_stmt(pg_schema: &str, relname: &str) -> String {
    let s = quoted(pg_schema);
    let rel_q = quoted(relname);
    format!(
        "DO $ont$ BEGIN \
IF EXISTS (SELECT 1 FROM pg_catalog.pg_attribute a \
JOIN pg_catalog.pg_class c ON c.oid = a.attrelid \
JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
WHERE n.nspname = '{pg_schema}' AND c.relname = '{relname}' \
AND a.attname = 'fields' AND a.attcompression <> 'l' AND NOT a.attisdropped) THEN \
ALTER TABLE {s}.{rel_q} ALTER COLUMN fields SET COMPRESSION lz4; \
END IF; \
EXCEPTION WHEN feature_not_supported THEN NULL; END $ont$"
    )
}

/// Deterministic comment tag identifying the exact prioritized expression list
/// of a `stat_ont_<type>` object so re-install drops and recreates stale ones.
fn stat_tag(on: &[String]) -> String {
    let joined = on.join(", ");
    let digest = Sha256::digest(joined.as_bytes());
    let hex: String = digest.iter().take(8).map(|b| format!("{b:02x}")).collect();
    format!("ont-stat:{hex}")
}

/// The DDL of `schema` in the PostgreSQL schema `pg_schema`, one statement
/// an element, safe to run again (R9). A name that is not a schema name
/// is `store_failure`. With no `reader_role` no statement names a reader:
/// the revokes from `PUBLIC` stay and no grant is made (R14).
pub fn install_ddl(
    schema: &Schema,
    database: &str,
    pg_schema: &str,
    reader_role: Option<&str>,
) -> Result<Vec<String>, Refusal> {
    install_ddl_with_mode(schema, database, pg_schema, reader_role, DdlMode::Legacy)
}

/// The DDL of `schema` in `pg_schema` for the requested [`DdlMode`].
/// When `mode` is `DdlMode::HotFields { preserve_packer: true }` (used by
/// `install_schema`/`install_planned` while `phase == "active"`), it NEVER
/// emits `CREATE OR REPLACE` on `ont_pack_hot_fields` or
/// `ont_heads_hot_fields_fn` (`F4-1`).
pub fn install_ddl_with_mode(
    schema: &Schema,
    database: &str,
    pg_schema: &str,
    reader_role: Option<&str>,
    mode: DdlMode,
) -> Result<Vec<String>, Refusal> {
    let is_hot = matches!(mode, DdlMode::HotFields { .. });
    let preserve_packer = matches!(
        mode,
        DdlMode::HotFields {
            preserve_packer: true
        }
    );
    let s = quoted(checked(pg_schema)?);
    let reader_raw = reader_role.map(checked).transpose()?;
    // W10C-F11: forbid kcpalantir_ro as reader_role on work at the shared DDL entry point.
    if pg_schema == "work" && reader_raw == Some("kcpalantir_ro") {
        return Err(refusal());
    }
    crate::wire::check_pg_connection_policy(database, &schema.domain, pg_schema, Some(schema))
        .map_err(|e| e.refusal())?;
    let reader = reader_raw.map(quoted);
    let mut out = vec![format!("CREATE SCHEMA IF NOT EXISTS {s}")];
    out.extend(
        TABLES
            .split(";\n")
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(|t| t.replace("@S@", &s)),
    );
    // Refuse an existing unpartitioned heads heap before PARTITION OF fails
    // with a less clear 42809 error.
    out.push(format!(
        "DO $ont$ BEGIN \
IF EXISTS (SELECT 1 FROM pg_catalog.pg_class c \
JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
WHERE n.nspname = '{pg_schema}' AND c.relname = 'heads' AND c.relkind <> 'p') THEN \
RAISE EXCEPTION 'heads is not partitioned; re-sync schema {pg_schema}' USING ERRCODE = '42809'; \
END IF; END $ont$"
    ));
    out.push(lz4_fields_stmt(pg_schema, "heads"));
    if is_hot {
        out.push(plain_hot_fields_stmt(pg_schema, "heads")?);
    }
    out.push(format!(
        "CREATE TABLE IF NOT EXISTS {s}.heads_default PARTITION OF {s}.heads DEFAULT"
    ));
    if is_hot {
        out.push(plain_hot_fields_stmt(pg_schema, "heads_default")?);
    }
    let (mut partitions, mut indexes, mut stat_tags, mut tail) = (vec![], vec![], vec![], vec![]);
    let mut parts = Vec::new();
    let idx_specs = leaf_index_specs(schema, pg_schema, is_hot)?;
    let st_specs = stat_specs(schema, is_hot)?;
    let (view_stmts, views) = view_sqls(schema, pg_schema, is_hot)?;
    let mut obj_view_idx = 0usize;
    for name in schema.object_types.keys() {
        let name = checked(name)?;
        let part = pg_ident(&format!("heads_t_{name}"));
        let part_q = quoted(&part);
        partitions.push(format!(
            "CREATE TABLE IF NOT EXISTS {s}.{part_q} PARTITION OF {s}.heads FOR VALUES IN ('{name}')"
        ));
        partitions.push(lz4_fields_stmt(pg_schema, &part));
        if is_hot {
            partitions.push(plain_hot_fields_stmt(pg_schema, &part)?);
        }
        for spec in idx_specs.iter().filter(|sp| sp.type_name == name) {
            tail.push(format!(
                "CREATE INDEX IF NOT EXISTS {} ON {s}.{part_q} (({})) WHERE NOT retracted",
                quoted(&spec.canonical_name),
                spec.expr
            ));
            if is_hot {
                tail.push(format!(
                    "COMMENT ON INDEX {s}.{} IS '{}'",
                    quoted(&spec.canonical_name),
                    spec.tag
                ));
            }
            indexes.push(spec.canonical_name.clone());
        }
        if let Some(spec) = st_specs.iter().find(|sp| sp.type_name == name) {
            let stat_q = quoted(&spec.name);
            tail.push(format!(
                "CREATE STATISTICS IF NOT EXISTS {s}.{stat_q} (mcv) ON {} FROM {s}.{part_q}",
                spec.exprs.join(", ")
            ));
            tail.push(format!(
                "COMMENT ON STATISTICS {s}.{stat_q} IS '{}'",
                spec.tag
            ));
            stat_tags.push((spec.name.clone(), spec.tag.clone()));
        }
        if let Some(vstmt) = view_stmts.get(obj_view_idx) {
            tail.push(vstmt.clone());
            obj_view_idx += 1;
        }
        parts.push(part);
    }
    tail.extend(view_stmts.into_iter().skip(obj_view_idx));
    if is_hot && !preserve_packer {
        out.extend(pack_function_sql(pg_schema)?);
        out.push(trigger_function_sql(pg_schema)?);
        out.extend(revoke_packer_sql(pg_schema, reader_raw)?);
        out.extend(create_trigger_sql(pg_schema)?);
    }
    out.extend(partitions);
    let idx_tags: Vec<(String, String)> = if is_hot {
        idx_specs
            .iter()
            .map(|sp| (sp.canonical_name.clone(), sp.tag.clone()))
            .collect()
    } else {
        Vec::new()
    };
    out.push(cleanup_with_idx_tags(
        pg_schema, &indexes, &idx_tags, &stat_tags,
    ));
    out.push(drop_empty_partitions(pg_schema, &parts));
    out.extend(tail);
    let bases: Vec<String> = BASE_TABLES.iter().map(|t| format!("{s}.{t}")).collect();
    let functions = format!("{s}.ont_day(bigint), {s}.ont_minutes(bigint, bigint)");
    let from = match &reader {
        Some(reader) => format!("PUBLIC, {reader}"),
        None => "PUBLIC".to_string(),
    };
    out.extend([
        format!("REVOKE ALL ON ALL TABLES IN SCHEMA {s} FROM PUBLIC"),
        format!("REVOKE ALL ON TABLE {} FROM {from}", bases.join(", ")),
        format!("REVOKE ALL ON ALL SEQUENCES IN SCHEMA {s} FROM {from}"),
        format!("REVOKE CREATE ON SCHEMA {s} FROM {from}"),
        format!("REVOKE ALL ON FUNCTION {functions} FROM PUBLIC"),
    ]);
    if is_hot && preserve_packer {
        out.extend(revoke_packer_sql(pg_schema, reader_raw)?);
    }
    let (Some(reader_raw), Some(reader)) = (reader_raw, reader) else {
        return Ok(out);
    };
    out.push(format!(
        "DO $ont$ DECLARE r record; BEGIN \
FOR r IN SELECT c.relname FROM pg_catalog.pg_inherits i \
JOIN pg_catalog.pg_class p ON p.oid = i.inhparent \
JOIN pg_catalog.pg_class c ON c.oid = i.inhrelid \
JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
WHERE n.nspname = '{pg_schema}' AND p.relnamespace = n.oid AND p.relname = 'heads' AND c.relispartition LOOP \
EXECUTE format('REVOKE ALL ON TABLE %I.%I FROM %I', '{pg_schema}', r.relname, '{reader_raw}'); \
END LOOP; END $ont$"
    ));
    out.extend([
        format!("GRANT USAGE ON SCHEMA {s} TO {reader}"),
        format!("GRANT EXECUTE ON FUNCTION {functions} TO {reader}"),
    ]);
    if !views.is_empty() {
        let list: Vec<String> = views.iter().map(|v| format!("{s}.{}", quoted(v))).collect();
        out.push(format!("GRANT SELECT ON {} TO {reader}", list.join(", ")));
    }
    Ok(out)
}

/// `ARRAY['a','b']::text[]` of names that hold no quote.
fn name_array<S: AsRef<str>>(names: &[S]) -> String {
    let items: Vec<String> = names.iter().map(|n| format!("'{}'", n.as_ref())).collect();
    format!("ARRAY[{}]::text[]", items.join(","))
}

/// One `DO` block (R13): drop each partition of `heads` made for a type that
/// is not among `parts` and that holds no row. A partition with a row, live
/// or retracted, stays, and so does `heads_default`.
fn drop_empty_partitions(pg_schema: &str, parts: &[String]) -> String {
    format!(
        "DO $ont$ DECLARE r record; held boolean; BEGIN \
FOR r IN SELECT c.relname FROM pg_catalog.pg_inherits i \
JOIN pg_catalog.pg_class p ON p.oid = i.inhparent \
JOIN pg_catalog.pg_class c ON c.oid = i.inhrelid \
JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
WHERE n.nspname = '{pg_schema}' AND p.relnamespace = n.oid AND p.relname = 'heads' \
AND c.relname LIKE 'heads\\_t\\_%' AND c.relname <> ALL ({}) LOOP \
EXECUTE format('SELECT EXISTS (SELECT 1 FROM %I.%I)', '{pg_schema}', r.relname) INTO held; \
IF NOT held THEN EXECUTE format('DROP TABLE %I.%I', '{pg_schema}', r.relname); END IF; \
END LOOP; END $ont$",
        name_array(parts)
    )
}

/// One `DO` block a planned install runs before the DDL (R29): drop each
/// `idx_ont_` index whose column has another type than `schema` gives its
/// property, so that `CREATE INDEX IF NOT EXISTS` makes it anew.
pub(crate) fn drop_retyped_indexes(schema: &Schema, pg_schema: &str) -> Result<String, Refusal> {
    let specs = leaf_index_specs(schema, pg_schema, false)?;
    let names: Vec<&str> = specs.iter().map(|sp| sp.canonical_name.as_str()).collect();
    let types: Vec<&str> = specs.iter().map(|sp| sp.column_type).collect();
    Ok(format!(
        "DO $ont$ DECLARE r record; BEGIN \
FOR r IN SELECT c.relname FROM pg_catalog.pg_class c \
JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
JOIN pg_catalog.pg_attribute a ON a.attrelid = c.oid AND a.attnum = 1 \
JOIN unnest({}, {}) AS want(name, type) ON want.name = c.relname \
WHERE n.nspname = '{pg_schema}' AND c.relkind = 'i' \
AND want.type <> pg_catalog.format_type(a.atttypid, NULL) LOOP \
EXECUTE format('DROP INDEX %I.%I', '{pg_schema}', r.relname); END LOOP; END $ont$",
        name_array(&names),
        name_array(&types)
    ))
}

/// One `DO` block (R13): drop every `object_` and `link_` view of the
/// schema, every `idx_ont_` index whose name the schema no longer gives or
/// that is attached to the parent `heads` table instead of a partition,
/// and every `stat_ont_` statistics object whose name it no longer gives,
/// whose kinds hold ndistinct (`d`) or dependencies (`f`), that is bound
/// to the parent `heads` table, or whose `ont-stat:` comment tag does not
/// match the current prioritized expression list, so that the
/// `CREATE STATISTICS IF NOT EXISTS` after it makes the object anew with
/// the one kind mcv and current expression order on its partition.
fn cleanup_with_idx_tags(
    pg_schema: &str,
    indexes: &[String],
    idx_tags: &[(String, String)],
    stat_tags: &[(String, String)],
) -> String {
    let array = name_array::<String>;
    let idx_tag_check = if idx_tags.is_empty() {
        "false".to_string()
    } else {
        let names: Vec<String> = idx_tags.iter().map(|(n, _)| n.clone()).collect();
        let tags: Vec<String> = idx_tags.iter().map(|(_, t)| t.clone()).collect();
        format!(
            "NOT EXISTS (SELECT 1 FROM unnest({}, {}) AS want(name, tag) WHERE want.name = c.relname AND want.tag = pg_catalog.obj_description(c.oid, 'pg_class'))",
            array(&names),
            array(&tags)
        )
    };
    let stat_names: Vec<String> = stat_tags.iter().map(|(n, _)| n.clone()).collect();
    let tag_values: Vec<String> = stat_tags.iter().map(|(_, t)| t.clone()).collect();
    format!(
        "DO $ont$ DECLARE r record; BEGIN \
FOR r IN SELECT c.relname, c.relkind FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
WHERE n.nspname = '{pg_schema}' AND ((c.relkind = 'v' AND (c.relname LIKE 'object\\_%' OR c.relname LIKE 'link\\_%')) \
OR (c.relkind IN ('i', 'I') AND c.relname LIKE 'idx\\_ont\\_%' AND (c.relname <> ALL ({}) OR {idx_tag_check} OR EXISTS (SELECT 1 FROM pg_catalog.pg_index ix JOIN pg_catalog.pg_class t ON t.oid = ix.indrelid WHERE ix.indexrelid = c.oid AND t.relname = 'heads')))) LOOP \
IF r.relkind = 'v' THEN EXECUTE format('DROP VIEW %I.%I', '{pg_schema}', r.relname); \
ELSE EXECUTE format('DROP INDEX %I.%I', '{pg_schema}', r.relname); END IF; END LOOP; \
FOR r IN SELECT x.stxname FROM pg_catalog.pg_statistic_ext x JOIN pg_catalog.pg_namespace n ON n.oid = x.stxnamespace \
WHERE n.nspname = '{pg_schema}' AND x.stxname LIKE 'stat\\_ont\\_%' \
AND (x.stxname <> ALL ({}) OR 'd' = ANY (x.stxkind) OR 'f' = ANY (x.stxkind) OR EXISTS (SELECT 1 FROM pg_catalog.pg_class t WHERE t.oid = x.stxrelid AND t.relname = 'heads') \
OR NOT EXISTS (SELECT 1 FROM unnest({}, {}) AS want(name, tag) WHERE want.name = x.stxname AND want.tag = pg_catalog.obj_description(x.oid, 'pg_statistic_ext'))) LOOP \
EXECUTE format('DROP STATISTICS %I.%I', '{pg_schema}', r.stxname); END LOOP; END $ont$",
        array(indexes),
        array(&stat_names),
        array(&stat_names),
        array(&tag_values),
    )
}
