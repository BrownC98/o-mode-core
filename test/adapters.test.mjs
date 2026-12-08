import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { runSync } from "../bin/omode-sync.mjs";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

function makeTempFixture(t) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "omode-core-test-"));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));

  // Herdr fixture
  const herdrRoles = path.join(dir, "herdr", "roles");
  fs.mkdirSync(herdrRoles, { recursive: true });
  fs.writeFileSync(path.join(herdrRoles, "planner.md"), "---\nname: 기획자\nprogram: cursor\nmodel: claude-opus-5-5\n---\nold\n");
  const herdrPrograms = path.join(dir, "herdr", "programs.json");
  fs.writeFileSync(
    herdrPrograms,
    JSON.stringify({
      programs: {
        grok: { name: "Grok Build", run: ["grok", "--always-approve"] },
        cursor: { name: "Cursor", run: ["cursor-agent", "--force"] },
      },
    }),
  );

  // Paseo fixture
  const paseoPlugin = path.join(dir, "paseo", "plugin");
  fs.mkdirSync(path.join(paseoPlugin, "docs", "roles"), { recursive: true });
  fs.mkdirSync(path.join(paseoPlugin, "agent", "roles"), { recursive: true });
  fs.writeFileSync(
    path.join(paseoPlugin, "docs", "roles", "profiles.json"),
    JSON.stringify([
      { name: "기획자", provider: "cursor", model: "claude-opus-5-5", ids: { WIN: "win-p", WSL: "wsl-p" } },
    ]),
  );
  fs.writeFileSync(
    path.join(paseoPlugin, "docs", "roles", "baton-switch.json"),
    JSON.stringify({ cursorProfile: "Cursor", switchTemplate: "custom-template", skip: [] }),
  );
  const paseoCfg = path.join(dir, "paseo", "home", "config.json");
  fs.mkdirSync(path.dirname(paseoCfg), { recursive: true });
  fs.writeFileSync(path.join(paseoCfg), JSON.stringify({ daemon: { agentProfiles: [] }, agents: { providers: {} } }));

  // Loom SQLite fixture
  const loomDbPath = path.join(dir, "loom", "loom.db");
  fs.mkdirSync(path.dirname(loomDbPath), { recursive: true });
  const db = new DatabaseSync(loomDbPath);
  db.exec("CREATE TABLE settings (id INTEGER PRIMARY KEY, value TEXT NOT NULL);");
  db.prepare("INSERT INTO settings (id, value) VALUES (1, ?)").run(
    JSON.stringify({ theme: "system", alwaysOn: { oMode: true } }),
  );
  db.close();

  // Orca fixture
  const orcaDir = path.join(dir, "orca");
  fs.mkdirSync(path.join(orcaDir, "src"), { recursive: true });
  fs.mkdirSync(path.join(orcaDir, "roles"), { recursive: true });
  fs.writeFileSync(path.join(orcaDir, "src", "jobs.ts"), "export const jobs = {};\n");

  const configPath = path.join(dir, "local.json");
  fs.writeFileSync(
    configPath,
    JSON.stringify({
      backupDir: path.join(dir, "backups"),
      roleOverrides: {
        "worker-easy": { program: "omp", model: "fast-model", effort: "high" },
      },
      targets: {
        herdr: { enabled: true, rolesDir: herdrRoles, programsJson: herdrPrograms },
        paseo: {
          enabled: true,
          pluginDir: paseoPlugin,
          configs: [{ host: "WSL", configPath: paseoCfg, grokCommand: ["grok", "agent", "stdio"] }],
        },
        loom: { enabled: true, dbPath: loomDbPath, includeDesigner: true },
        orca: { enabled: true, pluginDir: orcaDir },
      },
    }),
  );

  return { dir, configPath, herdrRoles, herdrPrograms, paseoPlugin, paseoCfg, loomDbPath, orcaDir };
}

