PRAGMA application_id = 1330533459;
PRAGMA user_version = 2;
CREATE TABLE schema_installs (
 version INTEGER PRIMARY KEY,
 sha256 TEXT COLLATE BINARY NOT NULL,
 bytes BLOB NOT NULL,
 installed_at INTEGER NOT NULL,
 source_repository TEXT,
 source_commit TEXT,
 source_path TEXT,
 principal TEXT,
 host TEXT,
 role TEXT,
 client TEXT,
 plan_sha256 TEXT,
 request TEXT
);
CREATE TABLE history (
 sequence INTEGER PRIMARY KEY AUTOINCREMENT,
 type TEXT COLLATE BINARY NOT NULL,
 key TEXT COLLATE BINARY NOT NULL,
 revision TEXT COLLATE BINARY NOT NULL,
 source_revision TEXT NOT NULL,
 observed_at INTEGER NOT NULL,
 fresh_until INTEGER NOT NULL,
 change TEXT COLLATE BINARY NOT NULL
  CHECK(change IN ('initial','correction','backfill','update','refresh','retraction')),
 supersedes TEXT,
 coverage TEXT COLLATE BINARY NOT NULL CHECK(coverage IN ('partial','complete')),
 fields TEXT NOT NULL CHECK(json_valid(fields) AND json_type(fields)='object'),
 lineage TEXT NOT NULL CHECK(json_valid(lineage)),
 ingested_at INTEGER NOT NULL,
 schema_version INTEGER NOT NULL REFERENCES schema_installs(version),
 UNIQUE(type, key, revision)
);
CREATE TABLE heads (
 type TEXT COLLATE BINARY NOT NULL,
 key TEXT COLLATE BINARY NOT NULL,
 fields TEXT NOT NULL CHECK(json_valid(fields) AND json_type(fields)='object'),
 revision TEXT COLLATE BINARY NOT NULL,
 sequence INTEGER NOT NULL UNIQUE REFERENCES history(sequence),
 scope TEXT NOT NULL CHECK(json_valid(scope)),
 retracted INTEGER NOT NULL CHECK(retracted IN (0,1)),
 PRIMARY KEY(type, key)
) WITHOUT ROWID;
CREATE TABLE action_log (
 seq INTEGER PRIMARY KEY AUTOINCREMENT,
 action_id TEXT COLLATE BINARY UNIQUE,
 action_type TEXT COLLATE BINARY NOT NULL,
 domain TEXT COLLATE BINARY NOT NULL,
 schema_domain TEXT COLLATE BINARY NOT NULL,
 schema_version INTEGER NOT NULL REFERENCES schema_installs(version),
 actor TEXT NOT NULL CHECK(json_valid(actor)),
 submitted_at INTEGER NOT NULL,
 parameters TEXT NOT NULL CHECK(json_valid(parameters)),
 basis TEXT NOT NULL CHECK(json_valid(basis)),
 edits TEXT NOT NULL CHECK(json_valid(edits)),
 outcome TEXT COLLATE BINARY NOT NULL CHECK(outcome IN ('applied','refused')),
 code TEXT,
 failed TEXT CHECK(failed IS NULL OR json_valid(failed)),
 request_id TEXT,
 elapsed_ms INTEGER,
 functions TEXT NOT NULL DEFAULT '[]' CHECK(json_valid(functions) AND json_type(functions)='array'),
 CHECK(domain = schema_domain),
 CHECK((outcome='applied' AND action_id IS NOT NULL AND code IS NULL AND failed IS NULL)
    OR (outcome='refused' AND action_id IS NULL AND code IS NOT NULL AND edits='[]'))
);
CREATE TABLE action_edits (
 action_seq INTEGER NOT NULL REFERENCES action_log(seq),
 ordinal INTEGER NOT NULL CHECK(ordinal >= 0),
 history_sequence INTEGER NOT NULL UNIQUE REFERENCES history(sequence),
 PRIMARY KEY(action_seq, ordinal)
) WITHOUT ROWID;
CREATE TABLE fn_calls (
 seq INTEGER PRIMARY KEY AUTOINCREMENT,
 function TEXT COLLATE BINARY NOT NULL,
 kind TEXT COLLATE BINARY NOT NULL CHECK(kind IN ('program','sql')),
 schema_version INTEGER NOT NULL REFERENCES schema_installs(version),
 schema_sha256 TEXT COLLATE BINARY NOT NULL,
 text_sha256 TEXT COLLATE BINARY NOT NULL,
 actor TEXT NOT NULL CHECK(json_valid(actor)),
 called_at INTEGER NOT NULL,
 parameters_sha256 TEXT COLLATE BINARY NOT NULL,
 outcome TEXT COLLATE BINARY NOT NULL CHECK(outcome IN ('answered','refused')),
 code TEXT,
 answer TEXT CHECK(answer IS NULL OR json_valid(answer)),
 answer_sha256 TEXT COLLATE BINARY,
 elapsed_ms INTEGER NOT NULL,
 action_seq INTEGER,
 CHECK((outcome='answered' AND code IS NULL AND answer_sha256 IS NOT NULL)
    OR (outcome='refused' AND code IS NOT NULL AND answer IS NULL AND answer_sha256 IS NULL))
);
CREATE INDEX IF NOT EXISTS fn_calls_by_call ON fn_calls(function, parameters_sha256, seq);
CREATE INDEX IF NOT EXISTS action_log_by_outcome_seq ON action_log(outcome, seq DESC);
