import { spawn } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { setTimeout as delay } from "node:timers/promises";

const root = path.join(path.dirname(fileURLToPath(import.meta.url)), "..");
const script = path.join(root, "src-tauri", "mcp", "automation-mcp.cjs");
const temp = fs.mkdtempSync(path.join(os.tmpdir(), "automation-smoke-"));
const queueDir = path.join(temp, "automation-queue");
const contextFile = path.join(temp, "automation-mcp.json");
fs.writeFileSync(
  contextFile,
  JSON.stringify({
    appRoot: temp,
    automationsFile: path.join(temp, "automations.json"),
    queueDir,
    uiStateFile: path.join(temp, "ui-state.json"),
    workspaceRoot: temp,
  }),
);
const activeWorkspace = path.join(temp, "active-workspace");
fs.mkdirSync(activeWorkspace);
fs.writeFileSync(path.join(temp, "ui-state.json"), JSON.stringify({ workspace: activeWorkspace }));

const child = spawn(process.execPath, [script], {
  env: { ...process.env, LOCAL_CODEX_AUTOMATION_CONTEXT: contextFile },
  stdio: ["pipe", "pipe", "pipe"],
});

let buffer = "";
let nextId = 1;
let running = true;
let lastUpsert = null;
const pending = new Map();
const errors = [];

child.stderr.on("data", (chunk) => errors.push(String(chunk)));
child.stdout.on("data", (chunk) => {
  buffer += String(chunk);
  const lines = buffer.split(/\r?\n/);
  buffer = lines.pop() || "";
  for (const line of lines) {
    if (!line.trim()) continue;
    const message = JSON.parse(line);
    const waiter = pending.get(message.id);
    if (!waiter) continue;
    pending.delete(message.id);
    if (message.error) waiter.reject(new Error(message.error.message || "rpc error"));
    else waiter.resolve(message.result);
  }
});
child.on("exit", () => {
  for (const waiter of pending.values()) waiter.reject(new Error(errors.join("") || "server exited"));
  pending.clear();
});

function send(method, params = {}) {
  const id = nextId++;
  const promise = new Promise((resolve, reject) => pending.set(id, { resolve, reject }));
  child.stdin.write(`${JSON.stringify({ jsonrpc: "2.0", id, method, params })}\n`);
  return promise;
}

function text(value) {
  return { content: [{ type: "text", text: JSON.stringify(value) }] };
}

async function hostLoop() {
  while (running) {
    let entries = [];
    try {
      entries = fs.readdirSync(queueDir);
    } catch {}
    for (const name of entries) {
      if (!name.endsWith(".request.json")) continue;
      const requestPath = path.join(queueDir, name);
      let request;
      try {
        request = JSON.parse(fs.readFileSync(requestPath, "utf8"));
      } catch {
        continue;
      }
      let result;
      if (request.op === "list") {
        result = { file: path.join(temp, "automations.json"), automations: [{ id: "a", name: "daily" }] };
      } else if (request.op === "upsert") {
        lastUpsert = request.payload;
        result = { file: path.join(temp, "automations.json"), automations: [{ ...request.payload, id: "new-id" }] };
      } else if (request.op === "remove") {
        result = { file: path.join(temp, "automations.json"), automations: [] };
      } else if (request.op === "run") {
        result = { threadId: "thread-1" };
      } else {
        result = { ok: true };
      }
      fs.writeFileSync(path.join(queueDir, `${request.id}.response.json`), JSON.stringify({ ok: true, result }));
      try {
        fs.unlinkSync(requestPath);
      } catch {}
    }
    await delay(20);
  }
}

function assert(condition, message) {
  if (!condition) throw new Error(message);
}

const host = hostLoop();
try {
  const initialized = await send("initialize", { protocolVersion: "2024-11-05" });
  assert(initialized.serverInfo?.name === "local-codex-automation", "bad server info");
  const tools = await send("tools/list");
  const names = tools.tools.map((tool) => tool.name);
  for (const name of ["automation_list", "automation_upsert", "automation_remove", "automation_run"]) {
    assert(names.includes(name), `missing tool ${name}`);
  }
  const listed = await send("tools/call", { name: "automation_list", arguments: {} });
  const listedValue = JSON.parse(listed.content[0].text);
  assert(listedValue.automations[0].id === "a", "list result mismatch");
  const created = await send("tools/call", {
    name: "automation_upsert",
    arguments: {
      name: "每日检查",
      prompt: "检查测试",
      schedule: { kind: "daily", hour: 9, minute: 0 },
    },
  });
  const createdValue = JSON.parse(created.content[0].text);
  assert(createdValue.automations[0].id === "new-id", "upsert result mismatch");
  assert(lastUpsert?.schedule?.kind === "daily", "schedule not forwarded");
  assert(lastUpsert?.cwd === activeWorkspace, "active workspace not forwarded");
  console.log("automation MCP smoke ok");
} finally {
  running = false;
  child.kill();
  await host;
  fs.rmSync(temp, { recursive: true, force: true });
}
