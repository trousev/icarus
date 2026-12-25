// Legacy data exporter: reads the old installation (config.yaml, .env/keys.json and dataDir)
// and writes the versioned intermediate format that the Rust importer consumes.
//
// Export is read-only on the old installation: it never rewrites config, chats, memory or git
// repositories. Workspaces are intentionally not exported (product decision): only the service
// state, memory, skills, artifacts, chats and settings travel.
import { execFileSync } from 'node:child_process';
import crypto from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';
import {
  DEFAULT_CONFIG_PATH,
  DEFAULT_WORKSPACE,
  REPO_ROOT,
  loadConfig,
  userPaths,
  type IcarusConfig,
  type ModelConfig,
  type UserConfig,
} from './config.ts';
import { loadRuntimeEnv } from './runtime.ts';
import { readProfile, type Language, type UiLanguage } from './profile.ts';
import { readChats, sessionEpochsOf, type ChatRecord } from './sessions/chats.ts';
import { readFolders } from './sessions/folders.ts';
import { readTasks } from './sessions/scheduled.ts';
import {
  createdAtFromFileName,
  discoverSessionFiles,
  sessionFileForId,
  textOfContent,
} from './sessions/files.ts';
import { readStore as readSkillsStore, type SkillStore } from './skills/registry.ts';
import { listSkills, readSkill, resolveSkillFile } from './control/skills.ts';
import { detectEntry, listFiles, mimeOf, readAcl, readMeta, summaryOf, titleOf } from './artifacts.ts';
import { readStore as readMcpStore, globalServerOf } from './mcp/registry.ts';
import { configuredProviders } from './search/router.ts';
import { configuredFetchProviders } from './search/fetch-router.ts';
import { readRouterState, stateFile } from './search/state.ts';

const FORMAT = 'icarus-legacy-export';
const VERSION = 1;
const PROMPT_FILES_MARKER = '[\u041f\u043e\u043b\u044c\u0437\u043e\u0432\u0430\u0442\u0435\u043b\u044c \u043f\u0440\u0438\u043b\u043e\u0436\u0438\u043b \u0444\u0430\u0439\u043b\u044b, \u043e\u043d\u0438 \u0443\u0436\u0435 \u043b\u0435\u0436\u0430\u0442 \u043d\u0430 \u0434\u0438\u0441\u043a\u0435:';

type Unsupported = { kind: string; source: string; reason: string };
type Counts = Record<string, number>;

type ExportedProvider = {
  legacyId: string;
  kind: string;
  name: string;
  baseUrl: string;
  models: Array<{
    id: string;
    kind: string;
    reasoning: boolean;
    vision: boolean;
    contextWindow: number;
    maxTokens: number;
  }>;
};

type ExportedUser = {
  externalId: string;
  displayName: string;
  role: 'user' | 'admin';
  telegram?: string;
  botLanguage: Language;
  uiLanguage: UiLanguage;
  timezone?: string;
};

type ExportedAttachment = {
  /** Position in the flattened message history (0-based, including clear dividers). */
  messageIndex: number;
  name: string;
  file: string;
  mime: string;
  legacyPath: string;
};

type ExportedChat = {
  legacyId: string;
  conversationId?: string;
  title: string;
  createdAt: string;
  updatedAt: string;
  channel: string;
  telegram?: { chatId: number; threadId: number | null };
  folder?: string;
  archivedAt?: string;
  workspace?: string;
  artifact?: string;
  task?: { id: string; name: string };
  runAt?: string;
  titleSource?: string;
  topicTitle?: string;
  sessions: Array<{ sessionId: string; startedAt: string }>;
  messages: Array<Record<string, unknown>>;
  attachments: ExportedAttachment[];
  /** Hidden legacy task/artifact chat. */
  hidden?: boolean;
  readOnly?: boolean;
};

type ExportedMemoryFile = {
  path: string;
  description: string;
  lineDates: Record<string, string>;
  gitLog: Array<{ hash: string; date: string; subject: string }>;
};

const PROVIDERS: Record<string, { kind: string; name: string; baseUrl: string; keyEnv: string }> = {
  openai: { kind: 'openai', name: 'OpenAI', baseUrl: 'https://api.openai.com/v1', keyEnv: 'OPENAI_API_KEY' },
  anthropic: { kind: 'anthropic', name: 'Anthropic', baseUrl: 'https://api.anthropic.com', keyEnv: 'ANTHROPIC_API_KEY' },
  google: { kind: 'google', name: 'Google Gemini', baseUrl: 'https://generativelanguage.googleapis.com/v1beta', keyEnv: 'GEMINI_API_KEY' },
  mistral: { kind: 'mistral', name: 'Mistral', baseUrl: 'https://api.mistral.ai/v1', keyEnv: 'MISTRAL_API_KEY' },
  openrouter: { kind: 'openrouter', name: 'OpenRouter', baseUrl: 'https://openrouter.ai/api/v1', keyEnv: 'OPENROUTER_API_KEY' },
  deepseek: { kind: 'deepseek', name: 'DeepSeek', baseUrl: 'https://api.deepseek.com', keyEnv: 'DEEPSEEK_API_KEY' },
  deepinfra: { kind: 'deepinfra', name: 'DeepInfra', baseUrl: 'https://api.deepinfra.com/v1/openai', keyEnv: 'DEEPINFRA_API_KEY' },
};

const SEARCH_SECRETS: Record<string, string> = {
  SERPAPI_API_KEY: 'serpapi',
  SERPSTACK_API_KEY: 'serpstack',
  BRAVE_API_KEY: 'brave',
  EXA_API_KEY: 'exa',
  TAVILY_API_KEY: 'tavily',
  FIRECRAWL_API_KEY: 'firecrawl',
  YOU_API_KEY: 'you',
  YDC_API_KEY: 'you',
  LINKUP_API_KEY: 'linkup',
  CLOUDFLARE_API_TOKEN: 'cloudflare_token',
  CLOUDFLARE_ACCOUNT_ID: 'cloudflare_account',
};

function safeSegment(value: string): string {
  const clean = value
    .replace(/[^A-Za-z0-9._-]+/g, '_')
    .replace(/^[._]+/, '')
    .slice(0, 80);
  return clean || 'item';
}

