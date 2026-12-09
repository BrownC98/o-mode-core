# AGENTS.md — o-mode-core Agent Guidelines

Shared rules for agents and developers in `o-mode-core`.
For initial setup on a new machine, follow [`docs/BOOTSTRAP.md`](docs/BOOTSTRAP.md).

## 1. Repository Role and Layout

`o-mode-core` is a Rust Cargo workspace that serves as the Single Source of Truth (SSOT) for `o-mode` static policy and dynamic runtime state across Herdr, Paseo, Loom, and Orca.

- `crates/omode-common`: static policy schema, local config (`~/.o-mode/local.json`) loader, `validate_policy`, domain models, standard runtime URIs (`herdr://`, `paseo://`, `loom://`, `orca://`).
- `crates/omode-hub`: single-owner SQLite WAL HTTP/JSON daemon (`axum`, `sqlx`, `migrations/0001_initial.sql`), bound to `127.0.0.1:47721`.
- `crates/omode-cli`: `omode-core` binary with `sync`, `migrate`, `hub`, and `check-public`.
- `policy/`: static SSOT files (`roles.json`, `baton.json`, `programs.json`, `ste-orwell.md`, `intro.md`) and local config template (`local.example.json`).
- `roles/*.md`: default role instructions (`lead`, `planner`, `designer`, `worker-easy`, `worker-mid`, `worker-high`, `reviewer`, `inquiry-resolver`).
- `hub/`: Docker hub files (`compose.yml`, `Dockerfile`).
- `docs/BOOTSTRAP.md`: platform bootstrap and new adapter runbook.
- `docs/PLUGIN-SPEC.md`: environment auto-detection matrix and 6-part `o-mode` plugin specification.

## 2. Core Policy Invariants

`validate_policy` in `crates/omode-common/src/policy.rs` enforces these rules. Never violate them in policy files or local overrides.

- Never use `cursor` CLI. `normalize_program` maps `cursor` to `grok` (Grok Build CLI).
- Roles take any program, model, and effort. Users and agents create, edit, and delete roles freely (`/api/v1/roles`, console `roles` tab).
- Lock `baton` defaults to Grok `gemini-4-neon` / `high`.
- Grok Build steering: set `permission_mode = "always-approve"` and `follow_up_behavior = "steer"` under `[ui]` in `~/.grok/config.toml` so inter-agent messages inject mid-turn at safe points.

## 3. Built-In Writing Standard (STE-Orwell)

`o-mode` embeds these writing rules directly. New machines need no external skill file. Full rules, Korean adaptation, and the plugin injection block live in [`policy/ste-orwell.md`](policy/ste-orwell.md).

- **Internal agent text** (`roles/*.md`, `AGENTS.md`, `docs/BOOTSTRAP.md`, `docs/PLUGIN-SPEC.md`, skills, briefs, `spawn` tasks, baton handovers, inter-agent messages): write compressed STE-Orwell English.
- **Human-facing text** (chat replies, user reports, `MOCK`/`DEC`/`RPT` docs, UI labels, `README.md` setup guide): write in the human's language with STE-Orwell rules.
- **Core rules**: active voice; short everyday words; one fact or instruction per sentence; no worn metaphors or filler; no `-ing` forms; <=20 words per procedure sentence, <=25 per description sentence; prefix unverified claims with `Hypothesis:` (Korean: `가설:`); keep code, commands, paths, identifiers, screen labels, and human quotes verbatim; break any rule sooner than write awkward text.
- **Plugin injection**: every `o-mode` plugin must inject the built-in STE-Orwell block from `policy/ste-orwell.md` into every spawned agent prompt.
- **Copyright guard**: never copy text or dictionary entries from `ASD-STE100_ISSUE9.pdf`.

## 4. Collaboration and Parallel Work Rules

- **Parallel first**: split independent modules, crates, or docs into parallel units instead of serial queues.
  1. Commit shared contracts (types, schemas, interfaces) first.
  2. Run parallel workers on disjoint files in separate `git worktree` checkouts.
  3. Integrate hotspot files (root `Cargo.toml`, `crates/omode-common`, `main.rs`) once in sequence at merge time.
- **Planner context preservation**: unless a task is one indivisible item that closes the issue, `planner` delegates deep research, edits, checks, and review to workers and reviewers.
- **Independent review**: an independent `reviewer` verifies done criteria and diffs before `main` merge.
- **Worktree cleanup**: inspect unmerged commits and artifacts, then remove finished `git worktree` checkouts immediately.
- **Simplicity**: add no unrequested parts, duplicate implementations, or duplicate state.

## 5. Public Repository Safety and Commit Rules

This repository is public. Never commit any item below in code, docs, tests, or git history:

- API keys, tokens, Bearer secrets, or private key blocks
- Personal or internal emails other than `@example.com`
- Non-loopback IPv4 addresses (allow only `127.0.0.1` and `0.0.0.0`) or internal hosts/domains
- Real user home paths (Unix, Windows, WSL mounts, WSL UNC paths)
- Runtime state or secret files (`.state/`, `backups/`, `*.db`, `*.db-wal`, `*.db-shm`, `local.json`, `*.local.json`, `.env*`, `*.pem`, `*.key`, `*.p12`, `*.pfx`)

Use placeholders only (`$HOME`, `~/.o-mode/local.json`, `http://127.0.0.1:47721`, `/path/to/...`, `/home/<user>/...`, `/mnt/c/Users/<username>/...`, `user@example.com`).
Store machine-specific extra forbidden terms outside git in `~/.o-mode/public-denylist.txt` (one term per line).

Commit and push gates:

- Run `omode-core check-public` and confirm **0 findings** before every commit and push.
- Set GitHub noreply identity for author and committer (`GIT_AUTHOR_NAME`, `GIT_AUTHOR_EMAIL`, `GIT_COMMITTER_NAME`, `GIT_COMMITTER_EMAIL`).

## 6. Standard Build, Test, and Check Commands

Use `CARGO_BUILD_JOBS=2` on memory-constrained WSL hosts to prevent OOM. Use `CARGO_BUILD_JOBS=4` on normal hosts.

```bash
# Build
CARGO_BUILD_JOBS=4 cargo build --release --workspace

# Unit and integration tests
CARGO_BUILD_JOBS=4 cargo test --workspace

# Lint (0 warnings)
CARGO_BUILD_JOBS=4 cargo clippy --workspace --all-targets -- -D warnings

# Public safety scan (0 findings required)
CARGO_BUILD_JOBS=4 cargo run --bin omode-core -- check-public
```

Start Docker hub and verify health:

```bash
docker compose -f hub/compose.yml up -d --build
curl -fsS http://127.0.0.1:47721/api/v1/health
```
