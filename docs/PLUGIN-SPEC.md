# o-mode Host Plugin Implementation Specification (`PLUGIN-SPEC.md`)

Executable specification to implement, install, and verify a live `o-mode` plugin and runtime adapter on any host environment.
Follow [`../AGENTS.md`](../AGENTS.md) for repo rules and invariants, [`../policy/ste-orwell.md`](../policy/ste-orwell.md) for the full built-in writing standard, and [`BOOTSTRAP.md`](BOOTSTRAP.md) for core and hub setup.

---

## Stage 0: Host Environment Auto-Detection Matrix

Before implementation, inspect the host OS, coding agent CLIs, and workspace to pick Group A or Group B.

### 0-1. OS, Container, and Coding CLI Detection

```bash
# Check OS, WSL2, and Docker
uname -s -m
grep -qi microsoft /proc/version 2>/dev/null && echo "ENV=WSL2" || echo "ENV=NATIVE"
docker compose version

# Check installed coding CLIs
for bin in grok codex omp pi hermes claude; do
  command -v "$bin" >/dev/null 2>&1 && echo "CLI_FOUND=$bin ($(command -v "$bin"))"
done
```

**Mandatory Policy Invariants (Enforce Everywhere)**:

- Never use `cursor` CLI. Map every `cursor` value to `grok` (Grok Build CLI).
- Never assign `claude` to default roles. Allow `claude` only when the human passes `--force-program`.
- Lock Grok model and effort by role:
  - `designer`: `claude-opus-5-5` / `medium`
  - All other Grok roles (`lead`, `planner`, `inquiry-resolver`, default) and `baton` defaults: `gemini-4-neon` / `high`
- Default Grok command: `grok --always-approve --sandbox disabled --trust` (`policy/programs.json`). ACP command: `grok agent --always-approve stdio`.
- Put `permission_mode = "always-approve"` and `follow_up_behavior = "steer"` under `[ui]` in `~/.grok/config.toml` (both WSL and Windows on WSL2 hosts).

### 0-2. Host Workspace Classification (Group A and Group B)

| Group | Host | Detection Signal | If Plugin Exists | If Plugin Absent |
|---|---|---|---|---|
| **Group A (Official 4)** | **Herdr** | `herdr` / `hc` / `hc.exe` or `<herdr-config>/programs.json` | Add `targets.herdr` in `~/.o-mode/local.json` -> `omode-core sync --apply && --check` -> verify hub bridge -> restart daemon | Implement and install `<herdr-config>/mods/o-mode`: `omode.cjs`, `state.cjs`, `hub-bridge.cjs`, `reap.cjs`, `docs/odoc.cjs`, `agent/roles/*.md` per Req 1–6 |
| **Group A (Official 4)** | **Paseo** | `paseo` or `~/.paseo/config.json` | Add `targets.paseo` -> `sync --apply && --check` -> verify `server/hub-bridge.ts` -> reload Paseo plugin | Implement and install `<paseo>/plugin/o-mode`: `server/omode.ts`, `server/issues.ts`, `server/o-doc.ts`, `server/hub-bridge.ts` per Req 1–6; register ACP `grok` in `~/.paseo/config.json` |
| **Group A (Official 4)** | **Loom** | `loom` or `~/.loom/loom.db` | Add `targets.loom` -> `sync --apply && --check` -> verify `loom hub inspect` and `sync` | Implement `src/hub_bridge.rs` with `SQLITE_OPEN_READ_ONLY` on `~/.loom/loom.db` + `loom hub inspect\|sync\|query\|unregister` (never alter `loom.db` schema) |
| **Group A (Official 4)** | **Orca** | `orca` or `omo` / `orca-omode` | Add `targets.orca` -> `sync --apply && --check` -> verify `omo hub status` | Implement and install `<orca-omode>`: `src/cli.ts`, `src/store.ts`, `src/coordinator.ts`, `src/questions.ts`, `src/documents.ts`, `src/hub-bridge.ts` per Req 1–6 |
| **Group B (Other)** | **tmux / Zellij / WezTerm** | `$TMUX` / `tmux`, `$ZELLIJ` / `zellij`, `$WEZTERM_PANE` / `wezterm` | Inspect `~/.local/bin/omode`, hub bridge, watcher, and viewer | Implement native pane/session `omode` CLI (`~/.local/bin/omode`), watcher (`omode-watch`), and local viewer (`127.0.0.1:<port>`) per Req 1–6 |
| **Group B (Other)** | **VS Code / IDE** | `$TERM_PROGRAM=vscode` or `code` CLI | Inspect extension/tasks and `omode` CLI | Implement VS Code extension (or `.vscode/tasks.json` + sidebar webview) and integrated-terminal `omode` CLI per Req 1–6 |
| **Group B (Other)** | **Pure Terminal CLI** | None of the above | Inspect `~/.local/bin/omode` | Implement multi-process/PTY `~/.local/bin/omode`, local state `~/.o-mode/runtime/cli/`, and local viewer (`127.0.0.1:<port>`) per Req 1–6 |

