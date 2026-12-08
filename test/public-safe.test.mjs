import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { loadExtraDenylist, scanDirectory } from "../scripts/check-public-safe.mjs";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

test("check-public-safe detects secrets, private IPs, home paths, forbidden files, and local denylist terms", (t) => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "omode-public-safe-"));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));

  const fakeToken = "gho_" + "A".repeat(28);
  const fakeIp = ["192", "168", "1", "42"].join(".");
  const fakeUnixPath = "/" + "home" + "/alice/secret";
  const fakeWinPath = "C:\\" + "Users" + "\\bob\\docs";
  const fakeEmail = "alice" + "@company.internal";
  const fakeInternal = "corp-" + "secret-hub";

  fs.writeFileSync(
    path.join(dir, "leak.txt"),
    [fakeToken, fakeIp, fakeUnixPath, fakeWinPath, fakeEmail, fakeInternal].join("\n") + "\n",
  );
  fs.writeFileSync(path.join(dir, "local.json"), "{}\n");
  fs.writeFileSync(path.join(dir, "sample.db"), "sqlite-placeholder\n");

  const denyFile = path.join(dir, "deny.txt");
  fs.writeFileSync(denyFile, `# comment\n${fakeInternal}\n`);
  const extraRules = loadExtraDenylist(denyFile);

  const report = scanDirectory(dir, extraRules);
  const rulesFound = new Set(report.findings.map((f) => f.rule));
  assert.ok(rulesFound.has("api-token"));
  assert.ok(rulesFound.has("non-loopback-ipv4"));
  assert.ok(rulesFound.has("unix-home-path"));
  assert.ok(rulesFound.has("windows-home-path"));
  assert.ok(rulesFound.has("email-address"));
  assert.ok(rulesFound.has("forbidden-filename"));
  assert.ok(rulesFound.has("local-denylist"));
});

test("o-mode-core repository itself passes public-safe scan with 0 findings", () => {
  const report = scanDirectory(REPO_ROOT, loadExtraDenylist());
  assert.equal(report.findings.length, 0, JSON.stringify(report.findings, null, 2));
});