function writeJson(file: string, value: unknown, mode = 0o644): void {
  fs.mkdirSync(path.dirname(file), { recursive: true });
  fs.writeFileSync(file, `${JSON.stringify(value, null, 2)}\n`, { mode });
}

function safeReadJson<T>(file: string): T | undefined {
  try {
    return JSON.parse(fs.readFileSync(file, 'utf8')) as T;
  } catch {
    return undefined;
  }
}

function git(dir: string, args: string[]): string {
  try {
    return execFileSync('git', ['-C', dir, ...args], {
      encoding: 'utf8',
      timeout: 5000,
      maxBuffer: 8 * 1024 * 1024,
      stdio: ['ignore', 'pipe', 'ignore'],
    });
  } catch {
    return '';
  }
}

function blameLineDates(dir: string, relative: string): Record<string, string> {
  const out = git(dir, ['blame', '--line-porcelain', '--', relative]);
  const dates: Record<string, string> = {};
  let line = 0;
  let stamp: number | null = null;
  for (const row of out.split('\n')) {
    const header = /^([0-9a-f]{40}) \d+ (\d+)(?: \d+)?$/.exec(row);
    if (header) {
      line = Number(header[2]);
      stamp = null;
      continue;
    }
    const time = /^author-time (\d+)$/.exec(row);
    if (time) {
      stamp = Number(time[1]);
      continue;
    }
    if (row.startsWith('\t') && stamp !== null && line > 0) {
      dates[String(line - 1)] = new Date(stamp * 1000).toISOString();
    }
    stamp = null;
  }
  return dates;
}

function fileGitLog(dir: string, relative: string): Array<{ hash: string; date: string; subject: string }> {
  const out = git(dir, ['log', '-20', '--date=iso-strict', '--pretty=format:%H%x1f%ad%x1f%s', '--', relative]);
  return out
    .split('\n')
    .filter(Boolean)
    .map((line) => {
      const [hash, date, subject] = line.split('\u001f');
      return { hash: hash ?? '', date: date ?? '', subject: subject ?? '' };
    });
}

function collectMarkdown(root: string): string[] {
  const found: string[] = [];
  const visit = (dir: string, prefix: string): void => {
    let entries: fs.Dirent[];
    try {
      entries = fs.readdirSync(dir, { withFileTypes: true });
    } catch {
      return;
    }
    for (const entry of entries.sort((a, b) => a.name.localeCompare(b.name))) {
      if (entry.name.startsWith('.')) continue;
      const relative = prefix ? `${prefix}/${entry.name}` : entry.name;
      const full = path.join(dir, entry.name);
      if (entry.isDirectory()) visit(full, relative);
      else if (entry.isFile() && entry.name.toLowerCase().endsWith('.md')) found.push(relative);
    }
  };
  visit(root, '');
  return found;
}

function memoryDescription(text: string): string {
  const lines = text.split('\n');
  if (lines[0]?.trim() !== '---') return '';
  for (let index = 1; index < lines.length; index += 1) {
    const line = lines[index] ?? '';
    if (line.trim() === '---') break;
    const match = /^description\s*:\s*(.*)$/i.exec(line);
    if (match) return (match[1] ?? '').trim();
  }
  return '';
}

function exportMemory(
  sourceDir: string,
  outDir: string,
  label: string,
  unsupported: Unsupported[],
  counts: Counts,
  putJson: (relative: string, value: unknown) => void,
  putText: (relative: string, value: string) => void,
): void {
  if (!fs.existsSync(sourceDir)) return;
  const files = collectMarkdown(sourceDir);
  if (files.length === 0) return;
  const index: ExportedMemoryFile[] = [];
  for (const relative of files) {
    const from = path.join(sourceDir, relative);
    let text: string;
    try {
      text = fs.readFileSync(from, 'utf8');
    } catch (error) {
      unsupported.push({ kind: `${label}-memory`, source: relative, reason: `cannot read memory file: ${String(error)}` });
      continue;
    }
    putText(path.join(outDir, 'files', relative), text);
    index.push({
      path: relative,
      description: memoryDescription(text),
      lineDates: blameLineDates(sourceDir, relative),
      gitLog: fileGitLog(sourceDir, relative),
    });
    if (label === 'shared') counts.sharedMemoryFiles += 1;
    else counts.memoryFiles += 1;
  }
  putJson(path.join(outDir, 'index.json'), { files: index });
}

function attachmentsFromMessage(content: unknown): string[] {
  const text = textOfContent(content);
  const at = text.indexOf(PROMPT_FILES_MARKER);
  if (at === -1) return [];
  const tail = text.slice(at + PROMPT_FILES_MARKER.length);
  const end = tail.lastIndexOf(']');
  if (end === -1) return [];
  return tail
    .slice(0, end)
    .split('\n')
    .map((line) => line.replace(/^-\s*/, '').trim())
    .filter(Boolean);
}

function readSessionMessages(file: string): Array<Record<string, unknown>> {
  const messages: Array<Record<string, unknown>> = [];
  let raw: string;
  try {
    raw = fs.readFileSync(file, 'utf8');
  } catch {
    return messages;
  }
  for (const line of raw.split('\n')) {
    if (!line.trim()) continue;
    let entry: { type?: string; message?: Record<string, unknown> };
    try {
      entry = JSON.parse(line) as typeof entry;
    } catch {
      continue;
    }
    if (entry.type === 'message' && entry.message) messages.push(entry.message);
  }
  return messages;
}

function normalizeTelegramUsername(value: string): string {
  return value.trim().replace(/^@/, '').toLowerCase();
}

function validTimezone(value: string | undefined): string | undefined {
  if (!value || !value.trim()) return undefined;
  try {
    new Intl.DateTimeFormat('en-US', { timeZone: value.trim() }).format(new Date(0));
    return value.trim();
  } catch {
    return undefined;
  }
}

function effortOf(thinking: string | undefined): string {
  switch ((thinking ?? '').trim().toLowerCase()) {
    case 'off':
    case 'none':
    case '':
      return 'off';
    case 'minimal':
    case 'low':
      return 'low';
    case 'medium':
      return 'medium';
    case 'high':
      return 'high';
    case 'xhigh':
    case 'max':
      return 'max';
    default:
      return 'off';
  }
}