#### Group B Runtime URI and Sync Registration

`omode-hub` (`POST /api/v1/agents`, `GET /api/v1/cross-view`, `POST /api/v1/handoff`) accepts only schemes in `SUPPORTED_RUNTIMES` (`crates/omode-common/src/models.rs`).
For any Group B runtime (`tmux`, `zellij`, `wezterm`, `vscode`, `cli`):

1. Add `<tool>` to `SUPPORTED_RUNTIMES` in `crates/omode-common/src/models.rs` and update unit tests.
2. If static policy projection is needed, add a target in `crates/omode-common/src/policy.rs` (`TargetsConfig`) and `crates/omode-cli/src/sync.rs` (`plan_<tool>`, `--only`) per `BOOTSTRAP.md` Section 7-4.
3. Rebuild and reinstall `omode-core` (`CARGO_BUILD_JOBS=4 cargo build --release --workspace`) and restart `omode-hub` (`docker compose -f hub/compose.yml up -d --build`).
4. Keep machine paths, overrides, and secrets outside git in `~/.o-mode/local.json` and env vars.

---

## Built-In Writing Standard (STE-Orwell — Mandatory Plugin Contract)

Every `o-mode` plugin embeds this rule set directly. New machines need no external `ste-orwell` file.

- **Internal agent text** (plugin-generated prompts, briefs, `spawn` tasks, baton handovers, inter-agent messages, role bodies): generate and enforce compressed STE-Orwell English.
- **Human-facing text** (chat replies, `MOCK`/`DEC`/`RPT` docs, UI copy): write in the human's language with STE-Orwell rules.
- **Core rules (inline)**: active voice; short everyday words; one fact or instruction per sentence; no metaphors or filler; no `-ing` forms; <=20 words per procedure sentence, <=25 per description sentence; prefix unverified claims with `Hypothesis:` (Korean: `가설:`); keep code, commands, paths, IDs, screen labels, and human quotes verbatim; break any rule sooner than write awkward text.
- **Mandatory prompt injection**: every plugin MUST inject the built-in STE-Orwell block (canonical text in `policy/ste-orwell.md`) into every spawned agent prompt.
- **Copyright guard**: never copy text or dictionary entries from `ASD-STE100_ISSUE9.pdf`.

---

## Complete o-mode Plugin Contract (6 Mandatory Requirements)

Every `o-mode` plugin (Group A new build or Group B native build) MUST implement all 6 requirements below.

---

### Req 1. Agent Hierarchy and Lifecycle

#### 1-1. Roles and Gate

- Each session runs in one mode: `root` (1 per workspace, talks to human, dispatches workers), `worker` (reports to `parent` URI), or `off` (plain shell; plugin stays silent).
- `omode gate` exits `0` and prints `root` or `worker` in active `o-mode` sessions, or exits non-zero outside `o-mode`.

#### 1-2. `spawn` (Create Sub-Agent)

`omode spawn --as <role> --task "<task and done criteria>" [--issue <id>] [--todo <n[,m]>] [--cwd <dir>] [--parent <uri>]`

