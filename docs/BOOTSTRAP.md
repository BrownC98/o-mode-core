# o-mode New Platform Bootstrap Runbook (`BOOTSTRAP.md`)

Runbook for agents to build `o-mode-core`, install or implement the host `o-mode` plugin, and verify live development readiness on macOS, Linux, or Windows/WSL2.

- Repository rules, invariants, and built-in STE-Orwell standard: [`../AGENTS.md`](../AGENTS.md), [`../policy/ste-orwell.md`](../policy/ste-orwell.md)
- Host environment plugin contract (6 mandatory parts): [`PLUGIN-SPEC.md`](PLUGIN-SPEC.md)

---

## 0. End-to-End Setup Flow (One-Shot Done Bar)

Never stop after CLI and hub installation. Pass all 4 stages below to complete setup.

1. **Auto-detect host (`PLUGIN-SPEC.md` Stage 0)**: detect OS (macOS, Linux, Windows/WSL2), coding CLIs (`grok`, `codex`, `omp`), and host workspace (Group A: Herdr, Paseo, Loom, Orca; Group B: tmux, Zellij, WezTerm, VS Code, pure CLI).
2. **Core setup (Sections 1–6)**: build and install `omode-core`, set `~/.grok/config.toml`, create `~/.o-mode/local.json`, start Docker `omode-hub`, run `omode-core sync`, and run `migrate` if legacy Herdr `.state` exists.
3. **Host plugin setup (Section 7, `PLUGIN-SPEC.md` Req 1–5)**:
   - Group A with a current plugin: run `sync --apply`, verify hub bridge links, and restart the daemon.
   - Group A without a plugin, or any Group B host: implement and install a plugin per all 6 requirements in [`PLUGIN-SPEC.md`](PLUGIN-SPEC.md), with built-in STE-Orwell prompt injection (`policy/ste-orwell.md`; no external skill file required).
4. **Live readiness E2E gate (Section 8, `PLUGIN-SPEC.md` Req 6)**: verify hub WAL, `sync --check` 0 drift, live `root` registration, real worker `spawn`/done/report/cleanup E2E, local doc viewer HTTP 200, and `check-public` 0 findings. Print ready-to-use commands and URLs.

---

## 1. Prerequisites

Check required tools before setup:

- **Rust 1.85+** (Cargo workspace, edition 2024)
- **Docker Engine + Docker Compose v2** (`docker compose`)
- **Git**
- **Grok Build CLI (`grok`)**
- **Host workspace**: official 4 tools (Herdr, Paseo, Loom, Orca) or Group B (tmux, Zellij, WezTerm, VS Code, terminal CLI)

```bash
rustc --version
cargo --version
docker compose version
git --version
grok --version
```

On Windows + WSL2, run Docker Engine and `omode-core` builds inside WSL2 Linux.

---

## 2. Clone and Install `omode-core`

Clone the repository, build release binaries, and install to `PATH`.
Use `CARGO_BUILD_JOBS=2` on memory-constrained WSL hosts.

```bash
git clone https://github.com/BrownC98/o-mode-core.git /path/to/o-mode-core
cd /path/to/o-mode-core

CARGO_BUILD_JOBS=4 cargo build --release --workspace

mkdir -p ~/.local/bin
install -m 0755 target/release/omode-core ~/.local/bin/omode-core
```

Add `~/.local/bin` and `OMODE_CORE_ROOT` to shell startup files (`~/.bashrc`, `~/.zshrc`) if absent:

```bash
export PATH="$HOME/.local/bin:$PATH"
export OMODE_CORE_ROOT="/path/to/o-mode-core"
omode-core --help
```

Outside the repo directory, pass `--repo-root /path/to/o-mode-core` or export `OMODE_CORE_ROOT=/path/to/o-mode-core` for `omode-core sync`.

---

## 3. Grok Build CLI Standard Config

`o-mode` uses `grok` (Grok Build CLI) instead of `cursor`.
Add this `[ui]` block to `~/.grok/config.toml` so inter-agent messages steer mid-turn:

```toml
[ui]
permission_mode = "always-approve"
follow_up_behavior = "steer"
```

- **Windows + WSL2**: apply identical `[ui]` settings to both WSL (`~/.grok/config.toml`) and Windows (`/mnt/c/Users/<username>/.grok/config.toml`).
- **Folder trust (`--trust`)**: `policy/programs.json` sets `grok --always-approve --sandbox disabled --trust` so new folders and `git worktree` checkouts never block on trust prompts.
- **ACP mode (Paseo, etc.)**: use `grok agent --always-approve stdio`.
- **Model invariants**: lock `designer` to `claude-opus-5-5` / `medium`, and all other Grok roles plus `baton` defaults to `gemini-4-neon` / `high`.

---

## 4. Machine-Local Config (`~/.o-mode/local.json`) and Env Vars

Keep machine-specific paths and overrides outside git in `~/.o-mode/local.json`.

```bash
mkdir -p ~/.o-mode
cp /path/to/o-mode-core/policy/local.example.json ~/.o-mode/local.json
```

### `~/.o-mode/local.json` Fields

| Field | Purpose |
|---|---|
| `backupDir` | Pre-write backup root for `omode-core sync --apply` (default `~/.o-mode/backups`) |
| `roleFilesDir` | Optional machine-local `<key>.md` role body overrides (fallback: repo `roles/*.md`) |
| `roleOverrides` | Global role overrides (for example local fast model for `worker-easy`); rejects Grok invariant violations |
| `targets.herdr` | `enabled`, `rolesDir`, `programsJson`, optional `stateDir`, `roleOverrides` |
| `targets.paseo` | `enabled`, `pluginDir`, `configs[]` (`host`: `"WSL"` or `"WIN"`, `configPath`, `grokCommand`), `roleOverrides` |
| `targets.loom` | `enabled`, `dbPath`, `includeDesigner` |
| `targets.orca` | `enabled`, `pluginDir`, `roleOverrides` |

Set `"enabled": false` for any absent tool.

### Hub and Security Env Vars and Files

Pass hub URL and auth token via CLI flags or env vars, never inside `local.json`.

- `OMODE_HUB_URL`: base hub URL (`--hub` default: `http://127.0.0.1:47721`).
- `OMODE_HUB_TOKEN`: optional shared secret. When set, the hub requires `Authorization: Bearer <token>` (or `X-Omode-Token`) on every route except `/api/v1/health`. CLI reads `--token` or this variable.
- `OMODE_CORE_ROOT`: repository root for `omode-core sync` (`--repo-root` takes priority).
- `OMODE_HERDR_STATE_DIR`: Herdr `.state` directory for `omode-core migrate` (`--state-dir` takes priority).
- `~/.o-mode/public-denylist.txt` (or `OMODE_DENYLIST_FILE` / `--denylist`): machine-specific forbidden terms, one per line (`#` comments allowed).

---

## 5. Docker Hub (`omode-hub`) Start and Checks

### Start

```bash
cd /path/to/o-mode-core

# Default loopback bind (127.0.0.1:47721)
docker compose -f hub/compose.yml up -d --build

# Optional: enable Bearer auth
OMODE_HUB_TOKEN="<your-strong-token>" docker compose -f hub/compose.yml up -d --build
```

### Why SQLite WAL Lives on Named Volume `omode_hub_data:/data`

`omode-hub` opens SQLite with `PRAGMA journal_mode=WAL`, `foreign_keys=ON`, and `busy_timeout=5000`.
SQLite WAL on Windows-WSL 9P bind mounts (`/mnt/c/...`) or network filesystems corrupts `-shm` shared memory and file locks.
`hub/compose.yml` stores the DB on Linux ext4 Named Volume `omode_hub_data:/data` and exposes only `127.0.0.1:47721:47721` to both WSL and Windows.

### Health and Auth Verification

```bash
# 1. Verify health JSON (ok=true, journal_mode="wal", foreign_keys=true, busy_timeout=5000)
curl -fsS http://127.0.0.1:47721/api/v1/health

# 2. Verify Docker built-in healthcheck (omode-hub --healthcheck)
docker inspect --format '{{.State.Health.Status}}' omode-hub
```