export function exportLegacy(configPath: string, exportDir: string, options: { includeSecrets?: boolean; dryRun?: boolean } = {}): {
  manifest: Record<string, unknown>;
  written: string[];
} {
  const includeSecrets = options.includeSecrets !== false;
  const runtime = loadRuntimeEnv();
  const config = loadConfig(configPath, runtime.env);
  config.secretEnv = runtime.secrets;
  const secrets = runtime.secrets;

  const unsupported: Unsupported[] = [];
  const notes: string[] = [];
  const counts: Counts = {
    users: 0,
    folders: 0,
    chats: 0,
    messages: 0,
    chatAttachments: 0,
    incomingFiles: 0,
    memoryFiles: 0,
    sharedMemoryFiles: 0,
    skills: 0,
    sharedSkills: 0,
    artifacts: 0,
    artifactsSkipped: 0,
    scheduledTasks: 0,
    providers: 0,
    modelRoles: 0,
    searchProviders: 0,
    mcpServers: 0,
  };

  const tree = new Map<string, { kind: 'json' | 'text' | 'binary'; value: unknown; mode?: number }>();
  const putJson = (relative: string, value: unknown, mode = 0o644) =>
    tree.set(relative, { kind: 'json', value, mode });
  const putText = (relative: string, value: string, mode = 0o644) =>
    tree.set(relative, { kind: 'text', value, mode });
  const putBinary = (relative: string, value: Buffer) =>
    tree.set(relative, { kind: 'binary', value });

  // --- installation, users and profiles ---------------------------------------
  const firstAdmin = config.users.find((user) => user.admin === true) ?? config.users[0]!;
  const telegramByUser = new Map<string, string>();
  if (config.telegram) {
    for (const [username, userId] of Object.entries(config.telegram.mapping)) {
      if (!telegramByUser.has(userId)) telegramByUser.set(userId, normalizeTelegramUsername(username));
    }
  }
  const installationTimezone = validTimezone(config.env.TZ);

  const exportedUsers: ExportedUser[] = config.users.map((user) => {
    const profile = readProfile(config, user);
    return {
      externalId: user.id,
      displayName: user.id,
      role: user.admin === true ? 'admin' : 'user',
      ...(telegramByUser.has(user.id) ? { telegram: telegramByUser.get(user.id) } : {}),
      botLanguage: profile?.language ?? config.userLanguage ?? 'ru',
      uiLanguage: profile?.uiLanguage ?? 'ru',
      ...(installationTimezone ? { timezone: installationTimezone } : {}),
    };
  });
  counts.users = exportedUsers.length;

  // --- providers, models and roles --------------------------------------------
  const providers = new Map<string, ExportedProvider>();
  const providerKeys: Record<string, string> = {};
  const providerModels = new Map<string, ModelConfig[]>();
  for (const model of config.models) {
    const list = providerModels.get(model.provider) ?? [];
    list.push(model);
    providerModels.set(model.provider, list);
  }
  const ensureProvider = (legacyId: string): ExportedProvider | null => {
    const existing = providers.get(legacyId);
    if (existing) return existing;
    const known = PROVIDERS[legacyId];
    if (!known) {
      unsupported.push({
        kind: 'provider',
        source: legacyId,
        reason: `provider "${legacyId}" is not a provider kind the new service knows; configure it manually`,
      });
      return null;
    }
    const models = [...new Set((providerModels.get(legacyId) ?? []).map((model) => model.id))].map((id) => ({
      id,
      kind: 'chat',
      reasoning: (providerModels.get(legacyId) ?? []).some((model) => model.id === id && effortOf(model.thinking) !== 'off'),
      vision: (providerModels.get(legacyId) ?? []).some((model) => model.id === id && model.tier === 'vision'),
      contextWindow: 131072,
      maxTokens: 16384,
    }));
    // Speech can use its own model id on the same provider; keep it as a transcription model
    // alongside the chat models so the transcription role resolves to the real model.
    if (config.speech?.provider === legacyId && !models.some((model) => model.id === config.speech!.model)) {
      models.push({
        id: config.speech.model,
        kind: 'transcription',
        reasoning: false,
        vision: false,
        contextWindow: 131072,
        maxTokens: 16384,
      });
    }
    const provider: ExportedProvider = {
      legacyId,
      kind: known.kind,
      name: known.name,
      baseUrl: known.baseUrl,
      models,
    };
    providers.set(legacyId, provider);
    const key = (secrets[known.keyEnv] ?? config.auth[legacyId] ?? '').trim();
    if (key) providerKeys[legacyId] = key;
    return provider;
  };
  for (const legacyId of providerModels.keys()) ensureProvider(legacyId);
  if (config.speech) {
    const speechProvider = config.speech.provider;
    if (!PROVIDERS[speechProvider]) {
      const provider: ExportedProvider = {
        legacyId: speechProvider,
        kind: 'custom',
        name: speechProvider,
        baseUrl: config.speech.baseUrl,
        models: [
          {
            id: config.speech.model,
            kind: 'transcription',
            reasoning: false,
            vision: false,
            contextWindow: 131072,
            maxTokens: 16384,
          },
        ],
      };
      providers.set(speechProvider, provider);
      if (config.speech.apiKey) providerKeys[speechProvider] = config.speech.apiKey;
    } else {
      ensureProvider(speechProvider);
      if (config.speech.apiKey && !providerKeys[speechProvider]) providerKeys[speechProvider] = config.speech.apiKey;
    }
  }

  const modelRoles: Record<string, { legacyProvider: string; model: string; effort: string }> = {};
  const firstModel = config.models[0];
  const strong = config.models.find((model) => model.tier === 'strong') ?? firstModel;
  const fast = config.models.find((model) => model.tier === 'fast') ?? strong ?? firstModel;
  if (strong) {
    modelRoles.main = {
      legacyProvider: strong.provider,
      model: strong.id,
      effort: effortOf(strong.thinking),
    };
  }
  if (fast) {
    modelRoles.cheap = {
      legacyProvider: fast.provider,
      model: fast.id,
      effort: effortOf(fast.thinking),
    };
  }
  if (config.speech) {
    const provider = config.speech.provider;
    if (providers.has(provider)) {
      modelRoles.transcription = {
        legacyProvider: provider,
        model: config.speech.model,
        effort: 'off',
      };
    }
  }
  counts.providers = providers.size;
  counts.modelRoles = Object.keys(modelRoles).length;

  // --- search providers --------------------------------------------------------
  const searchSecrets: Record<string, string> = {};
  for (const [envName, provider] of Object.entries(SEARCH_SECRETS)) {
    const value = (secrets[envName] ?? '').trim();
    if (value) searchSecrets[provider] = value;
  }
  const searchProviders: Array<{ task: string; provider: string; priority: string }> = [];
  for (const provider of configuredProviders(config)) {
    if (provider.id === 'you-free') {
      searchProviders.push({ task: 'search', provider: 'you-free', priority: 'default' });
      continue;
    }
    const mapping: Record<string, string[]> = {
      serpapi: ['serpapi'],
      serpstack: ['serpstack'],
      brave: ['brave'],
      exa: ['exa'],
      tavily: ['tavily'],
      firecrawl: ['firecrawl'],
      you: ['you'],
      linkup: ['linkup'],
    };
    const fields = mapping[provider.id] ?? [];
    if (fields.every((field) => Boolean(searchSecrets[field]))) {
      searchProviders.push({ task: 'search', provider: provider.id, priority: 'default' });
    }
  }
  for (const provider of configuredFetchProviders(config)) {
    const id = provider.id;
    const mapping: Record<string, string[]> = {
      exa: ['exa'],
      tavily: ['tavily'],
      linkup: ['linkup'],
      you: ['you'],
      cloudflare: ['cloudflare_token', 'cloudflare_account'],
    };
    const fields = mapping[id] ?? [];
    if (fields.every((field) => Boolean(searchSecrets[field]))) {
      searchProviders.push({
        task: 'fetch',
        provider: id === 'cloudflare' ? 'cloudflare' : id,
        priority: id === 'cloudflare' ? 'high' : 'default',
      });
    }
  }
  counts.searchProviders = searchProviders.length;
  const routerStateFile = stateFile(config);
  const routerState = readRouterState(routerStateFile);
  const searchSticky: Record<string, string | null> = {
    search: routerState.current ?? null,
    fetch: routerState.fetch?.current ?? null,
  };

  // --- MCP ---------------------------------------------------------------------
  const mcpServers: Array<Record<string, unknown>> = [];
  const mcpBearer: Record<string, string> = {};
  const exportServer = (
    legacyId: string,
    source: {
      name: string;
      description?: string;
      transport?: string;
      url?: string;
      command?: string;
      args?: string[];
      headers?: Record<string, string>;
      env?: Record<string, string>;
      secrets?: string[];
      auth?: string;
      owner: string;
      shared: boolean;
      enabled: boolean;
    },
    credentials?: {
      headers?: Record<string, string>;
      env?: Record<string, string>;
      oauth?: Record<string, unknown>;
    },
  ): void => {
    const rawTransport = source.transport ?? (source.url ? 'streamable-http' : 'stdio');
    const transport = rawTransport === 'stdio' ? 'stdin' : 'http';
    const targetKind = source.shared ? 'system' : 'user';
    const bearerValue = (() => {
      if (source.auth === 'oauth') return undefined;
      if (credentials?.headers) {
        const entries = Object.entries(credentials.headers);
        if (entries.length === 1 && entries[0]![0].toLowerCase() === 'authorization') {
          return entries[0]![1].replace(/^Bearer\s+/i, '');
        }
        if (entries.length > 0) return undefined;
      }
      if (source.headers) {
        const entries = Object.entries(source.headers);
        if (entries.length === 0) return undefined;
        if (entries.length === 1 && entries[0]![0].toLowerCase() === 'authorization') {
          return entries[0]![1].replace(/^Bearer\s+/i, '');
        }
        return undefined;
      }
      return undefined;
    })();
    if (transport === 'http' && source.auth !== 'oauth') {
      if (credentials?.headers && Object.keys(credentials.headers).length > 0 && !bearerValue) {
        unsupported.push({
          kind: 'mcp-credentials',
          source: legacyId,
          reason: 'MCP headers other than a single Authorization header cannot be represented; re-enter them on the MCP page',
        });
      }
      if (source.headers && Object.keys(source.headers).length > 0 && !bearerValue) {
        unsupported.push({
          kind: 'mcp-headers',
          source: legacyId,
          reason: 'MCP custom headers cannot be represented; re-enter a bearer token on the MCP page',
        });
      }
    }
    if (transport === 'stdin' && source.env && Object.keys(source.env).length > 0) {
      notes.push(`MCP server "${source.name}" had environment variables; stdin env is not carried by the new MCP plugin`);
    }
    if (transport === 'stdin' && (source.secrets?.length ?? 0) > 0) {
      unsupported.push({
        kind: 'mcp-stdio-secrets',
        source: legacyId,
        reason: 'per-person stdin MCP environment secrets cannot be carried; re-enter them on the MCP page',
      });
    }
    if (source.auth === 'oauth' || credentials?.oauth) {
      notes.push(`MCP server "${source.name}" used OAuth; the server row is imported and the person signs in again on the MCP page`);
    }
    if (bearerValue && transport === 'http') mcpBearer[legacyId] = bearerValue;
    mcpServers.push({
      legacyId,
      name: source.name,
      description: source.description ?? '',
      transport,
      auth: transport === 'stdin' ? 'none' : source.auth === 'oauth' ? 'oauth' : bearerValue ? 'bearer' : 'none',
      url: transport === 'http' ? source.url ?? '' : '',
      command: transport === 'stdin' ? source.command ?? '' : '',
      args: transport === 'stdin' ? source.args ?? [] : [],
      headerName: 'Authorization',
      prefix: 'Bearer',
      targetKind,
      targetExternalId: targetKind === 'user' ? source.owner : undefined,
      enabled: source.enabled,
    });
    counts.mcpServers += 1;
  };

  for (const [id, raw] of Object.entries(config.mcp)) {
    if (raw.hidden) {
      notes.push(`Built-in MCP server "${id}" was skipped: its ability lives in a new plugin (for example artifacts)`);
      continue;
    }
    const global = globalServerOf(config, id);
    if (!global) continue;
    const globalStore = readMcpStoreSafe(config);
    const perPersonCredentials = config.users.filter((user) => {
      const credentials = globalStore.credentials[user.id]?.[id];
      return Boolean(credentials?.headers || credentials?.env || credentials?.oauth);
    });
    if (perPersonCredentials.length > 0) {
      unsupported.push({
        kind: 'mcp-credentials',
        source: id,
        reason: 'shared MCP server credentials were per-person; the new model stores one shared token, so each person re-enters their own on the MCP page',
      });
    }
    const enabled = config.users.some((user) => (globalStore.prefs[user.id]?.[id] ?? true) !== false);
    exportServer(
      id,
      {
        name: global.name,
        description: global.description,
        transport: global.transport,
        url: global.url,
        command: global.command,
        args: global.args,
        headers: global.headers,
        env: global.env,
        secrets: global.credentialHeaders ?? global.credentialEnv,
        auth: global.auth === 'oauth' ? 'oauth' : global.auth === 'headers' ? 'headers' : 'none',
        owner: firstAdmin.id,
        shared: true,
        enabled,
      },
      undefined,
    );
  }
  try {
    const store = readMcpStore(config);
    for (const server of Object.values(store.servers)) {
      if (server.owner !== firstAdmin.id && !server.shared) {
        // Personal servers of other people: one row each, owner is a user.
      }
      const ownerCredentials = store.credentials[server.owner]?.[server.id];
      const ownerEnabled = store.prefs[server.owner]?.[server.id] ?? true;
      const othersWithCredentials = Object.entries(store.credentials).some(
        ([userId, own]) =>
          userId !== server.owner && Boolean(own?.[server.id]?.headers || own?.[server.id]?.env || own?.[server.id]?.oauth),
      );
      if (server.shared && othersWithCredentials) {
        unsupported.push({
          kind: 'mcp-credentials',
          source: server.id,
          reason: 'shared MCP server had per-person credentials; the new model stores one shared token, so each person re-enters their own on the MCP page',
        });
      }
      exportServer(
        server.id,
        {
          name: server.name,
          description: server.description,
          transport: server.transport,
          url: server.url,
          command: server.command,
          args: server.args,
          headers: server.headers,
          env: server.env,
          secrets: [...(server.credentialHeaders ?? []), ...(server.credentialEnv ?? [])],
          auth: server.auth,
          owner: server.owner,
          shared: server.shared,
          enabled: ownerEnabled,
        },
        server.shared ? undefined : ownerCredentials,
      );
    }
  } catch (error) {
    unsupported.push({ kind: 'mcp-store', source: 'mcp/registry.json', reason: `MCP store could not be read: ${String(error)}` });
  }

  // --- secrets file ------------------------------------------------------------
  const telegramToken = (
    config.telegram?.token ??
    (typeof secrets.TELEGRAM_BOT_TOKEN === 'string' ? secrets.TELEGRAM_BOT_TOKEN : '') ??
    ''
  ).trim();
  if (telegramToken) {
    notes.push('Telegram bot token is not migrated: the old bot keeps running in parallel; enter the token in the new panel when switching over');
  }
  const exportedSecrets = {
    providers: providerKeys,
    search: searchSecrets,
    mcp: mcpBearer,
    legacyApiKey: config.apiKey || undefined,
  };
  if (config.apiKey) {
    notes.push('The legacy /v1 apiKey is not stored in the database: set ICARUS_API_KEY in the new service environment');
  }

  // --- persona reference -------------------------------------------------------
  const legacyPersona = path.join(REPO_ROOT, 'icarus.md');
  if (fs.existsSync(legacyPersona)) {
    putText('persona/legacy-icarus.md', fs.readFileSync(legacyPersona, 'utf8'));
    notes.push('Legacy icarus.md is preserved as persona/legacy-icarus.md; the new built-in persona is the split base character from the personal plugin');
  }

  // --- users: profiles, folders, chats, tasks, memory, skills, incoming ---------
  const exportedSkillStore = (() => {
    try {
      return readSkillsStore(config);
    } catch (error) {
      unsupported.push({ kind: 'skills-registry', source: 'skills/registry.json', reason: `skills registry could not be read: ${String(error)}` });
      return { version: 1, shares: {}, prefs: {} } as SkillStore;
    }
  })();
  for (const user of config.users) {
    const userOut = path.join('users', safeSegment(user.id));
    const paths = userPaths(config, user);
    const profile = readProfile(config, user);
    countFoldersAndChats(config, user, unsupported, counts, paths, userOut, putJson, putText, putBinary, exportedSkillStore);
    if (profile) {
      putJson(path.join(userOut, 'legacy-profile.json'), profile);
    }

    // scheduled tasks
    const tasks = readTasksSafe(config, user, unsupported);
    putJson(path.join(userOut, 'tasks.json'), { tasks });
    counts.scheduledTasks += tasks.length;

    // memory
    exportMemory(paths.memory, path.join(userOut, 'memory'), 'personal', unsupported, counts, putJson, putText);
    // incoming files (both referenced and unreferenced)
    exportIncoming(paths.incoming, userOut, unsupported, counts, putBinary);
    // personal skills
    exportUserSkills(config, user, paths.skills, userOut, exportedSkillStore, unsupported, counts, putJson, putText);
    // telegram private chat address
    const telegramChat = safeReadJson<{ chatId?: number }>(paths.telegramChat);
    if (telegramChat?.chatId && Number.isInteger(telegramChat.chatId)) {
      putJson(path.join(userOut, 'telegram.json'), { chatId: telegramChat.chatId });
    }
  }

  // shared memory
  exportMemory(path.join(config.dataDir, 'shared'), 'shared-memory', 'shared', unsupported, counts, putJson, putText);

  // shared skills snapshots and prefs
  const sharedOut = 'shared-skills';
  const shares = Object.values(exportedSkillStore.shares);
  if (shares.length > 0) {
    const exportedShares = shares.map((share) => {
      const ownerPaths = userPaths(config, { id: share.owner });
      const content: Array<{ path: string; content: string }> = [];
      const source = resolveSkillFile(ownerPaths.skills, share.id);
      if (source) {
        if (path.basename(source) === 'SKILL.md') {
          const base = path.dirname(source);
          const walk = (dir: string, prefix: string): void => {
            for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
              if (entry.name === '.git' || entry.name === 'node_modules' || entry.name.startsWith('.')) continue;
              const full = path.join(dir, entry.name);
              const rel = prefix ? `${prefix}/${entry.name}` : entry.name;
              if (entry.isDirectory()) walk(full, rel);
              else if (entry.isFile()) content.push({ path: rel, content: fs.readFileSync(full, 'utf8') });
            }
          };
          walk(base, '');
        } else {
          content.push({ path: path.basename(source), content: fs.readFileSync(source, 'utf8') });
        }
      }
      putJson(path.join(sharedOut, 'shares', `${safeSegment(share.owner)}__${safeSegment(share.id.replace(/\//g, '__'))}.json`), {
        owner: share.owner,
        id: share.id,
        name: share.name,
        description: share.description,
        createdAt: share.createdAt,
        updatedAt: share.updatedAt,
        files: content,
      });
      counts.sharedSkills += 1;
      return { key: `${share.owner}/${share.id}`, owner: share.owner, id: share.id };
    });
    putJson(path.join(sharedOut, 'registry.json'), {
      shares: exportedShares,
      prefs: exportedSkillStore.prefs,
    });
  }

  // artifacts
  exportArtifacts(config, firstAdmin, unsupported, notes, counts, putJson, putText, putBinary);

  // --- write output ------------------------------------------------------------
  const manifest: Record<string, unknown> = {
    format: FORMAT,
    version: VERSION,
    exportedAt: new Date().toISOString(),
    source: {
      dataDir: config.dataDir,
      config: configPath,
    },
    counts,
    unsupported,
    notes,
    nonGoals: ['workspaces-content'],
    secretsIncluded: includeSecrets && Object.keys(providerKeys).length + Object.keys(searchSecrets).length + Object.keys(mcpBearer).length > 0,
  };
  putJson('manifest.json', manifest);
  putJson('installation.json', {
    defaultBotLanguage: config.userLanguage ?? 'ru',
    timezone: installationTimezone,
    users: exportedUsers,
    providers: [...providers.values()],
    modelRoles,
    search: {
      providers: searchProviders,
      sticky: searchSticky,
    },
    mcp: { servers: mcpServers },
    settings: {
      idleTimeoutSeconds: Math.max(0, Math.round(config.sessionIdleMinutes * 60)),
    },
  });
  if (includeSecrets) {
    putJson('secrets.json', exportedSecrets, 0o600);
  }

  if (options.dryRun) {
    return { manifest, written: [] };
  }
  if (fs.existsSync(exportDir)) {
    const existingManifest = safeReadJson<{ format?: string }>(path.join(exportDir, 'manifest.json'));
    if (!existingManifest || existingManifest.format !== FORMAT) {
      throw new Error(
        `export directory ${exportDir} is not an icarus-legacy-export and will not be overwritten`,
      );
    }
  }
  const stamp = `${process.pid}-${crypto.randomBytes(4).toString('hex')}`;
  const temporary = `${exportDir}.tmp-${stamp}`;
  const old = `${exportDir}.old-${stamp}`;
  fs.mkdirSync(temporary, { recursive: true, mode: 0o700 });
  const written: string[] = [];
  try {
    for (const [relative, entry] of tree) {
      const target = path.join(temporary, relative);
      if (entry.kind === 'json') writeJson(target, entry.value, entry.mode ?? 0o644);
      else if (entry.kind === 'text') {
        fs.mkdirSync(path.dirname(target), { recursive: true });
        fs.writeFileSync(target, String(entry.value));
      } else if (entry.kind === 'binary') {
        fs.mkdirSync(path.dirname(target), { recursive: true });
        fs.writeFileSync(target, entry.value as Buffer);
      }
      written.push(relative);
    }
    if (fs.existsSync(exportDir)) {
      fs.renameSync(exportDir, old);
      try {
        fs.renameSync(temporary, exportDir);
      } catch (error) {
        fs.renameSync(old, exportDir);
        throw error;
      }
      fs.rmSync(old, { recursive: true, force: true });
    } else {
      fs.renameSync(temporary, exportDir);
    }
  } catch (error) {
    fs.rmSync(temporary, { recursive: true, force: true });
    throw error;
  }
  return { manifest, written };
}