1. Load role definitions from `policy/roles.json` and `roles/<role>.md` (or `GET /api/v1/policy/roles`). Standard 8 roles: `lead`, `planner`, `designer`, `worker-easy`, `worker-mid`, `worker-high`, `reviewer`, `inquiry-resolver`.
2. Apply `policy/programs.json` command templates and Grok invariants:
   - Map `cursor` to `grok`.
   - For `grok`, lock `designer` to `--model claude-opus-5-5 --effort medium` and all other roles to `--model gemini-4-neon --effort high`, with `--always-approve --sandbox disabled --trust`.
   - Follow configured `codex` / `omp` defaults; never overwrite with `claude`.
3. Create the host execution unit (Herdr terminal, Paseo agent, tmux/Zellij/WezTerm pane, VS Code terminal, PTY process) and assign URI `<tool>://<host>/<id>`.
4. Bind `--issue` / `--todo` to the new agent URI as `doing`. With `--issue` alone, add 1 task TODO; with neither, create a new issue from the task title.
5. Register the agent via `POST /api/v1/agents` (`uri`, `role`, `program`, `model`, `effort`, `status="active"`, `parent_uri`, `project`).

#### 1-3. Inspect, Message, Keep, and Reap

| Command | Minimum Contract |
|---|---|
| `status` | Print parent-child tree from `root` (URI, role, program, model, status, assigned TODOs). |
| `send <target> <msg>` | Deliver a message to `<target>` so Grok `steer` injects mid-turn. |
| `read <target> [--lines N]` | Read recent terminal output from `<target>`. |
| `keep <target>` | Mark a resident agent exempt from auto-reap. |
| `reap [--dry]` | Terminate and remove idle workers that satisfy all reap conditions. |

**Auto-Reap Protection Rules**:

- **Never reap**: `root`, `lead` role, `keep`-marked agents, watcher, viewer, plain shells.
- **Reap only when all 4 hold for >=90s**:
  1. Zero assigned `todo` or `doing` items.
  2. Zero unanswered `ask` questions.
  3. Zero live child workers.
  4. State is `idle` or `finished` and >=90s elapsed since last sent message.
- Clean up exited or killed worker shells after 30s, and return any unfinished TODO to `parent` (or `root`) as `todo`.

---

### Req 2. `omode-hub` (`127.0.0.1:47721`) Primary Bridge and Offline Fallback

Use `omode-hub` REST API as the primary SSOT for all dynamic state (issues, TODOs, questions, docs, agents, baton logs).

#### 2-1. Client Contract

- Env vars:
  - `OMODE_HUB_URL`: default `http://127.0.0.1:47721`
  - `OMODE_HUB_TOKEN`: attach `Authorization: Bearer <token>` on every protected call
  - `OMODE_HUB_TIMEOUT_MS`: default `1500` (short timeout so agents never block)
  - `OMODE_HUB_DISABLE=1`: isolate unit tests from the live hub
- **Flush before exit**: one-shot CLI calls wait for queued async hub requests or timeout before exit.
- **Global ID safety**: never send local `id` counters on `POST /api/v1/issues` or `POST /api/v1/questions`; store and reuse hub-assigned IDs.
- **Doc answer order**: complete `POST /api/v1/docs` upsert before `POST /api/v1/docs/{id}/answers` to avoid `404` races.

#### 2-2. Required REST Endpoints

