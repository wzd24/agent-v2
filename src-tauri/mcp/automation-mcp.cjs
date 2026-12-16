'use strict';

const fs = require('node:fs');
const path = require('node:path');
const crypto = require('node:crypto');

function readContext() {
  const file = process.env.LOCAL_CODEX_AUTOMATION_CONTEXT || '';
  let saved = {};
  try {
    if (file && fs.existsSync(file)) saved = JSON.parse(fs.readFileSync(file, 'utf8'));
  } catch {
    saved = {};
  }
  const appRoot = String(saved.appRoot || process.env.LOCAL_CODEX_HOME || '');
  return {
    automationsFile: String(
      saved.automationsFile || (appRoot ? path.join(appRoot, 'automations.json') : ''),
    ),
    queueDir: String(saved.queueDir || (appRoot ? path.join(appRoot, 'automation-queue') : '')),
    uiStateFile: String(saved.uiStateFile || (appRoot ? path.join(appRoot, 'ui-state.json') : '')),
    workspaceRoot: String(saved.workspaceRoot || process.cwd()),
  };
}

function currentWorkspace(context) {
  try {
    if (context.uiStateFile && fs.existsSync(context.uiStateFile)) {
      const state = JSON.parse(fs.readFileSync(context.uiStateFile, 'utf8'));
      if (state.workspace) return String(state.workspace);
    }
  } catch {}
  return context.workspaceRoot;
}

function reply(id, result, error) {
  process.stdout.write(
    `${JSON.stringify(error ? { jsonrpc: '2.0', id, error } : { jsonrpc: '2.0', id, result })}\n`,
  );
}

function textResult(value, extra = {}) {
  return {
    content: [
      {
        type: 'text',
        text: typeof value === 'string' ? value : JSON.stringify(value, null, 2),
      },
    ],
    ...extra,
  };
}