function readMcpStoreSafe(config: IcarusConfig) {
  try {
    return readMcpStore(config);
  } catch {
    return { version: 1, servers: {}, prefs: {}, credentials: {} };
  }
}

function readTasksSafe(
  config: IcarusConfig,
  user: UserConfig,
  unsupported: Unsupported[],
): Array<Record<string, unknown>> {
  try {
    return readTasks(config, user).map((task) => ({ ...task }));
  } catch (error) {
    unsupported.push({ kind: 'tasks', source: user.id, reason: `scheduled tasks could not be read: ${String(error)}` });
    return [];
  }
}

function countFoldersAndChats(
  config: IcarusConfig,
  user: UserConfig,
  unsupported: Unsupported[],
  counts: Counts,
  paths: ReturnType<typeof userPaths>,
  userOut: string,
  putJson: (relative: string, value: unknown) => void,
  putText: (relative: string, value: string) => void,
  putBinary: (relative: string, value: Buffer) => void,
  skillStore: SkillStore,
): void {
  void paths;
  let folders: ReturnType<typeof readFolders> = [];
  try {
    folders = readFolders(config, user);
  } catch (error) {
    unsupported.push({ kind: 'folders', source: user.id, reason: `folders could not be read: ${String(error)}` });
  }
  putJson(path.join(userOut, 'folders.json'), { folders });
  counts.folders += folders.length;

  let chats: ChatRecord[] = [];
  try {
    chats = readChats(config, user);
  } catch (error) {
    unsupported.push({ kind: 'chats', source: user.id, reason: `chats could not be read: ${String(error)}` });
  }

  // Any session file not in the registry is still exported as a synthetic chat: losing a
  // conversation silently is worse than a conservative default title.
  const knownSessionIds = new Set<string>();
  for (const chat of chats) {
    for (const epoch of sessionEpochsOf(chat, user)) knownSessionIds.add(epoch.sessionId);
  }
  const sessionsDir = userPaths(config, user).sessions;
  for (const session of discoverSessionFiles(sessionsDir)) {
    if (knownSessionIds.has(session.sessionId)) continue;
    const id = `session:${session.sessionId}`;
    chats.push({
      id,
      title: 'Recovered session',
      createdAt: createdAtFromFileName(path.basename(session.file)) ?? new Date(session.mtimeMs).toISOString(),
      channel: 'api',
      workspace: DEFAULT_WORKSPACE,
    });
  }

  const usedChatKeys = new Set<string>();
  for (const chat of chats) {
    const conversationId = chat.conversationId ?? (chat.id.startsWith('session:') ? undefined : chat.id);
    let chatKey = safeSegment(conversationId ?? chat.id);
    if (usedChatKeys.has(chatKey)) {
      chatKey = `${chatKey}_${crypto.createHash('sha256').update(chat.id).digest('hex').slice(0, 8)}`;
    }
    usedChatKeys.add(chatKey);
    const chatOut = path.join(userOut, 'chats', chatKey);
    const messageHistory: Array<Record<string, unknown>> = [];
    const attachments: ExportedAttachment[] = [];
    const epochs = sessionEpochsOf(chat, user);
    const incomingDir = userPaths(config, user).incoming;
    let lastTimestamp: string | undefined;

    for (let index = 0; index < epochs.length; index += 1) {
      const epoch = epochs[index]!;
      if (index > 0) {
        messageHistory.push({ role: 'divider', divider: 'clear', timestamp: Date.parse(epoch.startedAt) || Date.now() });
      }
      const file = sessionFileForId(sessionsDir, epoch.sessionId);
      if (!file) {
        unsupported.push({
          kind: 'session-file',
          source: `${user.id}/${chat.id}/${epoch.sessionId}`,
          reason: 'the session file is missing; the conversation keeps its metadata without these messages',
        });
      }
      const messages = file ? readSessionMessages(file) : [];
      for (const message of messages) {
        const messageIndex = messageHistory.length;
        if (typeof message.timestamp === 'number') {
          lastTimestamp = new Date(message.timestamp).toISOString();
        }
        if (message.role === 'user') {
          const pathsFound = attachmentsFromMessage(message.content);
          const exported: Array<{ name: string; file: string; mime: string; legacyPath: string; bytes: Buffer }> = [];
          for (const legacyPath of pathsFound) {
            const base = path.basename(legacyPath);
            const incomingRoot = path.resolve(incomingDir);
            const local = path.resolve(incomingRoot, base);
            if (!local.startsWith(`${incomingRoot}${path.sep}`)) continue;
            if (!fs.existsSync(local) || !fs.statSync(local).isFile()) continue;
            const bytes = fs.readFileSync(local);
            const name = base;
            const relative = path.join('chats', chatKey, 'attachments', `${messageIndex}-${safeSegment(name)}`);
            putBinary(path.join(userOut, relative), bytes);
            const mime = mimeOf(name);
            exported.push({ name, file: relative, mime, legacyPath, bytes });
            attachments.push({
              messageIndex,
              name,
              file: relative,
              mime,
              legacyPath,
            });
            counts.chatAttachments += 1;
          }
          void exported;
        }
        messageHistory.push(message);
      }
    }

    const title = chat.title?.trim() || 'New chat';
    const exportedChat: ExportedChat = {
      legacyId: chat.id,
      ...(conversationId ? { conversationId } : {}),
      title,
      createdAt: chat.createdAt,
      updatedAt: lastTimestamp ?? chat.createdAt,
      channel: chat.channel,
      ...(chat.telegram ? { telegram: chat.telegram } : {}),
      ...(chat.folder ? { folder: chat.folder } : {}),
      ...(chat.archivedAt ? { archivedAt: chat.archivedAt } : {}),
      workspace: chat.workspace,
      ...(chat.artifact ? { artifact: chat.artifact } : {}),
      ...(chat.task ? { task: chat.task } : {}),
      ...(chat.runAt ? { runAt: chat.runAt } : {}),
      ...(chat.titleSource ? { titleSource: chat.titleSource } : {}),
      ...(chat.topicTitle ? { topicTitle: chat.topicTitle } : {}),
      sessions: epochs.map((epoch) => ({ sessionId: epoch.sessionId, startedAt: epoch.startedAt })),
      messages: messageHistory,
      attachments,
    };
    putJson(path.join(chatOut, 'chat.json'), exportedChat);
    counts.chats += 1;
    counts.messages += messageHistory.length;

    // Referenced incoming files remain in the user's incoming export too, so the importer can
    // copy unreferenced ones into the new workspace.
    void incomingDir;
    void putText;
    void skillStore;
  }
}