| Domain | Method and Path | Use |
|---|---|---|
| Embedded console & auth | `GET /console`, `GET /api/v1/auth/status` | Built-in web console UI and write/read auth state |
| Health & summary | `GET /api/v1/health`, `GET /api/v1/status` | SQLite WAL check, aggregate counts |
| Cross-view & handoff | `GET /api/v1/cross-view`, `POST /api/v1/handoff` | Multi-runtime view and handoff |
| Tracking & progress | `GET /api/v1/tracking`, `POST /api/v1/issues/{id}/todos/{n}/progress` | Reconciled TODO buckets, liveness alerts (`errored`/`stalled`/`unreported_idle`), sub-steps, and evidence |
| Native CLI hook ingest | `POST /api/v1/hooks/ingest` | Direct redacted CLI hook telemetry (`PreToolUse`/`PostToolUse`/`PostToolUseFailure`/`Stop`/`StopFailure`/`Notification`) |
| Real-time SSE stream | `GET /api/v1/events/stream`, `GET /api/v1/events` | Live event stream (`Last-Event-ID`/`after_id` replay, `resync`, 20s keepalive) |
| Static policy & sync | `GET/PUT /api/v1/policy/{roles\|baton\|programs}`, `GET /api/v1/sync/status`, `POST /api/v1/sync`, `POST /api/v1/check-public` | Policy validation/save, 4-tool drift preview/apply, public safety scan |
| Issues & TODOs | `GET/POST /api/v1/issues`, `PATCH /api/v1/issues/{id}`, `POST /api/v1/issues/{id}/todos`, `PATCH/DELETE /api/v1/issues/{id}/todos/{todo_id}` | Issue and TODO lifecycle (auto-close issue when all TODOs finish) |
| Questions & answers | `GET/POST /api/v1/questions`, `POST /api/v1/questions/{id}/answer` | Human choice questions and answers |
| Docs & answers | `GET/POST /api/v1/docs`, `GET /api/v1/docs/{id}`, `POST /api/v1/docs/{id}/answers` | `MOCK`/`DEC`/`RPT` docs and human decisions |
| Agents | `GET/POST/DELETE /api/v1/agents` (`?uri=...`), `GET /api/v1/agents/resolve?uri=...` | Register, query, and clean ghost agents |
| Baton log | `GET/POST /api/v1/baton/log` | Failover and quota switch log |

#### 2-2a. Tracking, Progress, Hook Ingest, and Real-Time SSE Contract (`#111`, `#118`)

- **Progress updates (`POST /api/v1/issues/{id}/todos/{n}/progress`)**:
  - Update `state`, `phase`, `progress_note`, `steps` (upsert or toggle by `id`/`text`), `summary`, `evidence` (merge `branch`, `commit`, `tests`, `files_changed`, `url`), `last_heartbeat`, `source` (`hook`, `push`, `passive`; default `push`), and `liveness` (`active`, `errored`, `stalled`, `unreported_idle`, `waiting_human`, `queued`, `completed`).
  - Enforce `hook > push > passive` telemetry precedence: `passive` polling never overwrites `push` or `hook` `progress_note`, ignores spinner noise, and never overrides fresh `hook` liveness within 300s.
  - Auto-close single-remaining-TODO issues when `state="done"` completes the last TODO.
- **Native CLI hook ingest (`POST /api/v1/hooks/ingest`)**:
  - Protected by D3 write auth (`Authorization: Bearer <token>` or `X-Omode-Token`) when `OMODE_HUB_TOKEN` is set.
  - Accept native hook payloads from Grok, Codex, and Claude (`event`/`hook_event_name`, `cli`, `agent_uri`/`agent`, `runtime`, `session_id`, `issue_id`, `todo_id`, `tool_name`, `tool_input`, `subagent_type`, `error`, `message`, `notification_type`, `timestamp`).
  - Supported canonical events: `PreToolUse`, `PostToolUse`, `PostToolUseFailure`, `Stop`, `StopFailure`, `StopCancelled`, `Notification`, `SessionStart`, `SessionEnd`, `UserPromptSubmit`. Reject unknown events with `400`.
  - Redact secrets server-side (private keys, Bearer/Basic tokens, URL credentials, API keys, PATs, JWTs, secret env/flag values) before any SQLite write or SSE emit.
  - Merge into matching active TODO (`issue_id`+`todo_id` or open `doing`/`ask` TODO assigned to the agent) and refresh matching `runtime_agents` row: `StopFailure` sets `liveness="errored"` and supersedes `progress_note`; `PreToolUse`/`PostToolUse`/`UserPromptSubmit`/`SessionStart` recover to `liveness="active"` and clear stale error evidence while they preserve explicit `push` notes; `Notification` sets `waiting_human`; `Stop`/`StopCancelled`/`SessionEnd` mark unfinished `doing` TODOs `unreported_idle`; subagent hooks (`subagent_type` set) never clobber parent liveness or `progress_note`.
  - Log a redacted `hook.ingest` event and publish SSE `event: hook.ingest`.