function sleep(ms) {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

async function hostRequest(op, payload = {}) {
  const context = readContext();
  if (!context.queueDir) {
    throw new Error('自动化上下文不可用。请重新启动 Scorpio Agent。');
  }
  fs.mkdirSync(context.queueDir, { recursive: true });
  const id = crypto.randomUUID();
  const requestPath = path.join(context.queueDir, `${id}.request.json`);
  const responsePath = path.join(context.queueDir, `${id}.response.json`);
  const tempPath = `${requestPath}.tmp`;
  fs.writeFileSync(
    tempPath,
    JSON.stringify({ id, op, payload, createdAt: Date.now() }),
    'utf8',
  );
  fs.renameSync(tempPath, requestPath);
  const deadline = Date.now() + 15000;
  try {
    while (Date.now() < deadline) {
      if (fs.existsSync(responsePath)) {
        const raw = fs.readFileSync(responsePath, 'utf8');
        try {
          fs.unlinkSync(responsePath);
        } catch {}
        const response = JSON.parse(raw);
        if (!response.ok) throw new Error(response.error || '自动化宿主返回失败');
        return response.result;
      }
      await sleep(100);
    }
    throw new Error('自动化宿主未响应。请确认 Scorpio Agent 正在运行。');
  } finally {
    try {
      if (fs.existsSync(requestPath)) fs.unlinkSync(requestPath);
    } catch {}
  }
}

const DAYS = ['MO', 'TU', 'WE', 'TH', 'FR', 'SA', 'SU'];

const tools = [
  {
    name: 'automation_list',
    description:
      '列出当前所有定时任务。返回 schedule、nextRunAt（epoch 毫秒）、due、lastRunAt、lastError。应用退出后不会执行任务。',
    inputSchema: { type: 'object', properties: {}, additionalProperties: false },
  },
  {
    name: 'automation_get',
    description: '读取一条定时任务的完整配置。',
    inputSchema: {
      type: 'object',
      properties: { id: { type: 'string' } },
      required: ['id'],
      additionalProperties: false,
    },
  },
  {
    name: 'automation_upsert',
    description:
      '创建或更新定时任务。时间按本机本地时区解释。schedule.kind 支持 daily、weekdays、weekly、hourly、interval、once。daily/weekdays/weekly 使用 hour+minute 或 time="HH:MM"；weekly 需要 days；hourly 使用 intervalHours；interval 使用 minutes；once 使用 at。传 id 表示更新，不传则新建。',
    inputSchema: {
      type: 'object',
      properties: {
        id: { type: 'string' },
        name: { type: 'string' },
        prompt: { type: 'string', description: '到点后发送给 Agent 的完整提示词' },
        cwd: { type: 'string', description: '工作区路径；省略则使用当前工作区' },
        enabled: { type: 'boolean' },
        catchUp: { type: 'boolean', description: '应用错过执行时间后是否补跑，默认 true' },
        schedule: {
          type: 'object',
          properties: {
            kind: {
              type: 'string',
              enum: ['daily', 'weekdays', 'weekly', 'hourly', 'interval', 'once'],
            },
            time: { type: 'string', description: 'HH:MM，本地时间' },
            hour: { type: 'integer', minimum: 0, maximum: 23 },
            minute: { type: 'integer', minimum: 0, maximum: 59 },
            days: { type: 'array', items: { type: 'string', enum: DAYS } },
            intervalHours: { type: 'integer', minimum: 1, maximum: 24 },
            minutes: { type: 'integer', minimum: 1 },
            at: { type: 'string', description: 'ISO 本地时间，例如 2026-12-01T09:00' },
          },
          required: ['kind'],
          additionalProperties: false,
        },
      },
      required: ['name', 'prompt', 'schedule'],
      additionalProperties: false,
    },
  },
  {
    name: 'automation_remove',
    description: '删除一条定时任务。',
    inputSchema: {
      type: 'object',
      properties: { id: { type: 'string' } },
      required: ['id'],
      additionalProperties: false,
    },
  },
  {
    name: 'automation_run',
    description: '立即运行一次定时任务，并返回新线程 id；本次运行会更新上次运行时间。',
    inputSchema: {
      type: 'object',
      properties: { id: { type: 'string' } },
      required: ['id'],
      additionalProperties: false,
    },
  },
];
async function callTool(name, args = {}) {
  if (name === 'automation_list') return textResult(await hostRequest('list'));
  if (name === 'automation_get') {
    if (!args.id) throw new Error('缺少 id');
    return textResult(await hostRequest('get', { id: args.id }));
  }
  if (name === 'automation_upsert') {
    if (!args.schedule || typeof args.schedule !== 'object') {
      throw new Error('schedule 必须是对象');
    }
    const context = readContext();
    const payload = {
      id: args.id,
      name: args.name,
      prompt: args.prompt,
      cwd: args.cwd || (args.id ? undefined : currentWorkspace(context)),
      enabled: args.enabled,
      catchUp: args.catchUp,
      schedule: args.schedule,
    };
    return textResult(await hostRequest('upsert', payload));
  }
  if (name === 'automation_remove') {
    if (!args.id) throw new Error('缺少 id');
    return textResult(await hostRequest('remove', { id: args.id }));
  }
  if (name === 'automation_run') {
    if (!args.id) throw new Error('缺少 id');
    return textResult(await hostRequest('run', { id: args.id }));
  }
  throw new Error(`未知工具：${name}`);
}

let buffer = '';
process.stdin.setEncoding('utf8');
process.stdin.on('data', (chunk) => {
  buffer += chunk;
  const lines = buffer.split(/\r?\n/);
  buffer = lines.pop() || '';
  for (const line of lines) {
    if (!line.trim()) continue;
    let message;
    try {
      message = JSON.parse(line);
    } catch {
      continue;
    }
    if (message.id == null) continue;
    if (message.method === 'initialize') {
      reply(message.id, {
        protocolVersion: message.params?.protocolVersion || '2024-11-05',
        capabilities: { tools: { listChanged: false } },
        serverInfo: { name: 'local-codex-automation', version: '0.1.0' },
      });
    } else if (message.method === 'tools/list') {
      reply(message.id, { tools });
    } else if (message.method === 'resources/list') {
      reply(message.id, { resources: [] });
    } else if (message.method === 'resources/templates/list') {
      reply(message.id, { resourceTemplates: [] });
    } else if (message.method === 'ping') {
      reply(message.id, {});
    } else if (message.method === 'tools/call') {
      callTool(String(message.params?.name || ''), message.params?.arguments || {})
        .then((result) => reply(message.id, result))
        .catch((error) => reply(message.id, textResult(error.message, { isError: true })));
    } else {
      reply(message.id, null, { code: -32601, message: `Method not found: ${message.method}` });
    }
  }
});