function exportIncoming(
  incomingDir: string,
  userOut: string,
  unsupported: Unsupported[],
  counts: Counts,
  putBinary: (relative: string, value: Buffer) => void,
): void {
  let entries: fs.Dirent[];
  try {
    entries = fs.readdirSync(incomingDir, { withFileTypes: true });
  } catch {
    return;
  }
  for (const entry of entries) {
    if (!entry.isFile() || entry.name.startsWith('.')) continue;
    try {
      const bytes = fs.readFileSync(path.join(incomingDir, entry.name));
      putBinary(path.join(userOut, 'incoming', entry.name), bytes);
      counts.incomingFiles += 1;
    } catch (error) {
      unsupported.push({ kind: 'incoming', source: entry.name, reason: `incoming file could not be read: ${String(error)}` });
    }
  }
}

function exportUserSkills(
  config: IcarusConfig,
  user: UserConfig,
  skillsDir: string,
  userOut: string,
  store: SkillStore,
  unsupported: Unsupported[],
  counts: Counts,
  putJson: (relative: string, value: unknown) => void,
  putText: (relative: string, value: string) => void,
): void {
  let summaries: ReturnType<typeof listSkills>;
  try {
    summaries = listSkills(skillsDir);
  } catch (error) {
    unsupported.push({ kind: 'skills', source: user.id, reason: `skills could not be read: ${String(error)}` });
    return;
  }
  const exported: Array<Record<string, unknown>> = [];
  for (const summary of summaries) {
    const detail = readSkill(skillsDir, summary.id);
    if (!detail) continue;
    const file = resolveSkillFile(skillsDir, summary.id);
    const mergedName = (detail.name || summary.name || '').trim();
    const description = (detail.description || summary.description || '').trim();
    const frontmatter = detail.frontmatter ?? {};
    if (detail.files > 1 || (file && path.basename(file) === 'SKILL.md')) {
      const bundle = detail.bundle.map((item) => item.path).filter((item) => path.basename(item) !== 'SKILL.md');
      if (bundle.length > 0) {
        unsupported.push({
          kind: 'skill-bundle',
          source: `${user.id}/${summary.id}`,
          reason: `new skills store only SKILL.md; bundle files skipped: ${bundle.join(', ')}`,
        });
      }
    }
    exported.push({
      legacyId: summary.id,
      name: mergedName || path.basename(summary.id, '.md'),
      description,
      body: detail.body,
      enabled: detail.enabled,
      hidden: Boolean(frontmatter['disable-model-invocation']),
      shared: Boolean(store.shares[`${user.id}/${summary.id}`]),
    });
    counts.skills += 1;
  }
  putJson(path.join(userOut, 'skills.json'), { skills: exported });
  // Also keep the raw markdown files for inspection/recovery.
  for (const summary of summaries) {
    const file = resolveSkillFile(skillsDir, summary.id);
    if (!file) continue;
    try {
      putText(path.join(userOut, 'skills-files', summary.id), fs.readFileSync(file, 'utf8'));
    } catch {
      /* already reported by listSkills/readSkill */
    }
  }
  void config;
}