- **Reconciled tracking (`GET /api/v1/tracking?status=open|all&stale_sec=300`)**:
  - Group each issue into `working` (`doing` + `ask`), `remaining` (`todo`), and `done` buckets with counts.
  - Reconcile live agent heartbeats and error states to emit `errored_todos` (highest attention priority, `summary.errored_count`), `stalled_todos`, `unreported_idle_todos`, and `untracked_agents`.
- **Real-time SSE (`GET /api/v1/events/stream`)**:
  - Stream all hub mutations as Server-Sent Events (`text/event-stream`) with monotonic integer `id:` and `event: <kind>`.
  - Resume after disconnect via `Last-Event-ID` header or `?after_id=<id>` query parameter (up to `?limit=500`, max `1000`).
  - Emit `event: resync` (`reason: "gap_exceeded"` or `"lagged"`) when missed events exceed replay capacity; clients re-fetch REST state on `resync`.
  - Send `: keepalive` comment every 20 seconds so proxies and browsers keep the connection open.
  - Authenticate with `Authorization: Bearer <token>` or `?token=<token>` (for browser `EventSource`) when `OMODE_HUB_REQUIRE_READ_AUTH=1`. In default D3=2 mode (`OMODE_HUB_REQUIRE_READ_AUTH=0`), reads and SSE stay open while mutations require `OMODE_HUB_TOKEN`.

#### 2-3. Offline Fallback and Watcher Loop

1. **Offline fallback**: on hub error or timeout, never fail the task. Write to `~/.o-mode/runtime/<env>/state/` and continue.
2. **Recovery resync**: when the hub returns `200 OK`, push local delta via idempotent `POST` upserts.
3. **Background watcher (`omode-watch`)**:
   - Every 10–15s, scan live host agents and upsert `POST /api/v1/agents` (`seen_at`).
   - Delete dead ghost agents via `DELETE /api/v1/agents?uri=<percent-encoded-uri>`.
   - Run idle worker `reap` and return orphaned TODOs to `parent`.

---

### Req 3. Docs (`MOCK` / `DEC` / `RPT`) and Local Viewer

#### 3-1. Doc Generator and Checker (`odoc`)

- Three doc types:
  - `mockup` (`MOCK-001`): pre-implementation UI approval
  - `decision` (`DEC-001`): hard-to-revert or high-cost choices
  - `progress` (`RPT-001`): problem -> root cause -> fix -> before/after screenshots
- **Single self-contained HTML contract**:
  - Zero external CSS, JS, font, image links, or relative paths. Embed images as `data:image/png;base64,...`.
  - Put a 2-sentence `BLUF` below the title (result or recommendation + human action).
  - Mark facts (`class="fact"`) separately from judgments (`class="opinion"`).
  - One question per decision box, 2–4 options (1 recommended), radio controls, and a free-text `Other` field.
  - Built-in click-to-zoom lightbox on every image.
  - On `v2`/`v3`, place open decisions at the top and collapse decided items inside `<details>` below.
- **`odoc check <file>`**: reject unresolved `{{...}}`, external links, or wrong decision order; on pass, upsert via `POST /api/v1/docs`.

#### 3-2. Local Web Viewer (or IDE Panel) and Answer Delivery

Run a local web viewer on `127.0.0.1:<viewer-port>` (recommended default `47722`) or an IDE webview panel:

1. **Views**: issues & TODOs board, open questions (`Q`), docs (`MOCK`/`DEC`/`RPT`), live agent tree (`cross-view`).
2. **Submit flow**: save answer via `POST /api/v1/questions/{id}/answer` or `POST /api/v1/docs/{id}/answers`, then immediately `send` `[o-mode 답 Q<id>] ...` or `[o-mode <DOC-ID>] 답변 / D1: ...` to the owner (or `root`).
3. **Security**: bind strictly to `127.0.0.1`; never enable wildcard CORS (`*`).

---

### Req 4. Baton Quota and Failure Failover

Take over automatically when an agent hits rate limits, quota caps, or repeated errors.

