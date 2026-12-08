#!/usr/bin/env node
import { execFileSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

export const FORBIDDEN_FILENAMES = [
  /(^|\/)\.state\//i,
  /\.db(?:-wal|-shm)?$/i,
  /(^|\/)local\.json$/i,
  /(^|\/)\.env(?:\..+)?$/i,
  /\.(?:pem|key|p12|pfx)$/i,
];

export const CONTENT_RULES = [
  { name: "api-token", regex: /\b(?:gho|ghp|ghu|ghs|ghr)_[A-Za-z0-9_]{20,}\b/g },
  { name: "openai-xai-key", regex: /\b(?:sk|xai)-[A-Za-z0-9_-]{20,}\b/g },
  { name: "aws-access-key", regex: /\bAKIA[0-9A-Z]{16}\b/g },
  { name: "private-key-block", regex: /-----BEGIN [A-Z ]*PRIVATE KEY-----/g },
  { name: "bearer-secret", regex: /\bBearer\s+[A-Za-z0-9._-]{20,}\b/g },
  { name: "email-address", regex: /\b[A-Za-z0-9._%+-]+@(?!example\.com\b)[A-Za-z0-9.-]+\.[A-Za-z]{2,}\b/g },
  {
    name: "non-loopback-ipv4",
    regex: /\b(?!127\.0\.0\.1\b)(?!0\.0\.0\.0\b)(?:(?:25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)\.){3}(?:25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)\b/g,
  },
  { name: "unix-home-path", regex: /\/(?:home|Users)\/(?!<[^>]+>|example|user\b)[A-Za-z0-9._-]+/g },
  { name: "windows-home-path", regex: /[A-Za-z]:\\Users\\(?!<[^>]+>|example|user\b)[A-Za-z0-9._-]+/gi },
  { name: "wsl-unc-path", regex: /\\\\wsl\.localhost\\[^\s"'`]+/gi },
  { name: "mnt-windows-user-path", regex: /\/mnt\/[a-z]\/Users\/(?!<[^>]+>|example|user\b)[A-Za-z0-9._-]+/gi },
];

export function loadExtraDenylist(filePath) {
  const candidate = filePath || process.env.OMODE_DENYLIST_FILE || path.join(os.homedir(), ".o-mode", "public-denylist.txt");
  if (!candidate || !fs.existsSync(candidate)) return [];
  return fs
    .readFileSync(candidate, "utf8")
    .split(/\r?\n/)
    .map((line) => line.trim())
    .filter((line) => line && !line.startsWith("#"))
    .map((term) => ({
      name: `local-denylist`,
      regex: new RegExp(term.replace(/[.*+?^${}()|[\]\\]/g, "\\$&"), "gi"),
    }));
}

function listCandidateFiles(rootDir) {
  try {
    const out = execFileSync("git", ["ls-files", "--cached", "--others", "--exclude-standard"], {
      cwd: rootDir,
      encoding: "utf8",
      stdio: ["ignore", "pipe", "ignore"],
    });
    return out.split(/\r?\n/).filter(Boolean);
  } catch {
    const files = [];
    const walk = (dir) => {
      for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
        if (entry.name === ".git" || entry.name === "node_modules") continue;
        const full = path.join(dir, entry.name);
        if (entry.isDirectory()) walk(full);
        else files.push(path.relative(rootDir, full).replace(/\\/g, "/"));
      }
    };
    walk(rootDir);
    return files;
  }
}

export function scanDirectory(rootDir, extraRules = []) {
  const files = listCandidateFiles(rootDir);
  const rules = [...CONTENT_RULES, ...extraRules];
  const findings = [];

  for (const relPath of files) {
    for (const pattern of FORBIDDEN_FILENAMES) {
      if (pattern.test(relPath)) {
        findings.push({ file: relPath, line: 0, rule: "forbidden-filename", match: relPath });
      }
    }

    const fullPath = path.join(rootDir, relPath);
    if (!fs.existsSync(fullPath) || fs.statSync(fullPath).isDirectory()) continue;
    const buf = fs.readFileSync(fullPath);
    if (buf.includes(0)) continue; // skip binary files

    const lines = buf.toString("utf8").split(/\r?\n/);
    for (let i = 0; i < lines.length; i++) {
      const line = lines[i];
      for (const rule of rules) {
        rule.regex.lastIndex = 0;
        let m;
        while ((m = rule.regex.exec(line)) !== null) {
          findings.push({
            file: relPath,
            line: i + 1,
            rule: rule.name,
            match: m[0].slice(0, 80),
          });
        }
      }
    }
  }

  return { scannedFiles: files.length, findings };
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const extraRules = loadExtraDenylist();
  const report = scanDirectory(REPO_ROOT, extraRules);
  if (report.findings.length > 0) {
    console.error(`[check-public-safe] FAILED: ${report.findings.length} finding(s) across ${report.scannedFiles} file(s)`);
    for (const f of report.findings) {
      console.error(`  - ${f.file}:${f.line} [${f.rule}] ${f.match}`);
    }
    process.exit(1);
  }
  console.log(`[check-public-safe] OK: 0 findings across ${report.scannedFiles} file(s) (extra rules: ${extraRules.length})`);
}
