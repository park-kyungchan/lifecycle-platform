-- Carbon MF-06: Migration-proof, zero-SELECT, SECURITY DEFINER read diode for kcpalantir.tech.
-- ZERO DDL on schema `work` (safe during 48h schema-freeze.json soak).
-- ZERO views referencing `work.object_*` (zero pg_depend locks during work@55+ DROP VIEW cleanup).
-- Role `kcpalantir_ro` receives ONLY EXECUTE on kcpalantir_feed.read_snapshot() — ZERO SELECT on work.*.

DO $$
BEGIN
  IF NOT EXISTS (SELECT 1 FROM pg_catalog.pg_roles WHERE rolname = 'kcpalantir_ro') THEN
    -- Phase 1b binds this LOGIN role to the service identity via pg_hba.conf/pg_ident.conf peer auth.
    CREATE ROLE kcpalantir_ro LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION;
  END IF;
END
$$;

CREATE SCHEMA IF NOT EXISTS kcpalantir_feed;
REVOKE ALL ON SCHEMA kcpalantir_feed FROM PUBLIC;
GRANT USAGE ON SCHEMA kcpalantir_feed TO kcpalantir_ro;

CREATE OR REPLACE FUNCTION kcpalantir_feed.read_snapshot()
RETURNS jsonb
LANGUAGE plpgsql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
DECLARE
  v_now_epoch bigint := CAST(EXTRACT(EPOCH FROM pg_catalog.now()) AS bigint);
  v_1h bigint := v_now_epoch - 3600;
  v_6h bigint := v_now_epoch - 21600;
  v_14d bigint := v_now_epoch - 1209600;
  v_live_version bigint;
  v_heads bigint;
  v_history bigint;
  v_action_log bigint;
  v_max_seq bigint;
  v_floor_seq bigint;
  v_floor_14d_seq bigint;
  v_step bigint;
  v_probe bigint;
  v_probe_ts bigint;
  v_action_edits bigint;
  v_fn_calls bigint;
  v_schema_installs bigint;
  v_work_bytes bigint;
  v_active_holds bigint;
  v_open_findings bigint;
  v_intents_total bigint;
  v_object_counts jsonb;
  v_action_1h jsonb;
  v_action_6h jsonb;
  v_reviews_by_day jsonb;
  v_runs_recent jsonb;
  v_routes jsonb;
  v_top_provider text;
  v_top_pct integer;
  v_service_passes jsonb;
  v_sessions_count bigint;
  v_active_leads bigint;
  v_rules_synced bigint;
  v_owing_use bigint;
  v_resurrected_14d bigint;
  v_closed_14d bigint;
  v_resurrect_rate numeric;
  v_schema_counts jsonb;