function exportArtifacts(
  config: IcarusConfig,
  firstAdmin: UserConfig,
  unsupported: Unsupported[],
  notes: string[],
  counts: Counts,
  putJson: (relative: string, value: unknown) => void,
  putText: (relative: string, value: string) => void,
  putBinary: (relative: string, value: Buffer) => void,
): void {
  const root = path.join(config.dataDir, 'artifacts');
  let entries: fs.Dirent[];
  try {
    entries = fs.readdirSync(root, { withFileTypes: true });
  } catch {
    return;
  }
  for (const entry of entries.sort((a, b) => a.name.localeCompare(b.name))) {
    if (!entry.isDirectory() || entry.name.startsWith('.')) continue;
    const slug = entry.name;
    const dir = path.join(root, slug);
    const acl = readAcl(dir);
    const found = detectEntry(dir);
    if (!acl || !found) {
      unsupported.push({ kind: 'artifact', source: slug, reason: 'artifact ACL or entry file is missing/unreadable' });
      counts.artifactsSkipped += 1;
      continue;
    }
    if (found.type !== 'html') {
      unsupported.push({
        kind: 'artifact',
        source: slug,
        reason: `only HTML artifacts are supported in the new installation; this ${found.type} artifact was skipped`,
      });
      counts.artifactsSkipped += 1;
      continue;
    }
    if (acl.owner !== firstAdmin.id && !config.users.some((user) => user.id === acl.owner)) {
      unsupported.push({ kind: 'artifact', source: slug, reason: `owner "${acl.owner}" is not in the installation users` });
      counts.artifactsSkipped += 1;
      continue;
    }
    const meta = readMeta(dir);
    const files = listFiles(dir);
    const doc = fs.readFileSync(path.join(dir, found.file));
    const out = path.join('artifacts', safeSegment(slug));
    putText(path.join(out, 'index.html'), doc.toString('utf8'));
    const exportedFiles: Array<{ path: string; text?: string; binary?: string; mime: string }> = [];
    for (const relative of files) {
      if (relative === found.file || relative === '.folder-acl.json' || relative === '.artifact.json') continue;
      if (relative.startsWith('.git/')) continue;
      const full = path.join(dir, relative);
      const bytes = fs.readFileSync(full);
      const mime = mimeOf(relative);
      const isText =
        mime.startsWith('text/') ||
        mime.includes('json') ||
        mime.includes('javascript') ||
        mime.includes('svg') ||
        mime.includes('xml');
      if (isText && !bytes.includes(0)) {
        let text: string;
        try {
          text = new TextDecoder('utf-8', { fatal: true }).decode(bytes);
        } catch {
          unsupported.push({ kind: 'artifact-file', source: `${slug}/${relative}`, reason: 'artifact file is not valid UTF-8 text' });
          continue;
        }
        putText(path.join(out, 'files', relative), text);
        exportedFiles.push({ path: relative, text, mime });
      } else {
        putBinary(path.join(out, 'files', relative), bytes);
        exportedFiles.push({ path: relative, binary: relative, mime });
        notes.push(`Artifact "${slug}" has binary file "${relative}"; the new artifact store is text-only and will skip it`);
      }
    }
    const ai = files.includes('index.ai.md') ? fs.readFileSync(path.join(dir, 'index.ai.md'), 'utf8') : null;
    const title = titleOf(slug, ai, doc.toString('utf8'));
    if (meta?.publicId) {
      notes.push(`Artifact "${slug}" had a public link; public links are not migrated`);
    }
    putJson(path.join(out, 'artifact.json'), {
      slug,
      title,
      summary: summaryOf(ai),
      owner: acl.owner,
      createdAt: acl.createdAt || undefined,
      updatedAt: acl.updatedAt || undefined,
      entry: 'index.html',
      type: found.type,
      files: exportedFiles.map(({ path: relative, mime }) => ({ path: relative, mime })),
      ai: ai ?? undefined,
      acl: acl.acl,
      publicId: meta?.publicId,
    });
    counts.artifacts += 1;
  }
}