When `OMODE_HUB_TOKEN` is active, test auth rejection and acceptance:

```bash
# Unauthenticated call -> HTTP 401
curl -i http://127.0.0.1:47721/api/v1/issues

# Bearer token call -> HTTP 200
curl -fsS -H "Authorization: Bearer $OMODE_HUB_TOKEN" http://127.0.0.1:47721/api/v1/issues
```

---

## 6. Static Policy Sync and Legacy State Migration

### 6-1. Static Policy Sync (`omode-core sync`)

```bash
# 1. Preview drift
omode-core sync --dry-run

# 2. Back up (backupDir/<timestamp>/) and apply
omode-core sync --apply

# 3. Verify 0 drift (exit code 0)
omode-core sync --check
```

Filter targets with `--only herdr,paseo` (valid: `herdr`, `paseo`, `loom`, `orca`). Add `--json` for machine output.

### 6-2. Herdr `.state` Migration (`omode-core migrate`, Optional)

Run only on machines with legacy Herdr `.state/*.json` (`issues.json`, `questions.json`, `docs.json`, `baton.json`, `inquiry-intake.json`). Source files stay read-only.

```bash
# 1. Inspect source counts (no hub writes)
omode-core migrate --dry-run

# 2. Idempotent import (/api/v1/import/herdr-state)
omode-core migrate --apply

# 3. Lossless export diff check (0 diffs required)
omode-core migrate --verify
```

---

## 7. Host Plugin Setup and New Adapter Contract

Complete the host `o-mode` plugin after core and hub checks pass. Follow [`PLUGIN-SPEC.md`](PLUGIN-SPEC.md).

### 7-1. Environment Branches

- **Group A (Herdr, Paseo, Loom, Orca) with plugin**: run `omode-core sync --apply && omode-core sync --check`, verify `OMODE_HUB_URL=http://127.0.0.1:47721` bridge links, and restart watcher/daemon.
- **Group A without plugin**: implement and install the 6 mandatory contracts from [`PLUGIN-SPEC.md`](PLUGIN-SPEC.md) inside that tool's extension format.
- **Group B (tmux, Zellij, WezTerm, VS Code, pure CLI)**: implement and install native `omode` CLI, background watcher, and local doc viewer (or IDE panel) per [`PLUGIN-SPEC.md`](PLUGIN-SPEC.md), then connect via Sections 7-2 to 7-4.

### 7-2. Standard Runtime URI Format

Every agent uses `<tool>://<host>/<id>` (for example `herdr://win/t101`, `paseo://wsl/a1`, `loom://local/n1`, `orca://main/wt-1`).

- `SUPPORTED_RUNTIMES` in `crates/omode-common/src/models.rs` currently allows `herdr`, `paseo`, `loom`, and `orca`.
- For a new host (`tmux`, `zellij`, `wezterm`, `vscode`, `cli`), add `<tool>` to `SUPPORTED_RUNTIMES`, update unit tests in `crates/omode-common/src/models.rs`, and rebuild `omode-core` and Docker `omode-hub`.

### 7-3. Hub REST API Bridge Contract and Local Fallback

Bridges call these hub routes first (add `Authorization: Bearer <token>` when `OMODE_HUB_TOKEN` is set):

