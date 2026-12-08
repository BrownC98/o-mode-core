#!/usr/bin/env node
import path from "node:path";
import { fileURLToPath } from "node:url";
import { planHerdr } from "../adapters/herdr/index.mjs";
import { planLoom } from "../adapters/loom/index.mjs";
import { planOrca } from "../adapters/orca/index.mjs";
import { planPaseo } from "../adapters/paseo/index.mjs";
import { expandHome, loadLocalConfig, loadPolicy, timestampId } from "../lib/policy.mjs";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

export function planAll(repoRoot, localConfig, only = null) {
  const policy = loadPolicy(repoRoot, localConfig);
  const targets = localConfig.targets || {};
  const allow = (name) => !only || only.has(name);

  const ops = [
    ...(allow("herdr") && targets.herdr ? planHerdr(policy, targets.herdr) : []),
    ...(allow("paseo") && targets.paseo ? planPaseo(policy, targets.paseo) : []),
    ...(allow("loom") && targets.loom ? planLoom(policy, targets.loom) : []),
    ...(allow("orca") && targets.orca ? planOrca(policy, targets.orca) : []),
  ];
  return { policy, ops };
}

export function runSync({ repoRoot = REPO_ROOT, configPath, mode = "dry-run", only = null }) {
  const { path: resolvedConfigPath, data: localConfig } = loadLocalConfig(configPath);
  const { ops } = planAll(repoRoot, localConfig, only);
  const changed = ops.filter((op) => op.changed);
  const backupBase = expandHome(localConfig.backupDir || "~/.o-mode/backups");
  const backupRoot = mode === "apply" && changed.length > 0 ? path.join(backupBase, timestampId()) : null;

  const results = ops.map((op) => {
    let backedUp = null;
    if (mode === "apply" && op.changed) {
      ({ backedUp } = op.apply(backupRoot));
    }
    return {
      adapter: op.adapter,
      kind: op.kind,
      label: op.label,
      target: op.target,
      changed: op.changed,
      applied: mode === "apply" && op.changed,
      backedUp,
    };
  });

  return {
    mode,
    configPath: resolvedConfigPath,
    backupRoot,
    total: results.length,
    changedCount: changed.length,
    ok: mode === "check" ? changed.length === 0 : true,
    results,
  };
}

function parseArgs(argv) {
  let mode = "dry-run";
  let configPath;
  let only = null;
  let json = false;
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if (arg === "--dry-run") mode = "dry-run";
    else if (arg === "--apply") mode = "apply";
    else if (arg === "--check") mode = "check";
    else if (arg === "--json") json = true;
    else if (arg === "--config") configPath = argv[++i];
    else if (arg === "--only") only = new Set(String(argv[++i] || "").split(",").map((s) => s.trim()).filter(Boolean));
    else if (arg === "--help" || arg === "-h") {
      console.log("Usage: omode-sync [--dry-run | --apply | --check] [--config <path>] [--only herdr,paseo,loom,orca] [--json]");
      process.exit(0);
    } else {
      throw new Error(`Unknown argument: ${arg}`);
    }
  }
  return { mode, configPath, only, json };
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  try {
    const args = parseArgs(process.argv.slice(2));
    const report = runSync(args);
    if (args.json) {
      console.log(JSON.stringify(report, null, 2));
    } else {
      console.log(`[omode-sync:${report.mode}] config=${report.configPath} total=${report.total} drift=${report.changedCount}`);
      if (report.backupRoot) console.log(`[omode-sync:backup] ${report.backupRoot}`);
      for (const r of report.results) {
        const tag = r.applied ? "APPLIED" : r.changed ? "DRIFT  " : "OK     ";
        console.log(`  ${tag} [${r.adapter}] ${r.label} -> ${r.target}`);
      }
    }
    if (!report.ok) process.exit(1);
  } catch (err) {
    console.error(`[omode-sync:error] ${err.message}`);
    process.exit(2);
  }
}