function parseArg(args: string[], name: string): string | undefined {
  const index = args.indexOf(name);
  if (index === -1) return undefined;
  return args[index + 1];
}

function main(): void {
  const args = process.argv.slice(2);
  if (args.includes('--help') || args.includes('-h')) {
    console.log(`Usage: node packages/service/src/export-legacy.ts [--config <config.yaml>] [--out <dir>] [--dry-run] [--no-secrets]`);
    return;
  }
  const configPath = parseArg(args, '--config') ?? process.env.ICARUS_CONFIG ?? DEFAULT_CONFIG_PATH;
  const out = parseArg(args, '--out') ?? path.join(process.cwd(), 'icarus-export');
  const dryRun = args.includes('--dry-run');
  const includeSecrets = !args.includes('--no-secrets');
  const result = exportLegacy(configPath, path.resolve(out), { includeSecrets, dryRun });
  const manifest = result.manifest as {
    counts: Counts;
    unsupported: Unsupported[];
    notes?: string[];
  };
  console.log(JSON.stringify({
    out: dryRun ? null : path.resolve(out),
    dryRun,
    counts: manifest.counts,
    unsupported: manifest.unsupported.length,
    notes: manifest.notes?.length ?? 0,
    written: result.written.length,
  }, null, 2));
  if (manifest.unsupported.length > 0) {
    console.error('Unsupported or skipped items:');
    for (const item of manifest.unsupported) {
      console.error(`- [${item.kind}] ${item.source}: ${item.reason}`);
    }
  }
}

if (import.meta.url === `file://${process.argv[1]}`) {
  main();
}