BEGIN
  SELECT COALESCE(MAX(version), 0), COUNT(*)
    INTO v_live_version, v_schema_installs
    FROM work.schema_installs;

  SELECT jsonb_build_object(
    'object_type_count', CASE WHEN pg_catalog.jsonb_typeof(doc -> 'object_types') = 'object'
      THEN (SELECT COUNT(*) FROM pg_catalog.jsonb_object_keys(doc -> 'object_types')) ELSE NULL END,
    'link_type_count', CASE WHEN pg_catalog.jsonb_typeof(doc -> 'link_types') = 'object'
      THEN (SELECT COUNT(*) FROM pg_catalog.jsonb_object_keys(doc -> 'link_types')) ELSE NULL END,
    'action_type_count', CASE WHEN pg_catalog.jsonb_typeof(doc -> 'action_types') = 'object'
      THEN (SELECT COUNT(*) FROM pg_catalog.jsonb_object_keys(doc -> 'action_types')) ELSE NULL END,
    'actions_with_criteria', CASE WHEN pg_catalog.jsonb_typeof(doc -> 'action_types') = 'object'
      THEN (
        SELECT COUNT(*) FROM pg_catalog.jsonb_each(doc -> 'action_types') e
        WHERE CASE
          WHEN pg_catalog.jsonb_typeof(e.value -> 'submission_criteria') = 'array'
            THEN pg_catalog.jsonb_array_length(e.value -> 'submission_criteria') > 0
          ELSE false
        END
      ) ELSE NULL END,
    'function_count', CASE WHEN pg_catalog.jsonb_typeof(doc -> 'functions') = 'object'
      THEN (SELECT COUNT(*) FROM pg_catalog.jsonb_object_keys(doc -> 'functions')) ELSE NULL END,
    'view_count', CASE WHEN pg_catalog.jsonb_typeof(doc -> 'views') = 'object'
      THEN (SELECT COUNT(*) FROM pg_catalog.jsonb_object_keys(doc -> 'views')) ELSE NULL END,
    'grant_count', CASE
      WHEN pg_catalog.jsonb_typeof(doc -> 'grants') = 'array' THEN pg_catalog.jsonb_array_length(doc -> 'grants')
      WHEN pg_catalog.jsonb_typeof(doc -> 'grants') = 'object' THEN (SELECT COUNT(*) FROM pg_catalog.jsonb_object_keys(doc -> 'grants'))
      ELSE NULL
    END
  )
  INTO v_schema_counts
  FROM (
    SELECT pg_catalog.convert_from(bytes, 'UTF8')::jsonb AS doc
    FROM work.schema_installs
    WHERE version = v_live_version
    ORDER BY version DESC
    LIMIT 1
  ) s;

  SELECT COUNT(*) INTO v_heads FROM work.heads WHERE NOT retracted;
  SELECT COUNT(*) INTO v_history FROM work.history;
  -- O(1) live tuple estimate (no Seq Scan). On append-only work.action_log this tracks COUNT(*) closely
  -- without MAX(seq) sequence gaps (live-verified 2026-12-20: n_live_tup=101175 == COUNT(*), 0 dead).
  SELECT COALESCE(
    (SELECT n_live_tup::bigint
       FROM pg_catalog.pg_stat_user_tables
      WHERE schemaname = 'work' AND relname = 'action_log'),
    0
  ) INTO v_action_log;
  SELECT COUNT(*) INTO v_action_edits FROM work.action_edits;
  SELECT COUNT(*) INTO v_fn_calls FROM work.fn_calls;

  SELECT COALESCE(SUM(pg_catalog.pg_total_relation_size(c.oid)), 0)
    INTO v_work_bytes
    FROM pg_catalog.pg_class c
    JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
   WHERE n.nspname = 'work' AND c.relkind IN ('r', 'p');

  -- Strictly aggregate object counts (no raw JSONB fields emitted)
  SELECT jsonb_build_object(
    'intent',    COUNT(*) FILTER (WHERE type = 'intent'),
    'unit',      COUNT(*) FILTER (WHERE type = 'unit'),
    'merge',     COUNT(*) FILTER (WHERE type = 'merge'),
    'review',    COUNT(*) FILTER (WHERE type = 'review'),
    'install',   COUNT(*) FILTER (WHERE type = 'install'),
    'run',       COUNT(*) FILTER (WHERE type = 'run'),
    'check_run', COUNT(*) FILTER (WHERE type = 'check_run'),
    'finding',   COUNT(*) FILTER (WHERE type = 'finding'),
    'hold',      COUNT(*) FILTER (WHERE type = 'hold')
  )
  INTO v_object_counts
  FROM work.heads
  WHERE NOT retracted;

  SELECT COUNT(*) INTO v_active_holds
    FROM work.heads
   WHERE NOT retracted AND type = 'hold'
     AND (fields #>> '{lifted_at,value}') IS NULL;

  SELECT COUNT(*) INTO v_open_findings
    FROM work.heads
   WHERE NOT retracted AND type = 'finding'
     AND (fields #>> '{ended_at,value}') IS NULL;

  SELECT COUNT(*) INTO v_intents_total
    FROM work.heads
   WHERE NOT retracted AND type = 'intent'
     AND (fields #>> '{status,value}') IN ('draft', 'confirmed');

  -- Deterministic backward PK probe for 6h/14d lower-bound seq values (Zero DDL, avoids Seq Scan).
  -- Assumption (MEASURED 2026-12-20 across 101,175 rows): max (seq, submitted_at) inversion is 5s
  -- (42 inverted rows). A 300s (5-minute) backward margin gives 60x headroom over measured max
  -- inversion; it is a measured operational assumption, not an unconditional guarantee under future
  -- high-concurrency skew (evaluate a BRIN index on submitted_at if inversion widens).
  SELECT COALESCE(MAX(seq), 0) INTO v_max_seq FROM work.action_log;
  v_floor_seq := 1;
  v_floor_14d_seq := 1;
  IF v_max_seq > 0 THEN
    v_floor_seq := v_max_seq;
    v_step := 1024;
    LOOP
      v_probe := GREATEST(1, v_floor_seq - v_step);
      SELECT submitted_at INTO v_probe_ts
        FROM work.action_log
       WHERE seq <= v_probe
       ORDER BY seq DESC
       LIMIT 1;
      EXIT WHEN v_probe <= 1 OR v_probe_ts IS NULL OR v_probe_ts < (v_6h - 300);
      v_floor_seq := v_probe;
      v_step := v_step * 2;
    END LOOP;
    v_floor_seq := GREATEST(1, v_probe);

    v_floor_14d_seq := v_floor_seq;
    v_step := 1024;
    LOOP
      v_probe := GREATEST(1, v_floor_14d_seq - v_step);
      SELECT submitted_at INTO v_probe_ts
        FROM work.action_log
       WHERE seq <= v_probe
       ORDER BY seq DESC
       LIMIT 1;
      EXIT WHEN v_probe <= 1 OR v_probe_ts IS NULL OR v_probe_ts < (v_14d - 300);
      v_floor_14d_seq := v_probe;
      v_step := v_step * 2;
    END LOOP;
    v_floor_14d_seq := GREATEST(1, v_probe);
  END IF;

  -- Action log aggregates in a single PK-bounded Index Scan (no parameters/actor/request_id/failed emitted).
  -- Filters code = 'request_id_reused' (actual engine code) while preserving JSON key 'req_reused'.
  SELECT
    jsonb_build_object(
      'total',                COUNT(*) FILTER (WHERE submitted_at >= v_1h),
      'refused',              COUNT(*) FILTER (WHERE submitted_at >= v_1h AND outcome = 'refused'),
      'req_reused',           COUNT(*) FILTER (WHERE submitted_at >= v_1h AND code = 'request_id_reused'),
      'record_check_run',     COUNT(*) FILTER (WHERE submitted_at >= v_1h AND action_type = 'record_check_run'),
      'elapsed_ms_populated', COUNT(*) FILTER (WHERE submitted_at >= v_1h AND elapsed_ms IS NOT NULL),
      'p95_ms',               pg_catalog.percentile_cont(0.95) WITHIN GROUP (ORDER BY elapsed_ms)
                                FILTER (WHERE submitted_at >= v_1h AND elapsed_ms IS NOT NULL)
    ),
    jsonb_build_object(
      'total',            COUNT(*),
      'refused',          COUNT(*) FILTER (WHERE outcome = 'refused'),
      'req_reused',       COUNT(*) FILTER (WHERE code = 'request_id_reused'),
      'record_check_run', COUNT(*) FILTER (WHERE action_type = 'record_check_run')
    )
  INTO v_action_1h, v_action_6h
  FROM work.action_log
  WHERE seq >= v_floor_seq
    AND submitted_at >= v_6h;

  -- Daily review G1 compliance counts (no free-text comments emitted)
  SELECT COALESCE(jsonb_agg(row_to_json(t) ORDER BY t.day ASC), '[]'::jsonb)
    INTO v_reviews_by_day
    FROM (
      SELECT
        pg_catalog.substr(fields #>> '{started_at,value}', 1, 10) AS day,
        COUNT(*)::int AS total,
        COUNT(*) FILTER (WHERE (fields #>> '{unit,value}') IS NULL)::int AS unit_null,
        COUNT(*) FILTER (WHERE (fields #>> '{verdict,value}') = 'repair')::int AS repair,
        COUNT(*) FILTER (WHERE (fields #>> '{verdict,value}') = 'accept')::int AS accept
      FROM work.heads
      WHERE NOT retracted AND type = 'review'
        AND (fields #>> '{started_at,value}') ~ '^[0-9]{4}-[0-9]{2}-[0-9]{2}'
      GROUP BY 1
      ORDER BY 1 DESC
      LIMIT 14
    ) t;

  -- Quota routes: explicitly STRIP `remaining_units` (KRW balances) and `notes`!
  SELECT COALESCE(jsonb_agg(
    jsonb_build_object(
      'provider',      r.provider,
      'pool_kind',     r.pool_kind,
      'remaining_pct', r.remaining_pct,
      'tier_rank',     r.tier_rank,
      'expires_date',  r.expires_date
    ) ORDER BY r.tier_rank ASC, r.remaining_pct DESC
  ), '[]'::jsonb)
  INTO v_routes
  FROM (
    SELECT
      fields #>> '{provider,value}' AS provider,
      fields #>> '{pool_kind,value}' AS pool_kind,
      CASE
        WHEN (fields #>> '{remaining_pct,value}') ~ '^[0-9]+(\.[0-9]+)?$'
          THEN LEAST(100, GREATEST(0, pg_catalog.round(CAST(fields #>> '{remaining_pct,value}' AS numeric))::integer))
        ELSE 0
      END AS remaining_pct,
      CASE
        WHEN (fields #>> '{priority,value}') ~ '^[0-9]+(\.[0-9]+)?$'
          THEN LEAST(10, GREATEST(1, pg_catalog.round(CAST(fields #>> '{priority,value}' AS numeric))::integer))
        ELSE 1
      END AS tier_rank,
      CASE
        WHEN (fields #>> '{expires_at,value}') ~ '^[0-9]{4}-[0-9]{2}-[0-9]{2}'
          THEN pg_catalog.substr(fields #>> '{expires_at,value}', 1, 10)
        ELSE NULL
      END AS expires_date
    FROM work.heads
    WHERE NOT retracted AND type = 'credit_pool'
      AND (fields #>> '{provider,value}') IN ('agy', 'codex', 'claude', 'gcp-vertex-ai')
      AND (fields #>> '{pool_kind,value}') IN ('rolling_5h', 'rolling_7d', 'monthly_credit', 'subscription')
    ORDER BY tier_rank ASC, remaining_pct DESC
    LIMIT 20
  ) r;

  SELECT
    COALESCE((v_routes -> 0 ->> 'provider'), 'none'),
    COALESCE(CAST((v_routes -> 0 ->> 'remaining_pct') AS integer), 0)
  INTO v_top_provider, v_top_pct;

  SELECT jsonb_build_object(
    'total',          COUNT(*),
    'priced_settled', COUNT(*) FILTER (WHERE COALESCE(CAST(fields #>> '{settled_usd_micros,value}' AS bigint), 0) > 0),
    'xhigh_legacy',   COUNT(*) FILTER (WHERE (fields #>> '{effort,value}') = 'xhigh')
  )
  INTO v_runs_recent
  FROM work.heads
  WHERE NOT retracted AND type = 'run'
    AND (fields #>> '{started_at,value}') >= '2026-12-18T00:00:00Z';

  SELECT jsonb_build_object(
    'ap_deliver', COUNT(*) FILTER (WHERE (fields #>> '{service,value}') = 'ap-deliver.service'),
    'ont_backup', COUNT(*) FILTER (WHERE (fields #>> '{service,value}') = 'ont-backup.service')
  )
  INTO v_service_passes
  FROM work.heads
  WHERE NOT retracted AND type = 'service_pass';

  SELECT COUNT(*), COUNT(*) FILTER (WHERE (fields #>> '{state,value}') = 'running')
    INTO v_sessions_count, v_active_leads
    FROM work.heads
   WHERE NOT retracted AND type = 'agent_session';

  SELECT COUNT(*) INTO v_rules_synced
    FROM work.heads
   WHERE NOT retracted AND type = 'automation_rule';

  -- Opus S3 canonical owing_use predicate (matches sql_units_owing_use verbatim; excludes none: and retired/met intents)
  SELECT COUNT(*)
    INTO v_owing_use
    FROM work.heads u
    LEFT JOIN work.heads i
      ON i.type = 'intent'
     AND NOT i.retracted
     AND i.key = (u.fields #>> '{intent,value,native_key}')
   WHERE NOT u.retracted AND u.type = 'unit'
     AND (u.fields #>> '{state,value}') = 'merged'
     AND (u.fields #>> '{use,value}') IS NOT NULL
     AND (u.fields #>> '{use,value}') <> ''
     AND (u.fields #>> '{use,value}') NOT LIKE 'none:%'
     AND (u.fields #>> '{used_at,value}') IS NULL
     AND (i.key IS NULL OR (i.fields #>> '{status,value}') NOT IN ('met', 'retired'));

  -- Opus S3 14d finding resurrection counter-metric (PK-bounded Index Scan using v_floor_14d_seq)
  SELECT
    COUNT(*) FILTER (WHERE action_type IN ('reopen_finding', 'see_finding_again')),
    COUNT(*) FILTER (WHERE action_type IN ('close_finding', 'dismiss_finding'))
  INTO v_resurrected_14d, v_closed_14d
  FROM work.action_log
  WHERE outcome = 'applied'
    AND seq >= v_floor_14d_seq
    AND submitted_at >= v_14d;

  v_resurrect_rate := CASE
    WHEN v_closed_14d > 0 THEN LEAST(100.0, pg_catalog.round((v_resurrected_14d::numeric / v_closed_14d::numeric) * 100.0, 2))
    ELSE NULL
  END;

  RETURN jsonb_build_object(
    'live_version', v_live_version,
    'ontology_schema_counts', COALESCE(v_schema_counts, '{}'::jsonb),
    'work_schema_size_mb', pg_catalog.round((v_work_bytes::numeric / 1048576.0), 1),
    'core_tables', jsonb_build_object(
      'heads',           v_heads,
      'history',         v_history,
      'action_log',      v_action_log,
      'action_edits',    v_action_edits,
      'fn_calls',        v_fn_calls,
      'schema_installs', v_schema_installs
    ),
    'active_holds',           v_active_holds,
    'open_findings',          v_open_findings,
    'intents_total',          v_intents_total,
    'top_pool_provider',      v_top_provider,
    'top_pool_remaining_pct', v_top_pct,
    'quota_routes',           v_routes,
    'object_counts',          v_object_counts,
    'action_log_1h',          v_action_1h,
    'action_log_6h',          v_action_6h,
    'reviews_by_day',         v_reviews_by_day,
    'runs_since_12_18',       v_runs_recent,
    'service_passes',         v_service_passes,
    'rules_synced_rows',      v_rules_synced,
    'sessions_count',         v_sessions_count,
    'active_leads',           v_active_leads,
    'units_owing_use_count',  v_owing_use,
    'finding_resurrection_14d', jsonb_build_object(
      'resurrected_count', v_resurrected_14d,
      'closed_count',      v_closed_14d,
      'rate_pct',          v_resurrect_rate
    )
  );
END;
$$;

REVOKE ALL ON FUNCTION kcpalantir_feed.read_snapshot() FROM PUBLIC;
GRANT EXECUTE ON FUNCTION kcpalantir_feed.read_snapshot() TO kcpalantir_ro;
