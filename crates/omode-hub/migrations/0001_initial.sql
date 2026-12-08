CREATE TABLE IF NOT EXISTS meta (
    key TEXT PRIMARY KEY,
    value_json TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS issues (
    id INTEGER PRIMARY KEY,
    title TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'open',
    by_agent TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    closed_at TEXT,
    all_done INTEGER,
    extra_json TEXT
);

CREATE TABLE IF NOT EXISTS todos (
    issue_id INTEGER NOT NULL REFERENCES issues(id) ON DELETE CASCADE,
    n INTEGER NOT NULL,
    text TEXT NOT NULL,
    agent TEXT,
    state TEXT NOT NULL DEFAULT 'todo',
    qid INTEGER,
    dropped INTEGER,
    from_agent TEXT,
    from_state TEXT,
    updated_at TEXT NOT NULL,
    extra_json TEXT,
    PRIMARY KEY (issue_id, n)
);
CREATE INDEX IF NOT EXISTS idx_todos_agent_state ON todos(agent, state);

CREATE TABLE IF NOT EXISTS questions (
    id INTEGER PRIMARY KEY,
    status TEXT NOT NULL DEFAULT 'open',
    ref TEXT,
    from_agent TEXT,
    text TEXT NOT NULL,
    opts_json TEXT,
    rec INTEGER,
    parts_json TEXT,
    issue_id INTEGER,
    todo_n INTEGER,
    doc TEXT,
    docs_json TEXT,
    draft_files_json TEXT,
    answer_json TEXT,
    created_at TEXT NOT NULL,
    answered_at TEXT,
    extra_json TEXT
);
CREATE INDEX IF NOT EXISTS idx_questions_status ON questions(status);

CREATE TABLE IF NOT EXISTS docs (
    path TEXT PRIMARY KEY,
    doc_id TEXT,
    kind TEXT,
    title TEXT,
    state TEXT,
    version INTEGER,
    open_json TEXT,
    author TEXT,
    owner TEXT,
    project TEXT,
    checked_json TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    last_answer_json TEXT,
    extra_json TEXT
);
CREATE INDEX IF NOT EXISTS idx_docs_doc_id ON docs(doc_id);

CREATE TABLE IF NOT EXISTS doc_answers (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    doc_path TEXT NOT NULL REFERENCES docs(path) ON DELETE CASCADE,
    doc_id TEXT,
    to_agent TEXT,
    text TEXT NOT NULL,
    by_agent TEXT,
    answered_at TEXT NOT NULL,
    dedup_key TEXT UNIQUE
);
CREATE INDEX IF NOT EXISTS idx_doc_answers_doc_path ON doc_answers(doc_path);

CREATE TABLE IF NOT EXISTS baton_log (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    at TEXT NOT NULL,
    from_agent TEXT,
    to_agent TEXT,
    kind TEXT,
    model TEXT,
    effort TEXT,
    reason TEXT,
    file TEXT,
    steps_json TEXT,
    extra_json TEXT,
    dedup_key TEXT UNIQUE
);
CREATE INDEX IF NOT EXISTS idx_baton_log_at ON baton_log(at);

CREATE TABLE IF NOT EXISTS inquiries_seen (
    iid TEXT PRIMARY KEY,
    status TEXT NOT NULL,
    reason TEXT,
    at TEXT,
    o_issue INTEGER,
    terminal TEXT,
    title TEXT,
    labels_json TEXT,
    url TEXT,
    attachments_json TEXT,
    extra_json TEXT,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS runtime_agents (
    uri TEXT PRIMARY KEY,
    runtime TEXT NOT NULL,
    address TEXT,
    role TEXT,
    program TEXT,
    model TEXT,
    effort TEXT,
    status TEXT,
    parent_uri TEXT,
    project TEXT,
    meta_json TEXT,
    seen_at TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_runtime_agents_runtime ON runtime_agents(runtime);

CREATE TABLE IF NOT EXISTS events (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    kind TEXT NOT NULL,
    entity_type TEXT,
    entity_id TEXT,
    actor TEXT,
    payload_json TEXT,
    created_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_events_kind_id ON events(kind, id);