1. Read `targetProvider` (`grok`), `defaultModel` (`gemini-4-neon`), `defaultEffort` (`high`), `table`, and `switchTemplate` from `policy/baton.json` (or `GET /api/v1/policy/baton`).
2. On limit or repeated failure:
   - Extract task context (issue, TODO, changed files, recent output summary).
   - Pick replacement model and effort from `table` (`designer`: `claude-opus-5-5` / `medium`; all others: `gemini-4-neon` / `high`).
   - Render `switchTemplate` and spawn a replacement `grok` agent with the same cwd, parent, and TODO.
3. Log the switch via `POST /api/v1/baton/log`:

```json
{
  "from": "<tool>://<host>/<old-id>",
  "to": "<tool>://<host>/<new-id>",
  "kind": "quota-fallback",
  "model": "gemini-4-neon",
  "effort": "high",
  "reason": "provider usage limit reached"
}
```

---

### Req 5. Parallel Collaboration (`merge-ci-flow`), Built-In STE-Orwell, and Prompt Injection

On every `spawn`, inject `roles/<role>.md` plus these 6 mandatory blocks into the initial prompt:

1. **Session identity and Questions-tab rule**: role (`root` / `worker`), self URI (`<tool>://<host>/<id>`), `parent` URI, issue & TODO IDs, close command (`omode todo done <issue> <todo>`), and the standing rule: never ask user decisions or approvals in terminal chat; ALWAYS register them in the Questions tab via `omode ask` (`--part`/`--opt`/`--rec`/`--doc`).
2. **Built-in STE-Orwell writing rules**: embed the prompt injection block from `policy/ste-orwell.md` directly so every spawned agent writes compressed STE-Orwell English internally and human-language STE-Orwell to people with zero external skill dependency.
3. **Parallel split (`merge-ci-flow`)**: split independent modules, crates, or UI/backend units across parallel workers: (a) commit shared contracts first, (b) run parallel workers on disjoint files in separate `git worktree` checkouts, (c) integrate hotspot files once in sequence at merge, and remove finished worktrees immediately.
4. **Planner context preservation**: unless a task is one indivisible item, `planner` delegates deep research, edits, checks, and review to workers and reviewers.
5. **Independent review**: require an independent `reviewer` before `main` merge, high-risk edits, or UI changes.
6. **Simplicity**: forbid unrequested parts, duplicate implementations, and duplicate state.

---

### Req 6. End-to-End Live Readiness Gate

Never declare setup complete after build or `/health` alone. Run and pass all 5 live gates:

| Gate | Required Check | Pass Bar |
|---|---|---|
| **1. Hub & policy** | `curl -fsS http://127.0.0.1:47721/api/v1/health` and `omode-core sync --check` | `ok=true`, `journal_mode="wal"`, `drift=0` (exit `0`) |
| **2. Live `root`** | Register current session as `root`, then run `omode-core hub cross-view` | Current session URI appears `active` in `agents_by_runtime` |
| **3. Real worker E2E** | Create 1 test issue -> 1 real worker `spawn` (no dry-run) -> verify `todo done` and parent report -> close issue and clean worker | Real process started, report received, issue closed, 0 ghost agents |
| **4. Local viewer** | Start local doc viewer (or IDE panel backend) and probe HTTP | `curl -fsS -o /dev/null -w '%{http_code}' http://127.0.0.1:<viewer-port>/` returns `200` |
| **5. Quick-start report** | Print human-ready usage guide | Includes (1) `spawn`/`status`/`issue`/`ask`/`odoc` commands, (2) shortcut or panel location, (3) viewer URL and hub URL, (4) pass evidence summary |

---

## Pre-Release Security and Quality Checks

- Keep machine paths, tokens, and local state (`~/.o-mode/local.json`, `~/.o-mode/runtime/`, `.state/`, `*.db`) outside git.
- After any `o-mode-core` edit, pass all 3 commands:

```bash
CARGO_BUILD_JOBS=4 cargo test --workspace
CARGO_BUILD_JOBS=4 cargo clippy --workspace --all-targets -- -D warnings
omode-core check-public --root /path/to/o-mode-core
```