test("omode-sync dry-run, apply with backups, and check across all 4 adapters", (t) => {
  const fx = makeTempFixture(t);

  // 1. Dry-run detects drift without modifying files
  const dry = runSync({ repoRoot: REPO_ROOT, configPath: fx.configPath, mode: "dry-run" });
  assert.ok(dry.changedCount > 0);
  assert.equal(dry.backupRoot, null);
  assert.match(fs.readFileSync(path.join(fx.herdrRoles, "planner.md"), "utf8"), /program: cursor/);

  // 2. Check fails while drift exists
  const checkBefore = runSync({ repoRoot: REPO_ROOT, configPath: fx.configPath, mode: "check" });
  assert.equal(checkBefore.ok, false);

  // 3. Apply writes all targets and backs up existing files
  const applied = runSync({ repoRoot: REPO_ROOT, configPath: fx.configPath, mode: "apply" });
  assert.equal(applied.ok, true);
  assert.ok(applied.backupRoot && fs.existsSync(applied.backupRoot));

  // Verify Herdr projection
  const herdrPlanner = fs.readFileSync(path.join(fx.herdrRoles, "planner.md"), "utf8");
  assert.match(herdrPlanner, /program: grok/);
  assert.match(herdrPlanner, /model: gemini-4-neon/);
  assert.match(herdrPlanner, /effort: high/);
  const herdrDesigner = fs.readFileSync(path.join(fx.herdrRoles, "designer.md"), "utf8");
  assert.match(herdrDesigner, /model: claude-opus-5-5/);
  assert.match(herdrDesigner, /effort: medium/);
  const progs = JSON.parse(fs.readFileSync(fx.herdrPrograms, "utf8"));
  assert.deepEqual(progs.programs.cursor.run, ["grok", "--always-approve"]);

  // Verify Paseo projection (preserves IDs + adds Grok Build profile + updates baton switch)
  const paseoProfiles = JSON.parse(fs.readFileSync(path.join(fx.paseoPlugin, "docs", "roles", "profiles.json"), "utf8"));
  const plannerProfile = paseoProfiles.find((p) => p.name === "기획자");
  assert.equal(plannerProfile.provider, "grok");
  assert.equal(plannerProfile.model, "gemini-4-neon");
  assert.equal(plannerProfile.thinkingOptionId, "high");
  assert.deepEqual(plannerProfile.ids, { WIN: "win-p", WSL: "wsl-p" });

  const paseoBaton = JSON.parse(fs.readFileSync(path.join(fx.paseoPlugin, "docs", "roles", "baton-switch.json"), "utf8"));
  assert.equal(paseoBaton.targetProvider, "grok");
  assert.equal(paseoBaton.switchTemplate, "custom-template");

  const paseoHomeCfg = JSON.parse(fs.readFileSync(fx.paseoCfg, "utf8"));
  assert.ok(paseoHomeCfg.agents.providers.grok);
  assert.ok(paseoHomeCfg.daemon.agentProfiles.some((p) => p.name === "Grok Build" && p.provider === "grok"));

  // Verify Loom SQLite projection (preserves other settings)
  const db = new DatabaseSync(fx.loomDbPath, { readOnly: true });
  const row = db.prepare("SELECT value FROM settings WHERE id = 1").get();
  db.close();
  const loomSettings = JSON.parse(row.value);
  assert.equal(loomSettings.theme, "system");
  assert.equal(loomSettings.alwaysOn.oMode, true);
  assert.equal(loomSettings.roles.find((r) => r.name === "총괄").agent, null);
  assert.equal(loomSettings.roles.find((r) => r.name === "코디").agent, "grok");
  assert.equal(loomSettings.roles.find((r) => r.name === "코디").model, "gemini-4-neon");
  assert.equal(loomSettings.roles.find((r) => r.name === "디자이너").model, "claude-opus-5-5");
  assert.equal(loomSettings.roles.find((r) => r.name === "검토자").model, "gpt-6.2-sol");

  // Verify Orca projection
  const orcaJobs = fs.readFileSync(path.join(fx.orcaDir, "src", "jobs.ts"), "utf8");
  assert.match(orcaJobs, /planner: \{ program: 'grok', model: 'gemini-4-neon', effort: 'high' \}/);
  assert.match(orcaJobs, /designer: \{ program: 'grok', model: 'claude-opus-5-5', effort: 'medium' \}/);

  // 4. Check passes with 0 drift after apply
  const checkAfter = runSync({ repoRoot: REPO_ROOT, configPath: fx.configPath, mode: "check" });
  assert.equal(checkAfter.ok, true);
  assert.equal(checkAfter.changedCount, 0);
});