| Domain | Method and Path |
|---|---|
| Health (no auth) | `GET /api/v1/health` |
| Hub summary | `GET /api/v1/status` |
| Cross-runtime view | `GET /api/v1/cross-view` (`?runtime=...&status=...&project=...`) |
| Cross-runtime handoff | `POST /api/v1/handoff` |
| Reconciled tracking | `GET /api/v1/tracking` (`?status=open\|all\|closed&stale_sec=300`) |
| Native CLI hook ingest | `POST /api/v1/hooks/ingest` |
| Static policy | `GET /api/v1/policy/{roles\|baton\|programs}` |
| Issues CRUD | `GET / POST /api/v1/issues`, `GET / PATCH /api/v1/issues/{id}` |
| TODOs CRUD & progress | `POST /api/v1/issues/{id}/todos`, `POST / PATCH / DELETE /api/v1/issues/{id}/todos/{todo_id}`, `POST /api/v1/issues/{id}/todos/{todo_id}/progress` |
| Questions | `GET / POST /api/v1/questions`, `GET /api/v1/questions/{id}`, `POST /api/v1/questions/{id}/answer` |
| Docs and answers | `GET / POST /api/v1/docs`, `GET /api/v1/docs/{id}`, `GET / POST /api/v1/docs/{id}/answers` |
| Baton log | `GET / POST /api/v1/baton` (alias `/api/v1/baton/log`), `DELETE /api/v1/baton/{id}` |
| Inquiry history | `GET / POST /api/v1/inquiries` (alias `/api/v1/inquiries/seen`), `DELETE /api/v1/inquiries/{iid}` |
| Runtime agents | `GET / POST / DELETE /api/v1/agents` (`DELETE`: `?uri=...` or `/api/v1/agents/{*uri}`), `GET /api/v1/agents/resolve?uri=...` |
| Audit events & SSE | `GET /api/v1/events` (`?limit=...&kind=...`), `GET /api/v1/events/stream` (`Last-Event-ID`/`?after_id=...`) |
| State snapshot | `POST /api/v1/import/herdr-state`, `GET /api/v1/export/herdr-state` |

**Offline local fallback pattern**:

1. Request `OMODE_HUB_URL` first with a short timeout (default 1.5s), and `flush` queued requests before CLI exit.
2. On connection error or timeout, never block work; read and write local cache `~/.o-mode/runtime/<env>/state/`.
3. Once the hub returns `200 OK`, sync local changes via idempotent `POST` upserts or snapshot import.

### 7-4. Add a Sync Target in `crates/omode-cli/src/sync.rs`

1. Add `<Tool>Target` to `TargetsConfig` in `crates/omode-common/src/policy.rs` and document it in `policy/local.example.json`.
2. Implement `plan_<tool>(policy, target) -> Result<Vec<PlannedOp>>` in `crates/omode-cli/src/sync.rs`. Call `normalize_program` and `validate_role_invariants` on every override, and reuse `plan_file_write`.
3. Add the adapter name to `--only` validation and dispatch in `run_sync`.
4. Add a `TempDir` integration test (`dry-run` -> `apply` with backup -> `check` with `drift=0`) in `crates/omode-cli/tests/cli_integration.rs`.
5. Pass `cargo test --workspace`, `cargo clippy --workspace --all-targets -- -D warnings`, and `omode-core check-public`.

---

## 8. Final Smoke and Live Readiness E2E Gate

Run both the core smoke suite and the 4 live readiness checks before you report setup complete.

### 8-1. Core, Hub, and Policy Smoke

```bash
# 1. Verify CLI install
omode-core --help

# 2. Verify Docker hub health and SQLite WAL (ok=true, journal_mode=wal)
curl -fsS http://127.0.0.1:47721/api/v1/health

# 3. Verify CLI-to-hub auth and summary
omode-core hub health
omode-core hub status

# 4. Verify 0 policy drift across active targets
omode-core sync --check

# 5. Verify 0 public safety findings
omode-core check-public --root /path/to/o-mode-core
```

### 8-2. Live Readiness Gate (`PLUGIN-SPEC.md` Req 6)

1. **Live `root` registration**: register the current session as `root`, then confirm its URI appears `active` in `omode-core hub cross-view`.
2. **Real worker E2E round-trip**: create 1 test issue, run 1 real worker `spawn` (no dry-run), verify `todo done` and parent report receipt, then close the test issue and clean up the worker.
3. **Local doc viewer HTTP 200**: start the local viewer (or IDE panel backend) and confirm `curl -fsS -o /dev/null -w '%{http_code}' http://127.0.0.1:<viewer-port>/` returns `200`.
4. **Quick-start summary**: print ready-to-use commands (`spawn`, `status`, `issue`, `ask`, `odoc`), shortcut or panel location, local viewer URL, hub URL, and pass evidence.
