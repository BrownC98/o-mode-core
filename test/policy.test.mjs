import assert from "node:assert/strict";
import path from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { loadPolicy, normalizeProgram, validatePolicy } from "../lib/policy.mjs";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

test("normalizeProgram maps cursor to grok and preserves other programs", () => {
  assert.equal(normalizeProgram("cursor"), "grok");
  assert.equal(normalizeProgram("CURSOR"), "grok");
  assert.equal(normalizeProgram("grok"), "grok");
  assert.equal(normalizeProgram("codex"), "codex");
});

test("loadPolicy enforces designer=opus-5-5/medium and all other Grok roles=gemini-4-neon/high", () => {
  const policy = loadPolicy(REPO_ROOT, {});
  assert.equal(policy.roles.length, 8);

  const designer = policy.roleMap.get("designer");
  assert.equal(designer.program, "grok");
  assert.equal(designer.model, "claude-opus-5-5");
  assert.equal(designer.effort, "medium");

  for (const role of policy.roles) {
    assert.notEqual(role.program, "cursor");
    if (role.program === "grok" && role.key !== "designer") {
      assert.equal(role.model, "gemini-4-neon");
      assert.equal(role.effort, "high");
    }
  }

  assert.equal(policy.baton.targetProvider, "grok");
  assert.deepEqual(policy.baton.legacyDrainProviders, ["cursor"]);
});

test("validatePolicy rejects Grok model invariant violations and cursor programs", () => {
  const valid = loadPolicy(REPO_ROOT, {});

  const badCursor = structuredClone(valid);
  badCursor.roles[0].program = "cursor";
  assert.throws(() => validatePolicy(badCursor), /forbidden/);

  const badPlanner = structuredClone(valid);
  const planner = badPlanner.roles.find((r) => r.key === "planner");
  planner.model = "claude-opus-5-5";
  assert.throws(() => validatePolicy(badPlanner), /non-designer Grok role/);

  const badDesigner = structuredClone(valid);
  const designer = badDesigner.roles.find((r) => r.key === "designer");
  designer.effort = "high";
  assert.throws(() => validatePolicy(badDesigner), /Grok designer must be/);
});

test("loadPolicy redirects cursor in local roleOverrides to grok", () => {
  const policy = loadPolicy(REPO_ROOT, {
    roleOverrides: {
      planner: { program: "cursor", model: "gemini-4-neon", effort: "high" },
    },
  });
  assert.equal(policy.roleMap.get("planner").program, "grok");
});
