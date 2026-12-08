import fs from "node:fs";
import http from "node:http";
import path from "node:path";
import { fileURLToPath } from "node:url";

const HOST = process.env.OMODE_HUB_HOST || "127.0.0.1";
const PORT = Number(process.env.OMODE_HUB_PORT || 47721);
const DATA_DIR = process.env.OMODE_DATA_DIR || "/data";
const TOKEN = process.env.OMODE_HUB_TOKEN || "";
const POLICY_DIR = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..", "policy");

function json(res, status, payload) {
  const body = JSON.stringify(payload);
  res.writeHead(status, {
    "content-type": "application/json; charset=utf-8",
    "content-length": Buffer.byteLength(body),
  });
  res.end(body);
}

const server = http.createServer((req, res) => {
  const url = new URL(req.url || "/", `http://${req.headers.host || "127.0.0.1"}`);

  if (url.pathname === "/api/v1/health" && req.method === "GET") {
    return json(res, 200, {
      ok: true,
      phase: "stage-2-skeleton",
      dataDir: DATA_DIR,
      dataDirReady: fs.existsSync(DATA_DIR),
      time: new Date().toISOString(),
    });
  }

  if (TOKEN && req.headers["x-omode-token"] !== TOKEN) {
    return json(res, 401, { error: "unauthorized" });
  }

  const policyMatch = url.pathname.match(/^\/api\/v1\/policy\/(roles|baton|programs)$/);
  if (policyMatch && req.method === "GET") {
    const filePath = path.join(POLICY_DIR, `${policyMatch[1]}.json`);
    return json(res, 200, JSON.parse(fs.readFileSync(filePath, "utf8")));
  }

  return json(res, 404, { error: "not_found" });
});

server.listen(PORT, HOST, () => {
  console.log(`omode-hub listening on http://${HOST}:${PORT} (data=${DATA_DIR})`);
});
